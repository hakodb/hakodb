# Field-id document format - Phase 2 plan (elision first)

## Final status (measured)

The format was **never a CPU win**: see the harness A/B in
`kajian-optimasi-hakodb-issue329.md`. v5 stays the default and v6/v7 are kept
read-only for compatibility. The single written field-id layout is now **v8**:
v7 framing plus a no-collision flag and a `u16` header byte length in the
header. With the flag set, residual matching compares body ids directly to
compile-time `field_id()` values and never parses the name header; `DocView`
stores name spans instead of interning a string per field.

Measured on hako-backend, 10 interleaved runs each direction, 10k docs:
v0.24.2 v7 -> v8 `full_scan` 2.65 -> 2.11 ms,
`full_scan_order_unsatisfied` 10.9 -> 7.3 ms, `point_read_typed` 0.85 -> 0.6 ms.
v8 is still ~1.25-1.4x slower than v5 on decode-heavy lanes, so it stays opt-in;
the remaining gap is the per-candidate header walk, not allocation.


Status: step 1 implemented, rest is plan. Phase 1 shipped in v0.24.0 (#370,
opt-in `HakoConfig.doc_format_v6`, default **false**, no perf claim).

## 0. Measured first (10k docs, 5 fields, local probe, warm + repeat runs)

| layout | bytes/doc | get us/doc | query (100 rows) ms |
|---|---:|---:|---:|
| v5 | 76.4 | 2.24 | 10.2 - 11.1 |
| v6 (u64 ids, v0.24.0) | 158.4 | 2.24 | 12.2 - 13.3 |
| v7 (u16 ids) | 98.4 | 2.25 | 9.4 - 12.6 |

Three findings that reshape this plan:

1. **Point-read cost is identical in all three layouts.** The v6 overhead is
   bytes per row, not the name table: decode CPU is not the bottleneck here.
2. **u16 ids remove 38% of the v6 overhead** (158.4 -> 98.4 B/doc) with no
   registry, no persistence, no backup change and no format risk.
3. **The residual ~22 B/doc is the header name strings themselves.** That is
   what elision is for. But per (1), elision buys *space* and *index-key
   compactness*, not query CPU. Do not promise a CPU win.

So the order changed: u16 ids (v7) shipped before the registry, because it
delivers most of the size win at a fraction of the risk. Registry/elision
remains the next step, gated on a byte budget rather than a CPU target.

## 0b. Implemented in this step (v7)

* `VERSION7 = 7`: same framing as v6, ids are `u16` instead of `u64`.
  Writers emit v7 when `doc_format_v6` is on; `VERSION6` (v0.24.0 bytes) stays
  decodable, so upgrading an existing opt-in store does not corrupt it.
* `field_id()` folds FNV-1a to 16 bits, which can collide (birthday: ~50% by
  ~300 distinct names). The encoder therefore never ships a duplicate id: it
  sorts by `(id, name)` - the name tiebreak keeps the outcome independent of
  insertion order - and runs `probe_u16_ids` over that order, moving each
  collided entry to the first free integer above the run (the walk cascades, so
  a moved entry can never pass an unchanged hash). Decode is then a plain binary
  search and resolves every name.
* If a collision run reaches the top of the u16 space there is no id left to
  probe to, so that one document is written in the v6 u64 layout instead
  (`encode_v6_wide`). Decode accepts both, so this is unobservable except as a
  rare +12 B/field on that single doc.
* The header parser requires strictly ascending ids and rejects a document
  otherwise: it fails closed on corrupt or hostile bytes, rather than
  binary-searching a table it cannot trust.
* `patch_encoded` re-encodes v6 -> v7 (already the whole-doc path). Compaction
  already migrates v5 -> v7 via the same call.
* `HakoDocView::names` and `DocView::names` are `SmallVec<[(u64, _); 8]>`:
  inline for normal docs, no `Arc` allocation per decode.
* Tests: `v7_roundtrip_and_header`, `v7_size_narrows_every_field_by_12_bytes`,
  `colliding_field_ids_stay_decodable` (birthday-found trio that ruins a naive
  probe), `probe_handles_top_of_space`, and
  `v0240_v6_bytes_still_decode_and_migrate_to_v7` (hand-built v0.24.0 bytes
  must still decode and patch forward to v7).


## 1. Where the v6 bytes went (correction to the original plan)

`src/document/hako_doc.rs` (`encode_v6_into` + `HakoDocView::new`):

* v6 header: `MAGIC, 6, _time, field_count u16, name_count u16`, then per
  distinct field `[id u64][key_len u8][key bytes]`;
* v6 body: per field `[id u64][tag u8][value]`;
* v7 is identical except every id slot is `u16`.

The original plan said "shrink the id to a varint, do the body first". That was
wrong, and the probe in section 0 is why: the ids are FNV-1a hashes, so they are
uniformly spread over the full range. A varint costs 9-10 bytes for those
values, i.e. it would have *grown* every field. Fixed-width `u16` is the only
narrowing that works without a registry; a varint only becomes attractive once
ids are dense ranks assigned by a persisted schema (the elision step, later).

Measured: v7 = v5 + 2 bytes/doc (the `name_count` u16) + 4 B/field, because each
field now carries a 2-byte id twice and no longer carries its name. v6 was
v5 + 2 + 16 B/field. See section 0.

Remaining cost of v7, in order of payoff:

1. **Duplicated id slot** (header + body) - 2 B/field. Removable only by making
   body position imply the header entry, which forbids out-of-schema fields;
   that is a separate format decision, not a free win.
2. **The header name strings** - `[key_len][key]` per distinct field. This is
   the elision target: a collection/schema digest replaces them with a
   resolve-at-decode lookup.
3. Since point reads measure identical across v5/v6/v7, elision buys *bytes on
   disk and in index keys*, not query latency. Size the gate accordingly.

## 2. What elision needs (the parts that make it risky)

`HakoDoc::decode(&[u8])` has no collection/shard context and is called from ~45
places (FFI `get_raw_bytes`, sync, snapshot load, index rebuild, tests). An
elided document therefore must carry something decode can resolve:

* `schema_id: u64` (digest of the sorted `id->name` table) in the v6 header;
* a process-wide registry `HashMap<u64, Arc<FieldSchema>>` populated at
  `Hako::open` (and on schema change), never on the write path;
* a thread-local "last schema" memo, the same trick `FIELD_NAMES` already uses
  (`hako_doc.rs:9-36`), so the hot path is one pointer compare, not a lock;
* unknown `schema_id` **fails closed** (`decode` -> `None`). Never guess names:
  a wrong name silently renames user fields.

Out-of-schema fields keep inline names in the header exactly as today, so
dynamic documents stay decodable even with no corresponding schema entry.

## 3. Persistence and backup (must ship with elision, not after)

* `_indices/field_ids.json`, mirroring `schemas.json`
  (`engine.rs:5926-5998`: add `field_ids_path`, `persist_field_ids`,
  `restore_field_ids`, call restore next to `restore_schemas` at
  `engine.rs:1550`).
* **Backup currently excludes `_indices`** (`engine.rs:4985`) and
  `restore_backup` rejects anything in a collection dir that is not `*.dat`
  or `wal.log` (`engine.rs:5033-5041`). A restored elided database would have
  no schema file and could not be read. Options, pick one before coding:
  1. extend `backup()`/`restore_backup()` to carry `_indices/field_ids.json`
     (explicit allow-list entry, validated as JSON);
  2. write the schema as `<collection>/field_ids.dat` so the existing
     `copy_collection_dir` filter and restore validation take it unchanged -
     requires confirming the shard opener never treats an unknown `.dat`
     header as data.
* Same question for `rename_collection` (`engine.rs:3672`): the schema map
  moves with the collection or it doesn't.

## 4. Index keys by field id (second step)

Only after elision + registry are green:

* `encode_composite_key` / `encode_scalar` (`src/index/composite/key_encoder.rs`,
  `src/index/index_key.rs`) take `FieldSchema::encode_id(name)` - varint id +
  tag, no name bytes;
* index definitions persist `(name, id)` at build time; index files without
  ids are rebuilt on open (fail-closed, one-time `index_build` cost);
* reversal: index scans must map id -> name through the collection schema; an
  unknown id is an error, never a skipped row.

Gate for this step: checksums `100:25782`, `100:321100`, `100:304950`,
`543:2114619`, `100:123750` unchanged, plus no `point_read`/`write` regression;
cold/warm reported separately.

## 5. Gates for the elision step

* v6 bytes stay an opt-in *layout*, not a new version number: `doc_format_v6`
  remains default false and existing v5 stores are unchanged. If we accept that
  v0.24.0's short-lived v6 bytes need not stay readable, no bump is owed;
  otherwise this is v7 and a v6 decode fallback.
* Unit: encode->decode roundtrip, truncation at every prefix, unknown
  `schema_id` -> `None`, out-of-schema names still inline, `patch_encoded` on
  elided docs, compact migration v5->elided v6.
* Integration: WAL replay, reopen, backup/restore (now with the schema file),
  rename_collection, encrypted collection, mixed-version sync (wire stays v5
  until capability negotiation lands).
* Harness: `--profile optimal`, 5 runs, warm and cold, 17/17 checksums; report
  bytes/doc and decode us/doc before/after.
* Full suite + `cargo clippy --all-targets` zero warnings.

## 6. Deferred (not in this step)

* Wire capability negotiation (drop the global v5 downgrade in
  `sync_core.rs:387`, `cloud_sync.rs:1333/1588/1972/2191`) - needs a
  capability field in `net_sync` Ping / `cloud_sync` Auth, and mixed-peer
  tests.
* Query/projection/aggregation wiring on top of the elided decoder: the
  `HakoDocView` call sites in `src/query/executor/worker.rs:231-427` and
  `executor.rs` are the ones that benefit; they change only after sections 1-3
  land.
* Collision determinism across peers (u16 FNV in the issue text vs u64 FNV in
  the shipped code) - revisit before any index key stores ids.

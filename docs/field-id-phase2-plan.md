# Field-id document format - Phase 2 plan (elision first)

## Final status: v5 is the only format

The field-id layouts (v6/v7/v8) are **gone** (v0.25.0, issue #386). Nothing
writes them, nothing reads them: `Hako::open` accepts `doc_format_v6` but the
field is documented as ignored, and there is one writer (`VERSION 5`) and one
decoder. A store written by v0.24.0 - v0.24.3 with `doc_format_v6 = true` still
**opens**, but its legacy documents read as missing (`get` returns `None`,
queries return no rows) and a patch or write against one fails loudly - that
population was empty (the flag was opt-in in every release and no consumer of
ours ever enabled it), so the trade was deliberate. The flag stays in
`HakoConfig` so existing callers keep compiling.

### Why v8 lost (measured, hako-backend, 10k docs, 5 warm + 5 cold interleaved runs)

Medians of 5 runs per direction, both orders interleaved (build `0f49f8a`,
the last v8-optimized build; CV <= 8% except the write lanes):

| lane (ms) | v5 | v8 | v8/v5 |
|---|---:|---:|---:|
| indexed_query | 0.195 | 0.230 | 1.18x |
| composite_query | 0.178 | 0.209 | 1.17x |
| range_query | 0.168 | 0.199 | 1.18x |
| point_read_typed | 0.470 | 0.522 | 1.11x |
| full_scan | 1.562 | 1.716 | 1.10x |
| cursor | 0.849 | 0.996 | 1.17x |
| offset | 0.869 | 0.982 | 1.13x |
| transaction | 2.357 | 2.724 | 1.16x |
| write | 6.729 | 8.189 | 1.22x |
| batch_write | 5.027 | 6.131 | 1.22x |
| full_scan_order_unsatisfied | 5.053 | 5.647 | 1.12x |

v8 is slower in **every** lane, including the two lanes that never decode a
document (`write`, `batch_write`). That is the tell: the remaining gap is not
CPU.

1. **Bytes.** v8 carries a 2-byte id twice per field (header + body): +4 B per
   field on top of v5. The harness document has 11 fields, so a ~76 B document
   grows by ~44 B (~58%). Every candidate row reads more bytes, and every
   write pushes more bytes. The write lanes (+22%) are exactly that tax.
2. **The header walk.** v8's body is name-ordered while its ids are
   id-ordered, so a field can only be resolved through the header
   (`id -> name`). The projected path walks the header per candidate to prove
   which names the ids stand for. v5 carries the name inline with the value:
   one pass yields both.
3. **An id is not a name.** `field_id` folds to 16 bits, so two field names can
   share an id. The trusted path must confirm the stored name on a hit, which
   is one more header scan per matching row.

### Can decode still be optimized so v8 is kept?

Yes - and it was, on this branch: the id-based projection (no per-document
name table, no per-field name comparison), the byte-level v8 patch (a patch no
longer decodes and re-encodes the whole document) and the out-of-line
fold-collision check. They moved the v8 transaction lane 3.90 -> 2.72 ms
(-30%) and the v8 full scan 1.61 -> 1.72 ms (noise). They cannot move the
size tax, and the size tax is what the format was supposed to pay for. A
layout that stores the same names *plus* 4 B/field of ids is worse on disk
and slower to read, so the only format that can win is one whose ids are
dense ranks assigned by a persisted schema (the elision step below) - not a
second copy of a hash.

The remaining option (a schema registry that elides the header names) is a
larger, riskier change than the gap it closes: it needs a persisted schema
per collection, a registry, unknown-schema handling, backup/restore changes
and index keys by id. It is still the plan below, but it is not a patch.

### What stays

* Nothing of the field-id machinery: the v6/v7/v8 readers, the id-based
  matcher, the id/name header table and the fold-collision guard are all
  deleted with the layouts they served. A field name is now always a name.
* `HakoConfig.doc_format_v6` stays a public field, documented as ignored, so
  existing callers keep compiling.

### What the revert bought: the generic read path (measured)

The format question and the read-path question are separate. With v5 as the only
written format, the remaining HakoDB-vs-SQLite gap was the read path, and the
work on this branch is generic - no lane shape, no checksum, no durability
change, no public API change:

1. **The row is decided before its projection is decoded.** The projected decode
   used to decode the projection for every candidate row and throw it away when
   the residual filter missed. It is two passes now: **PASS 1** decides the
   predicates (an `Eq`-only list over a byte-safe value is decided on the encoded
   bytes - no value is decoded at all; the semantic path decodes only the fields
   a predicate looks at), **PASS 2** decodes the projection for the winner only.
   The full-document decoder got the same reject-early lane: its PASS 1 could
   only *prove* hits, never reject misses, so a non-matching row still paid a
   full 11-field decode.
2. **A projection pays only for what it asks for.** The name walk compares
   bytes (a field nobody wanted costs no UTF-8 validation), the engine's final
   prune drops fields in place instead of rebuilding the vector (one allocation
   + one free per row), the scan results are sized up front, and the aggregation
   accumulator borrows its key instead of cloning a `String` per folded row.

Measured on hako-backend, 10k docs, 10 interleaved phases (5 each order,
medians, CV <= 12%):

| lane (ms) | before | after | change |
|---|---:|---:|---:|
| indexed_query | 0.207 | 0.161 | -22% |
| composite_query | 0.183 | 0.140 | -23% |
| range_query | 0.171 | 0.124 | -27% |
| cursor | 0.865 | 0.649 | -25% |
| offset | 0.882 | 0.639 | -28% |
| aggregation | 0.192 | 0.128 | -33% |
| full_scan | 1.610 | 1.594 | -1% |
| point_read_typed | 0.571 | 0.567 | noise (CV 11%) |
| transaction | 2.393 | 2.394 | noise |
| write / batch_write | 6.82 / 4.81 | 7.11 / 4.72 | parity (write path untouched) |

Cold (`--cold-start`, reopen before each measurement): `indexed_query` 0.287 ->
0.246 ms, `composite_query` 0.285 -> 0.233, `range_query` 0.280 -> 0.233,
`cursor` 0.915 -> 0.710, `offset` 1.146 -> 0.899, `aggregation` 0.458 -> 0.413,
`transaction` 2.513 -> 2.410, `full_scan` 1.890 -> 1.859; `point_read_typed`,
`write`, `batch_write` and `full_scan_order_unsatisfied` at parity or within
noise (CV 2-4%).

Checksums: **17/17** parity against SQLite and against the previous build.

The C++ hakobench (the official C ABI harness) is at parity too: the branch
and `main` built as cdylibs, the generated `hakodb.h` byte-identical (no
FFI/ABI change), 12 interleaved phases per profile across `Manual`, `Always`,
`Enc_Comp` and `Gaming`. Every metric - writes, batch writes, sequential and
parallel reads, indexed/composite queries, offset/cursor pages, aggregation,
transactions, bulk update/delete - lands within the box's noise.

### What is left, and why it is not a patch

The remaining gap is structural, not a missed micro-optimization:

* **The page lanes (cursor/offset) materialize a document per row.** SQLite
  answers `SELECT key, score ... ORDER BY key` from the covering index
  `idx_records_key_score` and never touches the table. HakoDB's default profile
  has no `(key, score)` composite, so it reads the document and decodes the two
  fields - the row costs ~3 owned allocations (the id `String`, the field
  vector, the value). With the same index set, a covering read would decode the
  projected values out of the composite key bytes: the planner already picks a
  covering composite when one exists (`covering_projection()`), but a *range*
  scan drops the key bytes before the executor sees them (`execute_single_scan`
  returns `(id, pointer)`).
* **The residual full scan walks an index per row.** SQLite scans the table
  b-tree directly; HakoDB walks a secondary index, looks the id up in the
  primary hash map and reads the document for every candidate. The secondary
  index stores ids, not pointers - changing that is an index format change.
* **The aggregation path is index-only** (the per-row accumulator key
  allocation is gone); what is left there is the per-row tree walk.

None of these is a v5-vs-v8 question, and none of them is a patch: they are
index-format and API-level work.

## Earlier measurements (v0.24.0 - v0.24.3)

The format was **never a CPU win**: see the harness A/B in
`kajian-optimasi-hakodb-issue329.md`. v5 stays the default and v6/v7 were kept
read-only for compatibility until v0.25.0 removed them (#386). The single
written field-id layout was **v8**:
v7 framing plus a no-collision flag and a `u16` header byte length in the
header. With the flag set, residual matching compares body ids directly to
compile-time `field_id()` values and never parses the name header; `DocView`
stores name spans instead of interning a string per field.

Measured on hako-backend, 10 interleaved runs each direction, 10k docs:
v0.24.2 v7 -> v8 `full_scan` 2.65 -> 2.11 ms,
`full_scan_order_unsatisfied` 10.9 -> 7.3 ms, `point_read_typed` 0.85 -> 0.6 ms.
v8 was still ~1.25-1.4x slower than v5 on decode-heavy lanes, so it stayed
opt-in; the remaining gap was the per-candidate header walk, not allocation.
v8 is no longer written at all, and no longer readable either (see above).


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

## 0b. Implemented in this step (v7) - **history: all of this was removed in v0.25.0**

The notes below record what v0.24.1/v0.24.2 shipped. None of it exists any
more (issue #386): the v6/v7/v8 readers, the id encoder, `field_id()`,
`probe_u16_ids`, the name tables and the id-based matcher are all deleted, and
v5 is the only format. Kept for the record.

* `VERSION7 = 7`: same framing as v6, ids are `u16` instead of `u64`.
  Writers emitted v7 when `doc_format_v6` was on; `VERSION6` (v0.24.0 bytes)
  stayed decodable, so upgrading an existing opt-in store did not corrupt it.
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
  migrated v5 -> v7 via the same call.
* `HakoDocView::names` and `DocView::names` are `SmallVec<[(u64, _); 8]>`:
  inline for normal docs, no `Arc` allocation per decode.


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

**Not planned.** Sections 1-6 are the design sketch for a *dense-rank* format
(schema-assigned ids, not a folded hash). It was never built and nothing in
v0.25.0 depends on it: the shipped answer is v5 alone. Kept for the record
because the "compare an integer, not a name" idea is still the only route to
name-free documents - it needs a persisted schema per collection, which is a
much larger change than a format flag.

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

# Changelog

Full per-release history for HakoDB. The README keeps only the latest three.

### v0.26.15 - mutation-resolution round: unordered limit/offset index pages, single-upsert fast path, chunked postings, stream hot-path

The **patch** release that carries the rounds merged since v0.26.14 (no API break, no behaviour change beyond the faster paths; `hakodb.h` unchanged, `90BABF79...4A61D21`):

**Query and index performance**

* **#803** (PR #806) - stream hot-path cleanup (caller-owned `BlobCtx`, borrowed candidate bytes, posting-bucket offset skip in the index ranges); cold `offset` 0.98x (was 1.04-1.08x), no warm regression.
* **#802** (PR #807) - `PostingMap` chunked secondary-index posting map (64 keys per chunk, split at chunk boundaries, DoubleEnded ranges, byte-identical snapshot layout); warm range/cursor/offset ~3-5% faster, writes flat.
* **#808** (PR #809) - `patch_where` / `delete_where` / HQL BATCH keep the index lane for `limit`/`offset` without `ORDER BY` (defined unordered page = ascending doc id; `ORDER BY`/cursor bounds still fail closed to the query lane), and single `upsert` gets a direct one-conflict-probe fast path with the same rules/messages/outcomes as `upsert_batch`: `patch` warm 6.295 -> 1.137 ms (0.18x), cold 7.800 -> 2.053 ms (0.26x); `upsert` warm 0.80x / cold 0.89x.
* **#808 follow-up** (PR #810) - lazy audit entry construction (`record_audit` builds the entry only when enabled), per-call admission for internal single-collection/single-op producers (`write_batch_admitted`; public `write_batch` and `write_admission_gate` backstop unchanged), borrowed sorted posting probes with sorted union/dedup/linear intersection/page; vs v0.26.13 `patch` 0.68x warm / 0.84x cold (target <=1.02x), `upsert` 0.96x/0.95x, `full_scan` 0.90x/0.90x; all 19-lane checksums identical.

No API break; no FFI change (`hakodb.h` unchanged since v0.26.10,
`90BABF79...4A61D21`).

### v0.26.14 - refactor round: one scan candidate stream, one index-family delta, one pre-write admission stage

The **patch** release that carries the three consolidation refactors merged since v0.26.13 (no API break, no behaviour change; `hakodb.h` unchanged, `90BABF79...4A61D21`):

* **#789** (PR #799) - one shared scan candidate stream and rule set for every scan path (`Candidate`, `Matcher`, shared cursor/offset/early-stop helpers); removes duplicate filter/scan code paths; also fixes a satisfied-parallel pushed-offset double-skip.
* **#798** (PR #800) - one per-document `IndexManager::apply_doc_delta` covering secondary, composite, FTS, vector HNSW and traverse; one shared virtual-field encoder; traverse delta drops stale outbound edges; recovery refills backlinks on fresh snapshots and rescans clear only their own outbound edges.
* **#797** (PR #804) - one pre-write admission and mutation-resolution stage in front of `write_batch_internal`: per-operation `Put`/`Delete`/`Batch` + read-only checks before side effects, one audit entry per write, shared mutation-resolver (index lane fails closed on ORDER BY/LIMIT/OFFSET), single `upsert` shares the batch conflict resolver.

No API break; no FFI change (`hakodb.h` unchanged since v0.26.10, `90BABF79...4A61D21`).

### v0.26.13 - read-path round: dense postings, lazy row columns, OFFSET/cursor covering, pending-op overlay

The **patch** release that carries the rounds merged since v0.26.12:

**Query performance**

* **#787** (PR #791) - the secondary index's posting buckets are a sorted
  contiguous `PostingList` (`SmallVec`) instead of a per-key `BTreeSet`;
  snapshot bytes, order and semantics are unchanged. Residual `full_scan`
  ~0.95x warm / 0.92x cold, `projected_offset` ~0.93x / 0.87x.
* **#790** (PR #792) - lazy row-addressed dense per-field column foundation
  (`src/storage/row_columns.rs`, `StorageEngine::column_value`), pointer
  proof invalidation (#393), no eager write maintenance, fail closed on
  unsupported/stale rows. All standard lanes flat.
* **#786** (PR #793) - cover an OFFSET window over a single-field secondary
  index projecting the scan field plus one additional scalar field (key
  bytes + dense row column); OFFSET `0.84x` warm, `0.89x` cold;
  `full_scan` flat.
* **#785** (PR #794) - cover a keyset cursor window over a single-field
  secondary index with one extra projected field (`field > anchor` range
  filter or `start_after`/`end_before`, ascending and descending);
  cursor `0.87x` warm, `0.83x` cold; `full_scan` flat.
* **#788** (PR #795) - keep index-backed plans usable while index ops are in
  flight: the plan carries a live pending-op overlay, the executor drops
  stale index rows for touched ids and folds their current storage rows in
  through the matcher and sort. Read-your-writes immediately after a write
  ~100x faster (single put) / ~30x (200 queued ops); standard lanes flat.

No API break; no FFI change (`hakodb.h` unchanged since v0.26.10,
`90BABF79...4A61D21`).

### v0.26.12 - read-path round: covering range/cursor/offset, dispatch worker cap, projected winner decode, blob-backed index fail-closed

The **patch** release that carries the rounds merged since v0.26.11:

**Bug fixes**

* **#662** (PR #772) - a composite index over a blob-backed field (indexed
  under its link bytes) could claim an equality filter it cannot answer;
  the planner now fails closed to a sweep.
* **#661** (PR #773) - `ORDER BY` over a blob-backed field sorted by the
  link instead of the resolved value.

**Query performance**

* **#774** (PR #780) - covering reads extended to range scans
  (`CompositeIndexRange`, `SecondaryIndexRange`) and the projected lane,
  plus a header-only covering timestamp (`_time` parsed without decoding the
  document) and covering reported in `EXPLAIN`. `RUST_COVERING=both`
  `cursor`/`offset`/`projected_offset` ~1.5-1.9x; default lanes flat.
* **#779** (PR #781) - the composite covering aggregation answers an
  Eq-prefix `COUNT+SUM` before building the secondary posting `HashSet`;
  `aggregation` 0.108 -> 0.062 ms warm (1.74x), 0.192 -> 0.120 ms cold
  (1.62x).
* **#777** (PR #782) - effective query workers capped to the host's
  hardware threads (`clamp(1,8).min(max(4, available_parallelism))`):
  8-worker `full_scan` 0.68x, `projected_scan` 0.80x, `projected_offset`
  0.81x; 1- and 4-worker flat.
* **#778** (PR #783) - residual projected winner decode skips re-running
  the filter match and hoists projection prefixes; warm `projected_scan`
  0.97x, cold 0.96x.

No API break; no FFI change (`hakodb.h` unchanged since v0.26.10,
`90BABF79...4A61D21`).

### v0.26.11 - HQL DDL/EXPLAIN/expressions, index-DDL parity, raw-Between composite fix, faster batch overwrites

The **patch** release that carries the rounds merged since v0.26.10:

**Bug fixes**

* **#681** (PR #751) - the flat aggregation read a nested field as a top-level
  field (`SUM(profile.score)` answered 0) while the grouped fold read it
  through `get_path`; the flat path now consults `get_path` for dotted fields
  and HQL lowers the nested aggregate.
* **#748** (PR #752) - a raw `Operator::Between` filter plans like the
  `Gte`+`Lte` pair: secondary/composite range bounds, satisfied-by-index and
  limit pushdown.
* **#758** (PR #764) - a raw `Between` on a composite Eq-prefix range field
  returned every row of the prefix while reporting `satisfied_by_index: true`;
  the Between filter now joins the matched composite bounds.
* **#749** (PR #761) - batch overwrites re-indexed every field/family per
  row and the Patch prepare path took `indexes.read()` behind the index
  worker: the worker updates only changed keys (encoded-key comparison, log
  deltas only for changed composites) and the Patch path reads a definition
  cache; b2b indexed patch call 17.73 -> 3.20 ms, b2b upsert_batch 21.84 ->
  12.32 ms.

**HQL parity and grammar** (all HQL-layer, no engine change)

* **#753** (PR #765) - `COUNT(DISTINCT field)` and `USE INDEX` / `REQUIRE
  INDEX` clauses.
* **#754** (PR #766) - schema DDL: `SET SCHEMA ... FIELDS { ... }`, `CLEAR
  SCHEMA`, `SHOW SCHEMA`.
* **#755** (PR #767) - index DDL: `CREATE`/`DROP INDEX` across the
  secondary, composite, FTS, vector and traverse lanes, `SHOW INDEXES`.
* **#756** (PR #768) - `COALESCE`/`IFNULL` defaulting and `CASE WHEN ... THEN
  ... END` conditional projection.
* **#757** (PR #769) - `EXPLAIN <read statement>` returns the engine's plan
  report (hints reflected), never executing the inner statement.

No API break; no FFI change (`hakodb.h` unchanged since v0.26.10).

### v0.26.10 - COUNT(DISTINCT), index hints, the transaction gate, total-order floats, the patch regression fix

The **patch** release that carries the rounds merged since v0.26.9:

**Bug fixes**

* **#706** (PR #744) - the serializable transaction's commit bypassed the
  write admission gate: a read-only engine accepted `tx.commit(&db)` and a
  denied collection accepted it too. The read-only flag and the access rules
  moved into `write_batch_internal`, so every write entry passes them.
* **#702** (PR #746) - the `Float`/`Float` compare used `partial_cmp` while
  the `Int`/`Float` arms and the index key order use the IEEE total order. The
  compare now uses `total_cmp` everywhere: `-0.0 != 0.0`, equal-bit NaNs equal
  (result-set change, pinned by a new differential test).
* **#745** (PR #747) - the `patch` lane's ~15% warm regression from #701's
  per-value probe closure: a plain-String field (no int/float/bool/blob keys)
  probes one key directly; `patch` 1.041 -> 0.917 ms warm, 1.288 -> 1.179 ms
  cold.

**Features**

* **#723** (PR #742) - the index hint: `Query::use_index` / `require_index`
  pins the planner to a secondary field or a composite (fields joined with
  `,`), `require` errors when the index cannot legally serve the query,
  plan-cache keyed, `explain` reports requested vs honored; FFI
  `hk_query_index_hint`.
* **#720** (PR #743) - `COUNT(DISTINCT field)`: `AggregateOp::CountDistinct`
  (`count_distinct_<field>`), index posting-bucket count with the exhaustive
  claim, bounded sweep fallback, grouped per-group sets; FFI
  `hk_query_aggregate_count_distinct`.

No API break; two new FFI symbols: `hk_query_index_hint`,
`hk_query_aggregate_count_distinct`. The generated `hakodb.h` changes by
exactly those two symbols.

### v0.26.9 - The concurrent-PUT wedge fix, batch-upsert index resolution, wide IN/array/blob buckets, index-side DISTINCT

The **patch** release that carries four merged rounds since v0.26.8:

**Bug fixes**

* **#729** (PR #731) - concurrent `put_owned` + `get` permanently wedged the
  engine: `get_arc` held the shard read guard while `resolve_doc` re-acquired
  the same shard read lock. On a writer-preferring `RwLock` a queued writer
  parked the second read behind itself while waiting for the first guard.
  `get_arc` and `get_projected` now snapshot the blob state and drop the shard
  guard before resolving. Regression test
  `tests/suites/write_mutation/concurrent_put_read.rs` fails on the old code
  (30 s wedge) and passes with the fix.

**Performance**

* **#703** (PR #728) - class-keyed `IN`/`NotIn` buckets built once per query,
  O(values + rows): a wide-IN sweep drops from 522.85 to 19.09 ms warm (27.4x)
  and `in_id_wide` from 85.12 to 16.36 ms; `batch_upsert` 150.6 -> 44.2 ms.
* **#727** (PR #730) - batch upsert conflict resolution walks the index
  postings (one probe per row, pending-write overlay folded in) instead of one
  `IN` query over every row; `batch_upsert` 44.1 -> 26.9 ms warm (1.64x),
  14.9 -> 9.4 ms cold (1.58x). Wide-list `ArrayContainsAny`/`ArrayContainsAll`
  and blob `In`/`NotIn` use the same class buckets.
* **#724** (PR #740) - `DISTINCT` over one indexed field answers from the
  index postings' value order (one row per posting key, no document read on
  the projected lane), keeping the hash de-dup as the fail-closed fallback.
  `walk`/`walk_view` now refuse distinct loudly (they lent raw duplicate rows
  before) and `query_json`/`query_json_into` route distinct through the
  projected path.

No public API change and no new FFI symbol - the C header is byte-identical.

### v0.26.8 - The cold-scan fix, the SUM/AVG covering fix, the HQL point-read fast path, themed test binaries

The **patch** release that carries four merged rounds:

**Bug fixes**

* **#718** (PR #722) - the cold scan after a reopen regressed 23-28% in
  v0.26.7: the batch write path moved the encoded bytes into the inlined
  pointer instead of cloning them. The two `std::mem::take` arms are
  restored to `value.clone()`; the rest of the #390 bulk-load gain stays
  (`seed` 0.70x, `write` 0.79x vs v0.26.6). A cold-scan criterion bench and a
  regression test now gate the path.
* **#721** (PR #725) - `SUM`/`AVG` were counted once per operation sharing
  the same field on the composite covering aggregation path (3x for
  `[Count, Sum, Min, Max]`). The covering lane builds one target per
  distinct field; `Sum`/`Avg` fold once per key. A differential covering-vs-
  sweep regression test covers every op combination.

**Performance**

* **#390** (PR #715) - the bulk-load path: `HakoDoc::insert` uses the
  engine's field-name intern pool and one upfront backing capacity; the
  request path skips the projected-sidecar lock while empty, the tombstone
  probe while empty, the `live_keys` set when nothing is deleted, the
  watcher lock when no listener is registered, and the second
  `sorted_keys` search per document (`seed` 0.68-0.78x, `write` 0.79-0.81x,
  `transaction` 0.84x, `patch` 0.89x).
* **#711** (PR #713) - the upsert's conflict resolution reads the index
  while the writes are queued (the pending-op overlay) instead of falling
  back to a full scan (`upsert` lane **48x** faster warm, **37x** cold).

**HQL layer**

* **#710** (PR #719) - the narrow point read (`SELECT ... FROM c/id`) skips
  the parse and the lowering and calls `get_projected` directly (HQL point
  read 5.69 -> 2.13 µs/call); a bounded parse cache serves repeated
  scripts.

**Tests**

* **#695** (PR #717) - the 137 small integration test files moved verbatim
  into 16 themed binaries under `tests/suites/<theme>/`: integration test
  binaries **179 -> 57** (61 total incl. lib + doc), every test kept.

No public API change and no new FFI symbol - the C header is byte-identical.

### v0.26.7 - The bulk-load path: interned field names, moved encoded bytes, no second search

The **patch** release that makes the engine's **bulk load** (`write_batch`
with many documents) cheaper per document - the `seed` lane's gap.

**The profile first.** On the seed shape (10k documents, 20 x 500-row
batches) the lane split into ~35% document construction (`HakoDoc::default`
+ 11 `insert`) and ~45% the engine write (~3 µs/doc, dominated by `apply`
under the shard lock and the encode of the write loop).

**The change (generic, no new API, no format or FFI change):**

* `HakoDoc::insert` uses the engine's existing field-name intern pool
  (the same one `decode` already uses) and reserves one backing buffer up
  front - no fresh `Arc::from(String)` per field per document, no 4-8-16
  growth chain;
* the batch write **moves** the encoded bytes into the inlined pointer
  instead of cloning them (the WAL already holds its copy), for puts and
  patches;
* the deferred index-entry bookkeeping takes liveness from the map swap
  instead of a second `binary_search` over `sorted_keys` per document;
* the projected-sidecar invalidation is skipped while the sidecar is empty;
* a batch with no deletes no longer builds the `live_keys` set or probes an
  empty tombstone set;
* the collection-count update avoids the `entry` API's per-document
  collection-name clone;
* `notify_watchers_batch` returns before taking the lock when no listener
  is registered; `bump_versions_by_keys` takes a slice instead of cloning
  the key vector.

**The measurement** (box, 10 phases, both orders interleaved, 10k
documents, medians and CVs, warm and cold separate):

* `seed`: **99.0 ms -> 74.8 ms** (paired **0.774x**, 0 of 10 phases
  slower). Cold start: **96.3 ms -> 70.8 ms** (**0.805x**).
* `write` **0.843x**, `batch_write` **0.868x**, `patch` **0.909x**,
  `transaction` **0.914x** - the same move/no-search/no-clone changes.
* the other lanes are inside the null control's band.
* checksum parity: all 26 lanes, warm and cold, 10/10 phases each.
* the probe after: construction 3.57 -> 2.38 µs/doc, write alone 4.80 ->
  3.79 µs/doc, full seed lane 103.4 -> 57.6 ms.

The permanent artifact is the new `bulk_seed/seed_10k` criterion bench.

### v0.26.6 - The conflict resolution reads the index while the writes are queued

The **patch** release that makes the engine's **upsert** usable in a write
loop: the conflict lookup used to fall back to a **full collection scan**
on every call after the first, because the index worker had not applied
the previous call's write yet.

**The rule**

The index is updated **asynchronously**: a write that is still queued is
not in the index yet. A reader that trusts the index blindly answers "no
match" for a document that exists - and the upsert would insert a
**duplicate** (#704). So the resolution did not trust the index while any
write was pending: it scanned the collection instead. Exact, but
O(collection) per call - a sequential loop of 500 upserts over 10k
documents paid 500 scans.

The engine now keeps the **queued writes** (the index ops the worker has
not applied yet) per collection and folds them into the index answer:
the document that moved into the conflict value comes in, the one that
moved away drops out. The answer stays **exact** without waiting for the
worker, so the index is the answer again - and the scan remains the
answer whenever the index cannot serve the field (no secondary index for
it, a bound the index cannot answer exhaustively, an open-time recovery or
a backfill in flight).

**No semantics change**: the conflict resolution, the "taken id" error, the
multiple-match error, `UpsertOutcome` and the write order are as they
were. **No public API change and no new FFI symbol** - the C header is
byte-identical.

**The measurement**

* the box's lane A/B (10 phases, both orders interleaved, 10k documents,
  500 upserts): the `upsert` lane **1650.9 ms -> 34.2 ms** (a **48x**
  faster median; the paired per-phase ratio **0.021x**, 0 of 10 phases
  slower). Cold start: **1363.7 ms -> 36.8 ms** (**37x**; paired 0.027x).
* the `batch_upsert` lane (one resolution, one batch) is unchanged
  (1.00x) - it never scanned.
* the other lanes stay inside the null control's band (the null control:
  the same binary on both sides).


### v0.26.5 - The HQL write batch: the block and the inline multi-row forms

The **patch** release that carries the HQL **Phase 9**: the language's
write batch. The engine's batch write already existed (and was generic);
the phase adds the **language** surface - the block and the inline
multi-row form - over the engine's own calls.

**The two shapes**

* `BATCH; <statement>; ...; END;` - the statements contribute their
  mutations to **one** engine batch: atomic, in the statements' order.
  The reads inside the block see the **committed** state (the query-shaped
  statements resolve their query before the batch is applied, and the
  `UPSERT`'s conflict resolution is a read), so a block's own writes are
  not visible to the block's own reads;
* `INSERT INTO c VALUES {ID: 'u1', ...}, {...}` and `UPSERT INTO c
  CONFLICT email VALUES {ID: 'u1', ...}, {...}` - the SQL style's
  `VALUES (...), (...)`: one **object** per row, and the reserved `ID`
  member is the document's **key**, not a stored field. The rows go in
  **one** engine call.

**The rules**

* a transaction command inside a block is refused, a nested block is
  refused, and a read inside a block is refused;
* a block inside a transaction is the transaction's buffered mutations -
  the commit applies them as one batch, with the transaction's read-set
  and the engine's conflict detection (#691);
* the upsert's rule stays in one place: the plain path delegates to the
  engine's own upsert (`Hako::upsert` / `Hako::upsert_batch`), and the
  transaction and the block paths use the engine's resolution - so the
  language keeps no second copy of the conflict rule.

**The measurement**

* the criterion bench: the block's one engine batch against the
  per-statement script's 1000 batches - **1.94x faster** for the script
  (the engine's part: **2.45x**);
* the lane A/B: no regression on the 17 existing lanes (the paired
  per-phase medians inside the box's null band, the null control
  included, the checksum parity 34/34).

**The engine's touch**

* `Hako::upsert_batch`'s resolution is extracted into a crate-internal
  `Hako::resolve_upsert_batch` (the mutations + the outcomes, no write) -
  a pure refactor, so the HQL's block and transaction paths can compose
  it. **No public API change and no new FFI symbol** - the C header is
  byte-identical.

### v0.26.4 - The SQL surface: the aggregates, the groups, the HAVING, the join, the upsert and the distinct

The **patch** release that carries the HQL **Phase 8**: the SQL-shaped
commands the language had been missing. Every one of them lowers to an
**existing** engine call - the language adds no new engine machinery, and
the one engine capability they needed (the **distinct**) shipped as its own
**generic** round (#675): the Rust API, the C ABI and the JS SDK.

**The commands**

* `SELECT COUNT(*), SUM(x), AVG(x), MIN(x), MAX(x) FROM c` - the
  aggregate-only command: **one** row (the engine's
  `execute_aggregation`);
* `SELECT dept, COUNT(*) FROM c GROUP BY dept` - the grouped command:
  **one row per group** (the engine's `execute_grouped_aggregation`);
* `... HAVING count > 1` - the filter over the **groups** - it runs
  **before** the `LIMIT`/`OFFSET` (SQL's order), and it is the engine's
  three-valued logic;
* `JOIN books authors ON author = _id` - the engine's **keyed** join (an
  inner join; the inner fields ride in the reserved namespace);
* `UPSERT INTO c ID 'u1' CONFLICT email VALUES {...}` - insert, or update
  the document that holds the conflict target's value (the fields are
  merged; a taken id is **refused**, never overwritten);
* `SELECT DISTINCT dept FROM c` - **one row per distinct value** of the
  selected fields (the SQL rule: `DISTINCT` applies to the projected row).

**The engine's new capability (the distinct, #675)**

* the **Rust API**: `Query::distinct(field)` - the de-dup keys;
* the **page is cut after the de-dup** (the SQL rule: `LIMIT` counts
  distinct rows), so the plan carries no limit/offset and the cached plan's
  rebind leaves the offset alone;
* the **first occurrence** wins, in the engine's own row order, and the key
  covers **every** value shape (the type is part of the key: `Int(1)` and
  `Float(1.0)` are different keys);
* the **key set is capped**: past the cap the query **fails loudly**;
* the **refusals** (loud, never a silently wrong set): a distinct field
  **outside the projection**, a distinct query with an **aggregate** or a
  **group by**, and the **raw lane** (the JSON lane falls back to the
  decoded path, so the answer is the same);
* the **FFI**: `hk_query_distinct`; the **JS SDK**: `query.distinct(...)`.

**The ABI moves here**: the generated `hakodb.h` gains the one symbol, and
the header's md5 goes from `de3a635fedc6897c3252020ec844d9e2` to
`2433356ef8289546a77ffedad41b7061` (the diff is **exactly** the new
symbol - no other line moves). The document format stays **v5** and the
sync protocol does not change.

**The evidence**

The new suites: `tests/distinct.rs` (15 cases - the differential against a
hand-written de-dup, the page over the distinct rows, the nested/`id`/the
missing-field shapes, the plan parity, the refusals, the projected lane),
`tests/ffi_distinct.rs` (2), `tests/hql_distinct.rs` (12), and the Phase 8
suites of the aggregates, the `HAVING`, the join and the upsert. The full
suite: **1202 passed / 0 failed**, clippy **0 warnings**, rustdoc **0
warnings**.

The **lane A/B** (the #675 branch vs its merge base, 10 phases per side,
the orders interleaved, warm and cold separate, plus the NULL control):
**no lane is slower** - the warm query lanes are 0.94x-1.01x, and the one
cold flag (`composite_query` 1.20x, cv 87%) **disappeared in the second
sample** (0.95x). The checksums are **OK on every lane** in every round.

### v0.26.3 - The HQL surface in the FFI, the docs and the JS SDK

The **patch** release that carries the HQL **Phase 7**: the language was
usable from Rust only (`hakodb::hql`) - this release ships the **C ABI**,
the **SDK shape** and the **docs**.

**The FFI**

* the **seven** new symbols: `hk_hql_execute`, `hk_hql_begin`,
  `hk_hql_execute_in`, `hk_hql_commit`, `hk_hql_rollback`, `hk_hql_free`
  and `hk_hql_error_kind`;
* the **JSON row shape**: one object per row - the document's key under
  **`_id`** beside the output columns, in the **SELECT's order**. The key
  rides under `_id` (HQL's reserved, underscore-prefixed namespace, next
  to `_depth`/`_path`/`_score`) and **not** under `id`: the flat JSON has
  one `id` slot, and a document's own `id` field is common - under `_id`
  the two never collide. The shape is written **by hand** (a `serde_json`
  map sorts the keys, and a sorted row would lose the order the Rust API
  keeps);
* the **parameters**: a JSON object (the named ones) or a JSON array (the
  positional ones), converted with the engine's own `Value::from_json`
  rules;
* the **error class as a code**: `hk_hql_error_kind` - 1 = parse,
  2 = plan, 3 = runtime - so an SDK never string-matches the message. It
  is **separate** from the engine's `hk_error_last_kind` (the **engine**
  classification, e.g. the retryable conflict of a failed commit);
* **one implementation, not two**: the session's statement loop moved into
  `hql::execute_script`, so the Rust `HqlSession::execute` and the FFI's
  `hk_hql_execute_in` are the **same** loop and cannot drift;
* a **transaction is a session**, not a statement: the session holds the
  transaction state between the statements, so the commit carries the
  engine's own conflict detection.

**The docs**

* `docs/hql-reference.md` - the language reference (the commands, the path
  model, the projection, the WHERE, the expressions, the parameters, the
  rows, the transactions, the errors, the limits, the performance notes);
* `docs/hql-examples.md` - a runnable tour (the first query, the projection
  pushdown, the expressions, the order/limit/cursor, the point read, the
  nested path, the mutations, the transaction, the graph and the vector
  commands, the errors, the limits).

**The JS SDK** (the `hakojs` repo, its own PR and its own release):
`client.hql(script, params?)`, `client.hqlSession()` and `HqlError` - the
seven symbols bound in **both** backends (the Bun `dlopen` map and the
koffi table, with `HK_HqlSession` declared opaque).

**The ABI moves here**: the generated `hakodb.h` gains the seven symbols
and the `HK_HqlSession` opaque type - the header's md5 goes from
`cd7c5b0b4674bc96c23f70c466a4f280` to `de3a635fedc6897c3252020ec844d9e2`
(the diff is **exactly** the new surface - no other line moves). The
document format stays **v5** and the sync protocol does not change.

**The evidence**

The new suite (`tests/ffi_hql.rs`, 8 cases) pins the rows' JSON shape (the
key first, the columns in the SELECT's order), the collision rule (a
document's own `id` field keeps its name), the named and the positional
parameters, the session's commit and rollback, the three error classes and
the commit without a begin. No lane applies - the FFI is not on any lane's
path and the harness has no HQL lane - so the measurement is the
**structural** one: the header's diff plus the FFI tests.

### v0.26.2 - The HQL mutations and the transactions

The **patch** release that carries the HQL **Phase 6**: the language could
**read** (the Phases 2-5) but not **write**. This release ships the
mutation commands and the transaction commands - the engine's own writes,
the engine's own conflict detection, and no new engine machinery.

**The commands**

* `INSERT INTO <collection> ID <id> VALUES {<field>: <value>, ...}` -
  the engine's `put`: the engine's insert always takes the document's id
  (there is no id generation in the engine), so the language takes it
  explicitly - the id may be a parameter (`ID $id`);
* `UPDATE <collection> SET <field> = <value>, ... [WHERE ...]` - the
  engine's `patch_where`;
* `DELETE FROM <collection> [WHERE ...]` - the engine's `delete_where`
  (the soft delete);
* `BEGIN [TRANSACTION]` / `COMMIT` / `ROLLBACK` - the engine's
  `SerializableTransaction`.

**The rows**

| command | the id | the columns |
|---|---|---|
| `INSERT` | the document's id | the inserted fields (the `VALUES`' members) |
| `UPDATE` | empty | `updated` - an `Int`, the number of the patched documents |
| `DELETE` | empty | `deleted` - an `Int`, the number of the deleted documents |
| `BEGIN`/`COMMIT`/`ROLLBACK` | - | **no row** |

A mutation that matched nothing answers `updated = 0` / `deleted = 0` -
**not** an empty result.

**The transactions**

The transaction is the **engine's** `SerializableTransaction`: the reads
inside it feed the read-set, the writes are buffered as mutations, and
the `COMMIT` applies them with the engine's own conflict detection (a
conflict is a runtime error, never a silent overwrite). There is **no**
automatic retry - the caller retries the whole script.

Two shapes, one code path: the **script** form (`Hako::hql(script,
params)` - one call, the whole script) and the **session** form
(`Hako::hql_session()` -> `HqlSession::execute` - the transaction holds
**across the calls**, so a `BEGIN` in one call and a `COMMIT` in the next
are one transaction). The session is what the FFI's `hk_hql_begin` wraps
(v0.26.3).

**The limits** (the engine's own semantics, each pinned by a test):

* a **collection scan** inside a transaction does **not** register its
  documents in the read-set - the engine has no scan read-set; the point
  reads and the mutation targets do;
* the transaction's reads do **not** see its own **buffered** writes
  (there is no overlay): the writes land at the `COMMIT`.

**The refusals** (loud, never a silent wrong answer): a mutation on
`c/id` (the point read), a dotted assignment (`SET profile.city = ...` -
the engine's patch sets a **top-level** field), a `COMMIT`/`ROLLBACK`
without a `BEGIN`, and a second `BEGIN` in an open transaction.

**The ABI does not move**: the generated `hakodb.h` is byte-identical
(md5 `cd7c5b0b4674bc96c23f70c466a4f280`) - the phase adds no FFI symbol
(the HQL entry points land in v0.26.3). The document format stays **v5**
and the sync protocol does not change.

**The evidence**

The new suite (`tests/hql_mutations.rs`, 16 cases) is **differential**: the
`INSERT`/`UPDATE`/`DELETE` answer the same documents the engine's own
`put`/`patch_where`/`delete_where` touch (the counts, the patched fields,
the soft delete's visibility), the transaction cases pin the commit, the
rollback, the conflict and the refused shapes, and the limit case pins
the no-overlay read. No lane applies - the harness has no HQL lane and the
diff touches only the HQL module - so the measurement is the **rows**,
not a timing.

### v0.26.1 - The graph and the vector commands, the nested collections, the FFI mirrors, five wrong-result fixes

The **patch** release that carries the HQL **Phase 5** (the graph and the
vector commands), the **nested collection** family, the FFI mirrors of
that family, and **five wrong-result fixes** - each on its own PR with
its own measurement.

**The new capability**

* **The graph and the vector commands** (#633/#643) - `TRAVERSE`, `MATCH`,
  `NEAR` and `HYBRID`: the traverse scan, the node walk, the scored KNN
  and the RRF fusion. Every one of them is an existing engine call - the
  language only builds the plan. The walk's metadata rides in the row
  (`_depth`, `_path`, `_score`).
* **The full-path nested document family** (#637/#648) - the canonical
  nested collection name is the **full path** (`{parent}/{doc_id}/{sub}`),
  with the name builder and the nested put/get/delete/query helpers. The
  **legacy** derivation (`put_subdocument` ignores the parent collection)
  is **pinned and documented** (#636/#649) - it keeps its behavior, and
  the docs say exactly what it does.
* **The nested family in the FFI** (#647/#667) - the name builder and the
  put/get/delete/query mirrors, so a C/C++ consumer is not left out (the
  query mirror reuses the query executor's JSON egress - the same rows,
  the same projection, the same shape as `hk_query_execute`).
* **The unquoted multi-segment `FROM`** (#638/#652) - `FROM users/u1/orders`
  is the nested collection path (the full path), and a quoted literal
  stays literal.

**The wrong-answer rounds** (each its own PR, each its own measurement)

* #584/#660 - `patch_where`/`delete_where` on an **unindexed** field must
  not answer **0** documents: the index claim failed open, so the
  mutation silently touched nothing.
* #567/#664 - a secondary index over a **blob-backed** field must not
  claim the filter: the index stores the BlobLink, so the claimed rows
  disagreed with the sweep.
* #641/#646 - the traverse scan applied **neither** the negated groups
  nor the elemMatch clauses - it answered the rows the filters should
  have removed.
* #650/#665 - the traverse scan's residual filters decide a blob-backed
  value by the **filter's** type, not by the inflated type: the decoded
  lane could not tell a blob-backed `String` from an inline one, so the
  `Binary`/`In`/`NotIn` filters answered different rows than the sweep.
* #651/#666 - an elemMatch clause with an **empty** sub-filter list is
  **refused** (the widening matcher), not answered: it matched every
  document with a non-empty array.

**The other rounds**

* #635/#645 - the collection listing reports the **leaf** collection names
  (the nested path's last segment), not the top-level directory names;
* #655/#656 - the listing also reports a collection whose documents are
  still **pending** (in the open shard's RAM index, not yet on disk);
* #653/#654 - `TRAVERSE` accepts the NOT groups and the elemMatch
  clauses (the OR group stays refused);
* #644/#657 - the sync enumeration walks the collection tree, so a nested
  collection syncs;
* #658/#659 - the composite-grouping tests are serialized (the firing
  counter is process-global; a test fix, no behavior change).

**The ABI moves here**: the generated `hakodb.h` gains the **five** nested
family declarations (the name builder and the put/get/delete/query
mirrors) and #636's rustdoc for the legacy nested write - the header's
md5 goes from `1d576127a01812d04b7b3dc4ce7ae912` (the v0.26.0 tree) to
`cd7c5b0b4674bc96c23f70c466a4f280` (this tree). The document format stays
**v5** and the sync protocol does not change.

**A correction to the v0.26.0 entry**: that entry says the ABI "does not
move" and the header is "byte-identical" (md5 `1d576127…`). The header
**did** move: #612 added **two** symbols (`hk_query_where_array_all` and
`hk_query_where_array_contains_all`), so the v0.25.8 tree's header (md5
`3d1d69fb8c0fd18f30904a4d412486a0`) is **not** the v0.26.0 tree's. The
md5 was right; the byte-identity claim was not. The HQL rounds added no
symbol - the ABI moved in #612 and, here, in the nested family.

### v0.26.0 - The HQL surface: the core SELECT, the expression layer, the point read

The **minor** release of the HQL era. The HQL surface lands in three
rounds, and the consumers can **experiment** with it through the Rust
API (`hakodb::hql`).

The delta is additive and the **ABI moves by two symbols** - #612's
`hk_query_where_array_all` and `hk_query_where_array_contains_all`. The
generated `hakodb.h` is therefore **not** byte-identical to the v0.25.8
tree's (md5 `1d576127a01812d04b7b3dc4ce7ae912`, against
`3d1d69fb8c0fd18f30904a4d412486a0`); the HQL rounds themselves added no
symbol. *(Corrected in v0.26.1 - this entry first said the ABI "does not
move" and the header was "byte-identical", which was wrong.)* The document
format stays **v5** and the sync protocol does not change. The
**results** do change: two rounds fix wrong answers.

**The HQL surface (the new capability)**

The query language over the generic NoSQL API - a CQL/SQL-like command
language, designed in the open (the study: `docs/hql-design.md`, the
grammar, the AST, the lowering and the models behind the phases).

* **The core `SELECT`** (#626) - the filter, the projection, the alias,
  the order, the limit/offset and the cursor. The lowering is the
  engine's own API, so the planner, the index selection, the residual
  filters and the cursor window are the engine's, byte for byte. The
  result shape is one `HqlRow { id, fields }` per row - the columns in
  the SELECT's order, and a field the document does not carry is
  **absent** from the row, not `NULL`.
* **The expression layer** (#629) - the arithmetic (`+`, `-`, `*`, `/`),
  the closed and pure function set (`lower`, `upper`, `length`,
  `concat`, `abs`, `round`, `floor`, `ceil`, `timestamp`) and the
  explicit ISO-8601 -> timestamp conversion (the **zone is required** -
  a local time is ambiguous, and a silent guess is a wrong answer).
  There is **no type layer**: the arithmetic never coerces, a
  non-numeric operand is a runtime error, and there is no `now()` (a
  non-deterministic function would break the plan-cache key and the
  replay model).
* **The point read with the projection pushdown** (#632) -
  `SELECT ... FROM collection/id`, backed by the engine's new **generic**
  `Hako::get_projected(collection, doc_id, fields)`: the point read that
  decodes **only** the requested fields from the stored bytes (the hot
  cache projects in memory, the storage path decodes with the
  projection). The returned fields are the top-level names with the
  requested sub-paths pruned - the same shape the query path's
  projection returns. It keeps `get`'s contract: the admission gate, the
  read-path rule (a never-written collection is not registered), the
  audit entry and the resolved-blob values. The pushdown is measurable:
  **2.4x-3.1x** faster than the full read on the cache-miss path (20k
  wide documents, every measured read serving from the storage).

**The wrong-answer rounds**

- **A transaction conflicted forever on a NUL-containing document id**
  (#618) - the composite version key is parsed with `rsplit_once`, which
  only inverts the key when the document id contains **no** NUL. Such an
  id resolved to a nonexistent slot, so the commit validation compared
  the captured version against `None` and **every** serializable
  transaction reading such a document conflicted - no concurrency
  needed. The key is now parsed on the **first** NUL.
- **A same-id delete+put in one batch dropped the put** (#624) - the
  live apply was **two passes** (every put, then every delete), so a
  delete always won for the same id while the WAL (one pass, in the
  caller's order) replayed to the opposite state; the index worker had
  the same split, so the index lost the live row's postings too. The
  apply is now **one pass, in the caller's order**, and the index
  entries ride it. A second wrong result fell out of the same fix: the
  index worker applied the puts and then the deletes, and the removal is
  value-keyed - so a delete->put of the **same content** removed the
  live row's own postings and the index-only count answered `0` for a
  live row.

**The new query capability**

- **The element-wise comparisons** (#616) - "all elements satisfy X" for
  the non-equality predicates (every element of the array must satisfy
  the predicate), and `ArrayContainsAll` (the mirror of
  `ArrayContainsAny`). Two new `Operator` variants, appended at the end
  of the enum - the `Filter` struct is public with public fields, so a
  nested-filter field would break every literal construction in the
  wild.

**The promise**

The HQL surface is **experimental until v1**: the grammar, the AST and
the Rust API may change in a minor release until the HQL completion. The
engine's existing API, the document format and the sync protocol are
unchanged; the generated header moves only by the two symbols named
above.

**The evidence**

- Each round measured its own shape on the box: the 17 lanes (20
  phases, both orders interleaved, warm and cold, the medians **and**
  the CV) with the **null control** (the base against itself) for both
  temperatures, and a probe for the round's own shape.
- The HQL rounds: the **no lane slower** verdict on every round, the
  checksum parity on every lane, and the HQL differential tests (the
  HQL script and the hand-written Rust `Query` on the same fixture
  answer the same rows) as the correctness gate.

### v0.25.8 - The reference join, the parallel map and the blob-filter fix

Three rounds, each on its own pull request, each with its own
measurement.

The delta is additive and the **ABI does not move**: the generated
`hakodb.h` is **byte-identical** (md5
`3d1d69fb8c0fd18f30904a4d412486a0`), the document format stays **v5**
and the sync protocol does not change. The **results** do change: one
round fixes a wrong-answer family.

**The wrong-answer round**

- **`NotIn`/`Between` on a blob-backed field decided on the link, not
  on the bytes** (#566) - the two operators carry an array right-hand
  side, so the blob resolver left them unresolved and the caller fell
  back to comparing the raw link: a blob whose bytes **are** in the
  list was falsely **kept** (`NotIn`), and a blob whose bytes are
  **between** the bounds was falsely **dropped** (`Between`). The
  inline field answered the opposite (correct) way for both - the
  same filter must give the same verdict whether the field is inline
  or a blob. The resolver now decides both on the resolved bytes
  (`NotIn` as the negation of the per-element `In` decision,
  `Between` as `Gte(lo) && Lte(hi)`).

**The new capabilities**

- **The reference join** (#605) - a `Value::Reference { collection,
  doc_id }` was only reachable as a graph walk; there was no join shape
  for it. `Hako::join_references(query, join)` with
  `Join::by_reference(collection, on_outer)` reads the join key as a
  reference: the inner row is the referenced document. A reference to
  another collection, a deleted target and a value that is not a
  reference are **no match**; the LIMIT/OFFSET still cut the joined
  rows, and the outer scan is shared with the keyed and the hashed
  shapes.
- **The parallel map** (#607) - the map-style API ran the caller's map
  on the calling thread, one row after another.
  `Hako::query_mapped_parallel` (and the fallible
  `query_try_mapped_parallel`) runs it in the worker threads: the
  closure is `Fn(&str, &HakoDoc) -> R + Send + Sync + 'static`, the
  output is `Send`, the mapped rows come back in the **row order** (not
  in completion order), and the fallible twin aborts with the **first
  error in row order** and returns **no partial page**. The map runs
  **after** the page cut, so it never sees a row the caller would not
  get, and it does not enter the query, the plan or the plan cache. The
  sequential twins are untouched - a caller that does not need the
  parallelism pays nothing for it.

**The evidence**

- Each round measured its own shape on the box: the 17 lanes (20
  phases, both orders interleaved, warm and cold, the medians **and**
  the CV) with the **null control** (the base against itself) for both
  temperatures, and a probe for the round's own shape.
- The #566 verdict is the **row set**: on 2,000 blob-backed rows the
  base answered **2000** rows for `NotIn [row 0's bytes]` (the blob
  whose bytes ARE in the list was kept) and **0** rows for `Between` in
  an OR group (the blobs whose bytes are inside the bounds were
  dropped); the fix answers **1999** and **801** - the same times on
  both sides.
- The #605 probe: the reference shape answers the **same rows, the same
  order and the same checksum** as the keyed join it generalises, at
  the same cost (a point read per outer row).
- The #607 probe: the parallel map answers the **same rows, the same
  order and the same values** as the sequential one and takes **~3.6x**
  less time on the caller's work (424.7 ms -> 116.7 ms over 2,000
  rows).
- The lane parity, every round: the checksums are identical on both
  sides (17/17 OK, warm and cold, in all four runs per round). Where a
  lane flagged outside the box's own band, the control settled it (the
  identical binary swings the same lanes by the same magnitude).
- The full test suite green on every round (the websocket-sync
  room-choice test is skipped by the repo's standing rule - it starts
  local servers and hangs in the sandbox) and `cargo clippy
  --all-targets` with zero warnings on every round.

**The source-level note**: `Hako` gains `join_references`,
`join_references_with_cancel`, `query_mapped_parallel` and
`query_try_mapped_parallel`; `Join` gains the `by_reference`
constructor. All additive - no type changed shape, so the release stays
a patch.

### v0.25.7 - The query answers the same rows the sweep answers

Thirty-four rounds, each on its own pull request, each with its own
measurement. Thirty-eight pull requests in all - the rounds plus the
contributor guide, the FFI symbol rename that rode the LIKE round, a stale
test assertion and the session's standing rules.

The FFI gains three symbols (`hk_query_where_like`,
`hk_query_where_ends_with`, `hk_query_where_not_json`); nothing else
changes in the ABI, the Rust API is additive only, the document format
stays v5 and the sync protocol does not change. **The results do change**:
this round fixes a family of wrong-answer bugs.

**The plan-cache family** (a cached plan answered a *different* query)

- **The cache key ignored the OR groups** (#517) - two queries that
  differed only in their OR groups shared a plan, so the second query
  answered the first one's rows.
- **The cache key ignored the projection** (#522) - a projected query and
  its unprojected twin shared a plan.
- **The cache key hashed the projection, not the GROUP BY fields** (#522)
  - the grouped and the plain query collided.
- **The cache key hashed the value, not the contents** (#523) - a Binary
  or Map value hashed by its pointer, so two different values collided.
- **The rebind rewrote the scan but not the predicate** (#524) - a cached
  plan's scan bounds moved to the new range while its filter stayed on the
  old one.
- **The cache key collided on an array-valued cursor anchor** (#545) - the
  anchor's pointer, not its contents.

**The planner family** (the plan itself was wrong)

- **An OR group was planned as an exact index lookup** (#516) - a group
  with a non-`Eq` operator probed one exact key and answered with the
  rows of that key alone.
- **A numeric id pattern matched a string-only operator** (#518) - and an
  id filter compared its numeric pattern **lexically** (#521), so `id > 9`
  answered with `id > "10"`'s rows.
- **An elemMatch clause was cut by the LIMIT** (#508) - the TopN lane
  stopped at the candidates, not at the matches.
- **The composite walk could serve the row set** (#505) - the tree's
  dropped documents (the ones missing an indexed field) were exactly the
  documents the query rejects.

**The candidate-budget family** (the page was cut over the *candidates*)

- **The id-order scan's offset cut over the raw rows** (#553) - the
  offset skipped rows, not matches, so the page came back short.
- **The composite prefix-order plan cut over the candidates** (#554) - the
  same shape on the composite route.
- **The full-text scan truncated its candidates before the residual
  filter** (#564) - the same shape on the FTS route.
- **An OR group truncated the scan's candidates** (#582) - the same shape
  on the OR route.

**The index-claim family** (the index's exhaustiveness claim was not
exhaustive - the index route hid rows the sweep answers)

- **The numeric-alternatives union was not exhaustive** (#526, #535) -
  the union probed the canonical spellings only, so a stored `"0005"`
  vanished from an `Eq Int(5)` answer.
- **A numeric range over a mixed Int/Float field** (#560) - the index's
  tag order keeps the two types apart, the compare joins them.
- **The aggregation fast path answered from one numeric key** (#561) -
  and from one numeric **spelling** (#570).
- **A String bound over a numeric field** (#562) - and a Bool bound
  (#569).
- **An `Eq` filter with a Bool value lost the Int(0)/Int(1) rows** (#573)
  - the bool bridge accepts them, the union enumerates no numeric
  spelling for a Bool.
- **The gate failed closed for every field without a secondary index**
  (#590) - the sweep is the correct answer, but it is the slow one, and
  it dropped the composite route that could have served the query. The
  gate now fails closed only for the fields an index actually claims.

**The cursor family**

- **The fused residual lane declined a cursor page whose scan carried the
  bounds** (#549) - the cursor page fell to the materialising path.
- **A cursor page's range bounds did not meet the filter's bound** (#550)
  - the page could run past the filter's range, and it ignored the ORDER
  BY's direction.

**The aggregation family**

- **The index-only aggregation over a range filter** (#543) - a new lane.
- **The aggregation fast path answered a query with an elemMatch
  clause** (#555) - the fast path counts the postings, so it cannot
  decide an element-level predicate.

**The new capabilities**

- **The logical NOT** (#503) - a negated filter group, with its FFI symbol
  (`hk_query_where_not_json`).
- **The null and exists operators** (#504) - `isNull`, `isNotNull`,
  `exists`.
- **The LIKE pattern and the EndsWith suffix operators** (#507) - with
  their FFI symbols (`hk_query_where_like`, `hk_query_where_ends_with`).

**The config**

- **effective_config() omitted the static open-time knobs** (#585) - the
  blob threshold, the mmap size, the page size, the page cache, the
  compaction threshold, the inlined-memory cap, the WAL reserve and the
  columnar sidecar flag are now reported, so a downstream that sets them
  can verify the override took effect. The encryption key is never
  reported.

**The perf**

- **The query path paid for work it could not use** (#513) - the hot
  path's allocations and locks.
- **A query that cannot touch the index waited for the index lock**
  (#511).
- **A pushed scan page disqualified the fused lane** (#578) - the rule
  is now structural (a candidate budget may only ride a plan whose every
  candidate is a match).
- **The OR groups, the elemMatch clauses and the NOT groups ride the
  fused lane** (#579) - the matcher already decides those shapes; the
  gate's refusal was the only thing keeping them out.

**The evidence**

- Each round measured its own shape on the box: the probe A/B (five
  rounds, both orders, interleaved; the medians and the CV) + the null
  control (the base side twice) + the 17 lanes, warm and cold. The
  verdict is the **row set**: the base answered the wrong rows in every
  wrong-answer round (the short page, the lost Int rows, the wrong
  count, the wrong sum, the dropped OR-group rows).
- The lane parity, every round: the checksums are identical on both
  sides (17/17 OK, warm and cold). Where a lane flagged outside the
  +/-5% band, the change's own route never touches that lane (the point
  reads, the cursor page, the write path, the full-text route), and the
  base-against-itself null control measures the box's own spread on the
  same lanes.
- The full test suite green on every round (the websocket-sync room-choice
  test is skipped by the repo's standing rule - it starts local servers
  and hangs in the sandbox) and `cargo clippy --all-targets` with zero
  warnings on every round.

**The source-level note**: the `SecondaryIndex` gains eight flag getters
(`has_int_key`, `has_float_key`, `has_bool_key`, `has_string_key`,
`has_numeric_string`, `has_noncanonical_numeric_string`,
`has_bridge_int_key`, `has_mixed_numeric_keys`) and `Query` gains the
`where_is_null`, `where_is_not_null`, `where_exists`, `where_not` and
`where_not_any` builders - all additive.

### v0.25.6 - The index speaks the value order and the cursor speaks the whole key space

Twenty-two rounds, no change to the FFI/ABI (the generated `hakodb.h` is
byte-identical), no change to the document format (v5 only), no change to
the query results.

**The index family** (each one on its own PR, each one with its own
measurement)

- **The secondary index's key order was the encoded order, not the value
  order** (#472) - the posting list was keyed by the **encoded** value, so
  an ORDER BY over a secondary index returned the rows in the encoded
  order (`"10"` before `"9"`) and a range across zero **panicked**. The
  postings are now keyed by the value.
- **The composite index's key order was the encoded order, not the value
  order** (#473) - the same shape on the composite tree: an ORDER BY over
  a composite index returned the encoded order and a leading range over
  the negative numbers **panicked**. The keys are now ordered by value.
- **An index-served ORDER BY dropped the documents that lack the ordered
  field** (#476) - the secondary index only carries the documents that
  **have** the field, so the index-served ORDER BY answered a page that
  was **missing** the documents without it. The scan now adds them.
- **The same drop, on the composite index** (#477) - the composite index
  only carries the documents that have **every** field of the key, so an
  index-served query dropped the documents missing one of them. The scan
  now adds them.
- **The secondary index's create-time backfill could index a stale state**
  (#459) - the backfill read the document through a pointer snapshot, so
  a write that landed while it ran left the **old** value in the index.
  The backfill now re-reads the current state under the index lock.
- **The lazy collection load could index a stale state** (#461) - the
  same shape on the lazy-load path: the collection was loaded and
  indexed from a snapshot, so a write that landed during the load was
  indexed with its previous value.
- **The secondary scan trusted the posting list** (#452) - the P6 path
  (the point scan) answered from the posting list without re-checking
  the row, so a stale posting answered a query with a row that had moved
  away.
- **The vector backfill could overwrite a fresh embedding with a stale
  one** (#470) - the backfill wrote the embedding it read at the start of
  its scan over a vector that had been re-embedded in the meantime.

**The cursor family** (the cursor is a point in the order, and every lane
must honour it)

- **The scan path ignored the cursor window entirely** (#482) - a query
  with a cursor (`start_after` / `end_before`) answered the **first page
  again** on every page: the scan carried the bounds in the plan but
  never applied them. The window is now applied over the ORDER BY key
  space, before the offset and the limit. The rule: the cursor names a
  **point** in the order, an exclusive bound skips the anchor's whole
  **tie group** and an inclusive one keeps it.
- **The traverse path ignored the cursor window entirely** (#486) - the
  same shape on the traverse path, which never walks the index scan the
  planner baked the bounds into. The window is applied there too.
- **The grouped-aggregation path ignored the cursor window entirely**
  (#487) - the same shape on the grouped path: the window is applied over
  the group key space, after the sort and before the offset and the
  limit.
- **A composite cursor repeated the anchor row and dropped the end
  bound's tie group** (#480) - the composite range's lower bound was
  inclusive when it should have been exclusive, so the anchor row came
  back on every page, and the upper bound dropped a tie group it should
  have kept.
- **A composite cursor bound built from a partial tuple compared against
  a NULL-padded key** (#481) - a cursor that names fewer fields than the
  composite key was padded with NULLs and compared as a **longer** key,
  so the bound landed in the wrong place of the key space.

**The traverse family** (the walk must rank and filter the whole hit set)

- **The traverse ORDER BY ranked only the page-sized prefix of the walk**
  (#488) - the walk was capped at `limit + offset` hits, but the sort
  ranks the hits: the ORDER BY only ever saw the first page of the walk,
  so the answer was the page-sized prefix sorted, not the page of the
  whole walk sorted. The cap is now lifted when the query carries an
  ORDER BY. The unordered walk keeps its cap (the BFS order IS the
  answer).
- **The traverse residual filter cut the page short** (#494) - the walk's
  cap counted the **candidates**, but the residual filter runs **after**
  the walk, so most of the candidates were then dropped and the page came
  back short (often empty); with an `OFFSET` the rows were lost between
  the pages. The cap is now lifted when the query carries residual
  filters - the scan path's own contract.
- **The traverse ORDER BY and its cursor window ignored a dotted path**
  (#496) - the traverse path read the ORDER BY value with a **flat**
  lookup (`doc.get`), while the decoded path, the projected path and the
  composite index read the **path** (`doc.get_path`). A traverse query
  with `order_by("profile.age")` therefore **sorted by nothing** (every
  row compared equal, the page kept the walk order) and its **cursor
  page came back empty** (the window compared `Value::Null` against the
  anchor). The traverse path now reads the path.
- **The traverse residual filter ignored a dotted path** (#497) - the
  same flat lookup, in the residual check: a dotted filter never found
  its value, every hit's field read as absent, and the traverse query
  returned **no rows at all** while the same filter on the scan path
  returned the matching rows. The traverse path now reads the path.

**The projection and the engine family**

- **A projected query returned the rows in the scan order when the ORDER
  BY field was outside the projection** (#397) - the projected row did
  not carry the ORDER BY field, so every row compared equal in the final
  sort and the rows kept the scan order. The field is now pulled into the
  row (and the row's field list stays sorted, so the lookup finds it).
- **A projected query with a dotted ORDER BY returned the rows in the
  scan order** (#467) - the same shape with a **dotted** path: the row
  carried the top-level field, not the path, so the sort's lookup found
  nothing.
- **The touch path and the backfills took the shard and the index lock in
  opposite orders** (#462) - an **ABBA deadlock** between the touch path
  and the backfills. The touch path no longer holds the shard lock
  across the index lock.
- **The recovery rescan wiped a write that landed during its scan**
  (#491) - the open-recovery rescan took the collection's "touched" flag
  **before** the slow disk scan and used that sample at the wipe point, so
  a write that landed **during** the scan was wiped with the stale
  collection. The flag is now re-read **at the wipe point** (under the
  index lock).

**The one test fix**

- **#453** - the grouped count must wait for the pending index op: the
  test read the count while the index update was still in flight.

**The evidence**

- Each round measured its own shape on the box, with the row set as the
  verdict: the base answered the wrong rows in every round (the encoded
  order instead of the value order, the dropped documents, the repeated
  anchor row, the empty cursor page, the short page, the empty filtered
  page).
- The lane parity, every round: the checksums are identical on both
  sides (34 OK, 0 MISMATCH) and every lane inside the noise band - the
  null control (the same base binary on both sides) puts every flagged
  lane back inside the harness's own variance. The harness has **no
  traverse lane**, so none of the traverse rounds can move it.
- The full test suite green on every round (the known flakes - the
  cloud-sync room choice - are pre-existing) and `cargo clippy
  --all-targets` with zero warnings on every round.

**The one source-level note**: `QueryPlan` (a public struct with
all-public fields) gains the `cursor_window` field. An external
struct-literal construction of `QueryPlan` must add it; nothing in the
crate, the FFI or the SDKs constructs one.

### v0.25.5 - The stale-index family closes: the postings, the composite scan, the virtual backfill

Five rounds, no change to the FFI/ABI (the generated `hakodb.h` is
byte-identical), no change to the document format (v5 only), no change to
the query results.

**The bug fixes** (each one on its own PR, each one with its own
measurement)

- **The delete path left the virtual-field postings behind** (#441) -
  `IndexManager::remove_document` removed the posting of the doc's
  **fields** with `doc.get(field_name)`, but the virtual fields ("id",
  "_time") are not doc fields: the insert path resolves them from the key
  and the metadata. The deleted doc kept its posting and the **index-only
  aggregation** (which counts the posting list without reading the
  documents) counted a doc that no longer exists. The removal now
  delegates to the shared `unindex_document` helper, which resolves the
  virtual fields on both sides.
- **A patch to an FTS field never re-indexed the document** (#442) - the
  write path has two patch shapes: the fast path (the patched fields are
  not indexed -> the doc is patched in place) and the slow path (an
  indexed field is patched -> the doc is merged and re-indexed). The "is
  this field indexed?" set was built locally and missed the **FTS** family
  (and the vector family), so a patch to an FTS field took the fast path:
  the inverted index never learned the new text and the document became
  unfindable. The set is now the shared `Hako::indexed_fields_for`.
- **The sync-apply paths did not carry the old state** (#443) - the
  index-update op carries the doc's PREVIOUS state so the worker can drop
  the old postings. The local write path captured it under the shard write
  lock; the **sync-apply** paths (`cloud_sync.rs`, `sync_core.rs`) did
  not, so a replicated put that replaced a local doc left the old posting
  behind. Both paths capture the replaced bytes under the shard write lock
  now.
- **The composite index scan returned a stale row** (#444) - the scan
  **trusts the tree**, so a composite key that still carries the
  document's OLD value answered a query with a row that moved away. The
  create-time backfill made the window permanent: it reads the documents
  through a pointer **snapshot**, so a write that lands while it runs
  leaves the snapshot pointing at the document's previous bytes, and the
  backfill inserts the old key - a key that outlives the write. Three
  parts now: the backfill indexes the **current** state (it re-checks the
  pointer under the index lock), the index op is queued **inside** the
  shard write lock (the pending counter is raised before the new document
  is visible), and the scan verifies the row it returns **while an index
  update is in flight** (the per-collection counter rides on the plan).
  The budget counts the **verified** rows, so a stale entry costs a
  fetch, never a wrong row and never a short page. The paths that answer
  from the index without reading the row (the covering scan, the
  index-only aggregation) refuse to answer while an update is in flight.
- **A secondary index on a virtual field came up empty** (#446) - the
  create-time backfill filtered the documents with `doc.get(field)`, but
  the virtual fields are not doc fields, so the filter dropped every
  document. The filter now lets them through (the shared backfill helper
  already resolves them the same way the insert path does).

**The test races** (each one on its own PR)

- **#447** - `tests/index_routing.rs::filter_eq_rides_secondary_index_when_ready`
  waited for the **backfill** to drain, but the planner's readiness gate
  needs three things (`indexes_ready`, no backfill, no pending index ops).
  Under the full-suite load the assertion could run while the worker still
  held pending ops, and the planner took its not-ready fallback. The test
  now waits for the engine's own contract (`await_quiescent`).
- **#450** - the two `util::log` tests share the **global** sink and race
  each other (Cargo runs a binary's tests in parallel). One test now owns
  the sink end to end.

**The evidence**

- The lane parity, every round: the checksums are identical on both
  sides, every lane inside the noise (the widest is the write lane, the
  box's known bimodal lane). The **composite query lane** - the one the
  #444 round touches - is 1.00x warm and 1.04x cold (a 13% CV: noise),
  and the **index_build** lane - the one the #446 round touches - is
  1.00x warm and 1.00x cold.
- The #444 round: the create-time backfill race on the base returns 4000
  rows where there are 3999 (the stale key answers); the fix returns
  3999. An **unconditional** per-row verification was measured and
  rejected: +59% on the composite lane, so the verification runs only
  while an index update is actually in flight (one atomic load per row
  in the steady state).
- The #446 round: on the base an index on "id" created after the docs
  comes up **empty** - the count is 0 instead of 1 and the row path
  returns **no rows** for a document that exists and matches.
- The full test suite green on every round (607 tests; the known flakes -
  the cloud-sync room choice, the clock blackhole, the quickwins drop, the
  traverse edge walk - are pre-existing) and `cargo clippy --all-targets`
  with zero warnings on every round.

**The one source-level note**: `QueryPlan` (a public struct with
all-public fields) gains the `index_pending` field. An external
struct-literal construction of `QueryPlan` must add it; nothing in the
crate, the FFI or the SDKs constructs one.

### v0.25.4 - The query gaps close: Between, GROUP BY, the map-style API, the keyed join

Twelve rounds, no breaking change, no change to the document format (v5
only). The generated `hakodb.h` gains exactly three declarations (the
`Between` and the two GROUP BY calls); the map-style API and the join
are Rust-side only.

**The new query shapes**

- **A `Between` operator** (#420) - one predicate that carries two
  bounds: `Operator::Between` with the bounds in `Filter.value` as
  `Value::Array([lo, hi])` (inclusive on both ends). It desugars in
  `Query::where_filter` into `Gte` + `Lte`, so every existing path (the
  planner, the plan cache, the FFI) sees the two bounds it already
  knows. The FFI gains `hk_query_where_between`, and the plan cache
  hashes the bounds, so two different `Between` filters never share a
  plan.
- **GROUP BY, stage 1** (#426) - `COUNT(*)` grouped by a
  **secondary-indexed** field is answered from the posting lists (no
  scan): `Query::group_by`, `QueryBuilder::group_by`/`group_count`,
  `Hako::execute_grouped_aggregation -> Vec<GroupRow>`, `GroupRow { key,
  values }`, and the FFI `hk_query_group_by` +
  `hk_query_execute_grouped_aggregation`. The group key is decoded with
  `index_key::decode_scalar`, and `ORDER BY` on the group field flips
  the order. The grouped count refuses another aggregate, more than one
  group field, any filter/OR/elemMatch, and a field with no secondary
  index - and it waits (bounded) for the index to be ready, because it
  has no scan fallback.
- **The map-style result API** (#428) - `Hako::query_mapped`,
  `query_try_mapped`, `query_mapped_projected`: a query/cursor/range/
  offset page mapped by a caller's function. The map runs on the calling
  thread **after** the page is cut (stage 3 - the map inside the worker
  threads - stays open), so it is not part of the plan and not part of
  the plan-cache key.
- **The keyed join** (#430, #436) - `Hako::join` / `join_with_cancel`,
  `Join::by_id` / `by_field` / `with_fields`, `JoinRow { outer_id,
  outer, inner_id, inner }`. An inner join: the outer row is looked up
  in the inner collection (by the inner document's id, or by an inner
  field with a secondary index - one-to-many). The LIMIT/OFFSET count
  the **joined** rows, the key is byte-exact, the order is the outer
  query's order, the outer rows are materialised first (a join never
  holds two shard locks at once), and the inner side must be indexed
  (an un-indexed inner field is refused - it would be a cross product in
  disguise). Stage 2 (the hash join for an un-indexed inner field) and
  stage 3 (the reference join as a query shape) stay open in #409.

**The bug fixes** (each one on its own PR, each one with its own
measurement)

- **A projected query with `limit = 0` returned one row** (#413) - the
  projected lane now returns an empty page.
- **A projected query ordered by `_time` returned the rows in id order**
  (#412) - the placeholder sort arm is gone.
- **A projected query with a residual filter and an offset skipped
  candidates, not matches** (#421) - the early offset drain now runs
  only when every candidate is a match.
- **A numeric-string bound compared in the wrong direction against a
  stored `Int`/`Float`** (#422) - `score >= "8"` returned the rows
  *below* 8. The cross-type comparison keeps the **stored value's**
  direction; the `Eq`/`Ne` rules are unchanged.
- **An array-valued filter hit a stale cached plan** (#424) - `In [1]`
  and `In [3]` hashed the same (the array's discriminant only), so the
  second query answered with the first query's rows. An array-valued
  filter now hashes its **contents**.
- **The header build panicked when the header was unchanged** (#431) -
  cbindgen 0.28 reports "nothing to write" for a byte-identical header
  and `build.rs` read that as "the write failed". The build script owns
  the write now: it renders the bytes once, refuses an empty header,
  and skips the write when the bytes are unchanged (the mtime stays).
- **The keyed join returned a stale inner match** (#436) - an update
  that changes a document's indexed field leaves the old posting in the
  secondary index, and the join took the posting's ids as the matches.
  The join re-checks the key on the fetched document now, the same way
  the plain query path re-checks the filter.

**The evidence**

- The lane parity, every round: 17/17 checksums OK, the `ms` ratios
  inside 0.86x - 1.16x. The outliers are the build's code-layout
  lottery, not work: a control build with a **comment-only** change
  (zero code difference) moves the same lanes by the same magnitude
  (0.90x - 1.16x) in the opposite direction.
- The new shapes, measured on the box: the grouped count is **8.5x
  warm / 8.1x cold** faster than the same count over a scan (the
  posting lists against the collection), the `Between` filter is at
  parity with the two bounds spelled out, the map-style API is at
  parity with the caller's own loop (1.00x warm, 1.04x cold), and the
  keyed join is **6.5x warm / 5.5x cold** faster than a filtered query
  per outer row.
- The fused residual lane (#418) admits a **mixed** filter shape now
  (at least one byte-safe `Eq` conjunct): **2.8x warm / 2.9x cold**
  faster on that shape, the `Eq`-only shape unchanged.
- The full test suite green (93 targets) and `cargo clippy --all-targets`
  with zero warnings on every round (the `--no-default-features` build
  is warning-free too).

### v0.25.3 - The projected residual lane gets the workers

One round, no public API change, no FFI/ABI change (the generated `hakodb.h`
is byte-identical), no change to the document format (v5 only), no change to
the query results.

- **The projected residual lane filters its candidates in the workers.** The
  projected lane is the path the SDK/FFI uses: `hk_query_execute_ex` with a
  projection goes to `Hako::query_projected_with_cancel`, and a query whose
  filter no index can satisfy rides the *projected residual* lane. That lane
  was fully serial - the calling thread walked the candidates one by one,
  looked each one's pointer up in the primary index, read its bytes and
  decided the filter, and only then decoded the winner's projected fields.
  The lane now walks in chunks like the decoded lane has since v0.25.2: the
  pointer lookup, the read, the filter and the winner's decode all run in the
  workers, and the chunks are filtered in parallel. The chunk order is the
  walk order, so the page is row-for-row identical to the serial lane's, the
  offset/limit accounting is unchanged, and the legacy contract (a match
  whose projection cannot be decoded is counted but dropped from the page) is
  kept. Every SDK that sets a projection picks this up with no SDK change:
  the FFI/ABI does not move.
- Evidence: the projected residual shape (an unindexed `name` filter +
  `ORDER BY key` + `select(key,score)`, 10k docs, 10 phases with both orders
  interleaved, medians **and** CV) is **1.41x faster** - 0.886 -> 1.250 ms
  warm (CV 4.3 % / 1.4 %) and 1.224 -> 1.740 ms cold (CV 2.1 % / 0.7 %) on the
  engine path, and 1.176 -> 1.654 ms on the FFI path (Bun + `@hakodb/client`,
  two native libs). Every other lane is at parity (0.98x-1.02x). The checksum
  stays `100:123750`, the generated `hakodb.h` is byte-identical, the C++
  `hakobench` gate PASS, the full test suite green (84 targets) and
  `cargo clippy --all-targets` clean.

### v0.25.2 - The residual (unindexed) scan lane gets parallel and projected

One round, no public API change, no FFI/ABI change (the generated `hakodb.h`
is byte-identical), no change to the document format (v5 only), no change to
the query results.

- **A projected scan no longer falls off the fused lane.** The residual lane
  (a scan whose filter no index can satisfy) used to require an empty
  projection, so a projected query fell back to the pointer path and
  materialised **every** candidate before filtering - 8x slower than the same
  query without a projection. The decoded path applies the projection after
  the page is cut, so the exclusion bought nothing: the lane now accepts a
  projection and decodes its winners with the same projected decoder the
  pointer path uses, so both paths return the same document shape.
- **The residual lane filters its candidates in parallel.** The walk collected
  the candidates in scan order and filtered them one by one on the calling
  thread; the candidates are now filtered in chunks by the worker pool, and
  the chunk order is the walk order, so the page is row-for-row identical to
  the sequential lane's. The chunk size follows the selectivity the previous
  chunk showed, so a small page still ends inside the first chunk and visits
  no candidate the sequential lane would not have visited.
- **The candidate's read and its primary-index lookup moved to the workers.**
  The chunk first carried the document bytes, then the pointer (the worker
  that filters a candidate reads it), then only the document id (the worker
  that filters a candidate looks the pointer up). The serial walk is now down
  to the index iteration and the chunk push - the two things it must do
  alone. The page, its order, the TopN lane's sequence numbering and the
  read-failure contract (a row whose bytes cannot be read is dropped, never
  counted, never shortening the page) are unchanged, and no state is added,
  so there is nothing to rebuild after a reopen.
- **The query-option contract on the residual path is now pinned by tests**:
  range filters, cursor bounds, multi-field ORDER BY, aggregation, the raw
  egress, a projected page and the all-predicates-must-match rule.
- Evidence: the `full_scan` lane (10k docs, 10 phases, both orders
  interleaved, medians and CV) is **1.45x faster warm** (1.454 -> 1.000 ms)
  and **1.49x faster cold** (1.895 -> 1.268 ms) than v0.25.1; every other
  lane is at parity (0.96x-1.04x). The checksum stays `100:123750`, the
  generated `hakodb.h` is byte-identical, the C++ `hakobench` gate PASS, the
  full test suite green and `cargo clippy --all-targets` clean.

### v0.25.1 - Covering-index read, sidecar correctness fixes (#388, #393)

Two rounds, no public API change, no FFI/ABI change (the generated `hakodb.h`
is byte-identical), no change to the document format (v5 only), no change to
the query results.

- **A projected scan can now be answered from a composite index's bytes.** When
  a composite index covers the fields a query projects, the executor decodes the
  projected values out of the composite key instead of walking a document per
  row: the document is read only for its write timestamp and its liveness. The
  scan choice does not depend on the projection - a projected and a
  non-projected query return the same rows - and anything the index cannot
  answer losslessly (a Map, an Array, a Reference, a BlobLink) falls back to
  the document, row by row. A dotted projection (a nested path) and a
  non-scalar range filter value also keep the document path: the index holds
  the flat nested value, and the two indexes encode those values differently.
  A Null in the key is ambiguous too - the index encodes `ServerTimestamp` as
  Null - so such a row comes from the document. An empty result that could
  hide a cross-type match falls back to the verified sweep the pointer path
  uses, and a plan without a row budget keeps the document path instead of
  decoding a whole range to throw it away.
- **A cursor-shaped query can ride a covering composite.** A range predicate on
  the composite's leading field (`WHERE key > ? ORDER BY key`) now uses the
  composite walk instead of the secondary index, so the projection can be
  answered from the index bytes. A composite holds only the documents that
  carry *every* indexed field, so the planner takes this path only when the
  composite covers the whole collection (one index entry per live document) -
  otherwise the secondary index answers, and no row is lost. The coverage is
  re-checked when a cached plan is reused, so a write that adds a document
  without the indexed field cannot outlive the plan that ignored it. The shape
  needs a single `ORDER BY` field: the composite's byte order is the encoded
  order (a string is length-first), which is not the value order of a
  multi-field sort.
- **The dense columnar sidecar can answer with the wrong rows.** The opt-in
  sidecar (`HakoConfig::columnar_sidecar`, default `false`) kept **one** sidecar
  per write generation, but the dense arrays are in the **scan field's** sort
  order: a sidecar built for `ORDER BY key` was served for `ORDER BY score`, so
  the rows came back in the wrong order and a `LIMIT` returned the wrong rows.
  The sidecar map is now keyed by scan field - a sidecar built for another field
  is never served, the executor falls through to the pointer path.
- **The sidecar is no longer restored from the index snapshot.** It is derived
  from the RAM documents, which in `Manual`/`Interval` durability are *ahead* of
  the durable WAL state, and the snapshot carried no proof that the restored
  sidecar still matched the shard: a durable write that landed after the
  snapshot was missing from it while the restored generation counter made it
  look current. The sidecar is rebuilt from the live shard instead (one scan +
  decode on the first covering query after a reopen).
- Evidence: the `cursor`/`offset` lanes are **0.77x-0.80x** of the previous
  release (10 phases, both orders interleaved, warm and cold); the gap vs
  SQLite with SQLite's own index set is **1.81x** (`cursor`) and **1.63x**
  (`offset`) - all 7 daily query/indexing lanes at or under 2x. Checksum
  parity 17/17, the C++ `hakobench` gate PASS, `cargo clippy --all-targets`
  clean, the full test suite green.

### v0.25.0 - One document format (v5 only): the v6/v7/v8 field-id layouts are removed

**Breaking.** A store written by v0.24.0 - v0.24.3 with `HakoConfig.doc_format_v6
= true` (the only way to produce those bytes) still **opens**, but its legacy
documents are no longer readable: they read as missing (`get` returns `None`,
queries return no rows, the secondary index skips them) and a patch or write
against one fails loudly rather than rewriting it. **Do not write to such a
store** - a compaction now copies the legacy bytes verbatim instead of
rewriting them in v5, so the store stays unreadable.

- **The field-id document layouts (v6/v7/v8) are gone.** v0.24.4 already stopped
  writing them; this release removes the **reader** as well, so there is one
  encoder, one decoder and one header parse. The flag was **opt-in**
  (`default: false`) in every release that had it and no consumer of ours ever
  enabled it, so the affected population is empty - but it is a real break for
  anyone who did, and this release says so.
- **What was deleted** (the machinery, not just the bytes): the v6/v7/v8 header
  parse and the two header layouts, the id->name table (`NameTable`, `LazyNames`,
  `SharedNames`), the id walker (`HakoDocIdIter`, `read_id`, `id_width`), the
  id-based matcher (`projected_by_id`, `IdPath`, `Wanted`, `verify_wanted`,
  `trusted_ids`, `name_for_id`, `id_of`, `has_duplicate_ids`), the v8 encoder
  that existed only to build test fixtures, the `normalize_to_v5` compaction
  rewrite (with one format there is nothing to normalize), and the FNV field-id
  hash itself.
- **The hot path got smaller.** `HakoDocView` no longer carries four fields that
  v5 always left at zero (`field_id`, `name_count`, `name_start`, `trusted`),
  and the per-row `view.is_field_id()` branch is gone from the matcher.
- `HakoConfig.doc_format_v6` **stays a public field** and is documented as
  ignored, so existing callers keep compiling. No FFI/ABI change: the generated
  `hakodb.h` is unchanged (the FFI never exposed a document-format knob).
- **Two Rust public items are gone** (legal in a minor bump, listed for
  completeness): `hakodb::document::hako_doc::HakoDocIdIter` and the public
  `hakodb::query::match_key::MatchKeys::ids` field.
- A patch against a document whose bytes do not decode now returns
  `HakoError::Corrupt` instead of silently treating it as an empty document
  and dropping every unpatched field.
- The legacy parity test (`src/engine/legacy_field_id_parity.rs`) is removed
  with the layouts it covered. `tests/issue386_single_format.rs` now asserts
  the single format directly - every write is v5, and a v6/v7/v8 header byte
  does not decode.

### v0.24.4 - One written document format (v5), decide the row before decoding it

- **One written document format.** New documents are always written in v5. The
  v6/v7/v8 field-id layouts stay **readable** (stores written by v0.24.0 -
  v0.24.3 still open and query), but they are no longer written: v8 stores a
  2-byte field id twice per field (header + body), which makes a document ~58%
  bigger and every lane slower on bytes, not on CPU. A 10-phase interleaved
  A/B (5 each order, 10k docs) measured v8 at **1.10x - 1.22x slower than v5
  in every lane** (1.63x on transactions before the read path was fixed), so v8
  was dropped as a write format and v5 kept. Compaction and `patch_encoded`
  normalize a legacy document to v5 on the way through. `HakoConfig.doc_format_v6`
  stays a public field and is now an ignored no-op.
- **The row is decided before its projection is decoded.** The projected decode
  used to decode the projection for every candidate row and throw it away when
  the residual filter missed. It is now two passes: **PASS 1** decides the
  predicates (an `Eq`-only list over a byte-safe value is decided on the encoded
  bytes - no value is decoded at all; the semantic path decodes only the fields
  a predicate looks at), **PASS 2** decodes the projection for the winner only.
- **A projection pays only for what it asks for.** The field-name walk compares
  bytes, so a field nobody wanted costs no UTF-8 validation; the engine's final
  projection prune drops fields in place instead of rebuilding the vector (one
  allocation + one free per row); the scan results are sized up front; the
  aggregation accumulator borrows its key instead of cloning a `String` for
  every row it folds.
- **Measured** (hako-backend, 10k docs, 10 interleaved phases - 5 each order -
  medians, CV <= 12%): `indexed_query` 0.207 -> 0.161 ms (-22%),
  `composite_query` 0.183 -> 0.140 ms (-23%), `range_query` 0.171 -> 0.124 ms
  (-27%), `cursor` 0.865 -> 0.649 ms (-25%), `offset` 0.882 -> 0.639 ms (-28%),
  `aggregation` 0.192 -> 0.128 ms (-33%), `full_scan` 1.610 -> 1.594 ms (-1%).
  `transaction`, `write`, `batch_write` and `point_read_typed` are at parity
  (write path untouched; the lanes' CVs are 7-15%). Cold (`--cold-start`,
  reopen per measurement): `indexed_query` 0.287 -> 0.246 ms, `cursor` 0.915 ->
  0.710 ms, `offset` 1.146 -> 0.899 ms, `aggregation` 0.458 -> 0.413 ms, the
  rest at parity or within noise. Checksums: **17/17** parity against SQLite
  and against the previous build.
- **C++ hakobench is at parity.** The branch and `main` were built as cdylibs
  and the official C ABI harness was run against each (the generated
  `hakodb.h` is byte-identical - no FFI/ABI change). 12 interleaved phases per
  profile across `Manual`, `Always`, `Enc_Comp` and `Gaming`: every metric
  (writes, batch writes, sequential/parallel reads, indexed/composite queries,
  offset/cursor pages, aggregation, transactions, bulk update/delete) is at
  parity within the box's noise.
- No public API or FFI change. The default writer format is unchanged (v5 was
  already the default), so the default behaviour of a fresh store is the same.
  Full suite + `cargo clippy --all-targets` clean.

### v0.24.3 - Fix read regressions, single v8 field-id layout, snapshot-backed sidecar (#369, #337)

- **v5 read path restored to baseline.** Harness bisect traced the v0.24.0-v0.24.2 read regressions to the field-id view layer, not to #354/#377/#379. `HakoDocView` now keeps the id->name table behind an `Arc` (`None` for v5), v5 uses dedicated framing cursors with no version branch per field, and `DocView::get` is a direct loop again. 10 interleaved runs each direction, 10k docs: `full_scan` 2.05 -> 1.69 ms, `full_scan_order_unsatisfied` 6.8 -> 5.34 ms, `point_read_typed` 0.65 -> 0.48 ms (v0.23.40 baseline 1.75 / 5.35 / 0.47 ms). The reported 1.16x `batch_write` was not reproducible as a systematic difference across 20 interleaved runs.
- **Single written field-id layout v8.** v6/v7 bytes stay readable, but new documents use v8: a `u16` header byte length plus a no-collision flag in the high bit of `name_count`. With the flag set, matching compares body ids to compile-time hashes without parsing the name header; `DocView` stores name spans instead of interning a string per field. A document that cannot be expressed in u16 ids falls back to v5. v7 -> v8: `full_scan` 2.65 -> 2.11 ms, `full_scan_order_unsatisfied` 10.9 -> 7.3 ms, `point_read_typed` 0.85 -> 0.6 ms. v8 remains **opt-in** (`doc_format_v6` default false) and is still ~1.25-1.4x slower than v5 on decode-heavy lanes; it is forward-compatibility, not a performance feature. v8 documents are not readable by v0.24.2 or older.
- **Columnar sidecar in the index snapshot.** The first covering query after reopen no longer pays a full shard scan: the derived sidecar is written as a framed snapshot section and imported during recovery. Cold residual lane 1.7 -> 0.136 ms; warm unchanged at 0.156 ms. `columnar_sidecar` still defaults to false, and a stale/malformed section falls back to the pointer path.
- No change to the default document format, durability, or public API. Warm + cold full suites: 17/17 checksum parity in v5 and v8. Full suite + clippy clean.

### v0.24.2 - Parallel snapshot import, id-based residual matching, opt-in columnar sidecar (#354, #369, #337)

- **Cold start: parallel index snapshot import (#354, PR #376).** Recovery
  STEP A deserialized the whole RAM index on one thread (57-58 ms of the ~60 ms
  quiescence). The snapshot is now written as length-prefixed per-family
  sections (secondary, fts, composite, tails, hnsw) and each section is
  deserialized and merged on its own task in a dedicated lazy rayon pool,
  separate from the query executor's global pool. Backward compatible: import
  tries the framed layout first and falls through to the old single-blob
  branches. Measured on hako-backend: **reopen median 131 ms -> 96 ms**, with
  `indexed_query --cold-start` 0.29 ms vs 0.30 ms baseline (no regression).
- **Residual matching by field id (#369 phase 2, PR #377).** Field-id
  documents (v6/v7) now match `Eq` predicates by the body id instead of
  resolving every field name per candidate. The id comes from the document's
  own header, so a collision probe at encode time can never shift a lookup
  onto the wrong field, and a duplicate-id header falls back to the
  name-based matcher. v5 and OR-group plans keep the old path. Residual
  `name = name-7 ORDER BY key LIMIT 100`: **1.913 ms -> 1.825 ms**, identical
  checksum.
- **Opt-in dense columnar sidecar (#337, PR #379).** With
  `HakoConfig.columnar_sidecar = true`, a projected residual page with one
  `Eq` filter and a satisfied `SecondaryIndexRange` order walks dense
  per-field arrays in scan order instead of pointer -> bytes -> framing per
  candidate. Derived, rebuildable state only: no document format, planner, or
  public API change. When it is off, missing, or stale, the pointer path runs
  unchanged, and a shard write version incremented on every index mutation
  keeps it from ever serving stale rows. Default **false**.
  Measured on hako-backend: **warm median 0.156 ms, cold median 0.184 ms**
  (baseline residual lane ~1.8-2.2 ms), identical checksum `4450`. First
  covering query after open pays one shard scan to build it; snapshot-backed
  cold start is the follow-up.
- No wire-format, durability, or public API change. Full suite + clippy clean.

### v0.24.1 - Plan-cache offset regression fix + narrower field ids (#341, #369)

- **P0 regression fix: `offset` is back in the plan-cache key (#341, PR #371).**
  PR #344 removed it and had `rebind_cached_plan()` rewrite `scan_limit`
  afterwards without rebuilding `ScanType`, so a plan compiled for offset 0
  was reused for a deep page and the executor materialised the whole prefix.
  hakobench Off QPS 112k -> 102 (~1100x) and `--gate` FAILed; both are restored
  by keying offset again and letting the planner's `scan_limit` stand.
  Local probe (10k docs, `ORDER BY id LIMIT 20 OFFSET 5000`, warm cache):
  **6.514 / 5.379 / 6.868 ms -> 0.015 / 0.015 / 0.016 ms** with identical
  checksum `20:b_05000`.
- **Plan-cache hot path** (#341 P0 #2): the secondary-only field set is now
  memoised per collection instead of re-walking `indexes_for_collection()` on
  every `hash_query()` call; invalidated together with the rest of the cache.
- **v7 document layout for the opt-in field-id format (#369 phase 2, step 1).**
  With `HakoConfig.doc_format_v6 = true` the writer now emits `VERSION 7`
  (u16 ids) instead of v6 (u64 ids). Same framing, no collection context at
  decode, no signature change. `VERSION 6` bytes from v0.24.0 still decode and
  migrate to v7 on patch/compact, so upgrading an opted-in store is safe.
  **Downgrade is not supported**: v0.24.0 cannot read v7 documents, so do not
  enable the flag if you may need to roll back.
- **Collision-safe field ids (#373).** `field_id()` folds FNV-1a to 16 bits and
  the encoder probes collisions against the previous *raw* id with a monotonic
  high-water mark; a collision run that exhausts the u16 space falls back to the
  u64 v6 layout (`encode_v6_wide`) instead of emitting a duplicate id that
  decode would reject. The header parser requires strictly ascending ids and
  fails closed on corrupt bytes.
- **Decode allocation trim:** the per-document id->name table is now
  `SmallVec<...; 8>` instead of `Arc<Vec<...>>`, so an ordinary decode no longer
  allocates an `Arc` + `Vec` for the header.

  Measured, 5-field documents on the hako-backend box:
  **158.4 B/doc (v6) -> 98.4 B/doc (v7, -38%)**, `get` latency flat
  (2.24 us), point-read upgrade path 5000/5000 docs decoded.

- **A/B against v0.24.0 (rust-harness, 10k docs, `--profile optimal`,
  5 runs per side per direction, warm and `--cold-start`, 40 logs total):
  17/17 checksum MATCH in every run; no lane regresses >15% once run order
  is accounted for.** Reopen median 125.8 ms (base) vs 130.2 ms (candidate)
  in the forward series and the reverse in the reversed series, i.e. noise.
  The early `write`/`seed` slowdown was an artifact of always running the
  candidate second; it flips when the order is reversed.
- No change to the default format (`doc_format_v6` stays false), no public API
  change, no wire-format change (sync wire stays v5), no durability change.

### v0.19.6 — SIMD distance kernels + whole-graph adjacency memo (#172/#173)
- **Whole-graph adjacency memo (G2 re-scope, #173).** `graph_components`,
  `find_cycle`, `topo_sort` and `degree_centrality` today decode the full
  node set per call; the engine now keeps one adjacency slot per collection
  stamped with the global write version (every doc write advances it, so an
  exact stamp + matching spec proves currency — no invalidation path to
  miss). Scaled ring 10 000/10 000: components **~4.8× on repeat calls**
  (151 ms → 31 ms); first call after a mutation still pays the decode.
  Walk lanes (BFS/Dijkstra/paths) deliberately unchanged (kajian negative
  result).

- **SIMD int8/f64 distance kernels (AVX2, runtime-detected) (#172).** Hot-path
  dots in `index::vector` — rescore (f32·f32 in f64), HNSW walk (f32·i8) and
  construction (i8·i8, bit-exact integer) — vectorize on AVX2 machines with
  the original sequential loops kept as fallback and test oracle. Vector lane
  at dim 768: pointer p50 **6.1 ms → 2.5 ms (~2.5×)**, HNSW build **3.6×**;
  flat at dim ≤ 32 (math is a small fraction of per-op cost). The f64 kernels
  fold 4 lanes horizontally, so last-bit fp scores may differ from the scalar
  path (walk recall variance ≤ 0.5pt at k=10, measured); per-build
  determinism intact.

### v0.19.5 — Perf restore for the v0.19.4 graph/vector lanes (#168)
- **BFS route projections are opt-in (G1).** v0.19.4 always computed the
  `path` array and the `via` chain for every hit — measured **−27.1% BFS_qps
  on the bench lane** (find_paths 13.4→20.1 µs/op, rows 305→399 B). Both
  projections now default **off**: the walk builds no parent map, no per-hop
  edge-ref Strings and no backtracks (engine cost matches pre-v0.19.4 BFS;
  probe on the bench fixtures: **11.5 µs/op, 305 B rows** — byte-identical to
  the v0.19.3 shape), and FFI rows of the pre-existing fns return to the
  frozen v0.19.3 shape byte-for-byte (no `path`/`via` keys). **Rust API:**
  `TraverseSpec.include_path` / `include_via` (both false) restore the arrays;
  `TraverseHit.path`/`via` are empty by default. The simple-path enumeration
  keeps its route tracking internally (cycle detection) and gates only the row
  projection.
- **ANN reject-path dedup removed (G3).** `score_vector_batch` cloned+hashed
  every candidate key into `seen` *before* decode/filter, but cross-stage dedup
  is read only on the hybrid path — the degenerate Vec lane (docs without the
  embedding field) recovers **+9.7% Vec_qps (11/11 wins)** toward the
  regression (was −12.2%); the small residual rides the new ANN engine's
  over-fetch+decode structure — next levers are the deferred SIMD-int8
  distance (V1) and adaptive ef (V2).
- **Additive C ABI:** new `hk_engine_find_paths_v4` and
  `hk_engine_find_simple_paths_v3` (the v3/simple_v2 generation plus opt-in
  `include_path`/`include_via` flags). The signatures shipped in v0.19.4
  (`hk_engine_find_paths_v3`, `hk_engine_find_simple_paths_v2`) stay frozen;
  their rows now serve the route-free v0.19.3 shape (behavior change vs
  v0.19.4's always-on route keys — route consumers move to the v4 generation).
- **No C ABI breaks, no on-disk format change.** Full 11-rep ABBA A/B vs the
  v0.19.4 lane libs on the bench box: **BFS_qps +51.8%** (0/11 CI at the
  regression's −27.1% fully reversed), Vec_qps +9.7% 11/11 wins, other lanes
  noise-neutral (run path + pair stats in #168).

### v0.19.4 — Ergonomics batch: vector + graph (#156 phases A–F)
- **Vector search control (`#141`):** scores returned by default (`find_near` rides `(score, doc)`, the FFI distance recompute is deleted) with an optional distance threshold; configurable `M` / `ef_construction` / `ef_search` persisted in the index definition; Inner Product metric (ordering-aware comparator + rescore); batch `find_near`; verified multi-vector-fields per collection; hybrid search — filtered + vector in one query via index-satisfied pre-filter or over-fetch + post-filter (planner ANN decision A/B-gated, Qry-lane neutral, exact recall by construction); index statistics (count/keys/memory aesthetic).
- **Graph traversal (`#140`):** full path reconstruction on every hit (BFS + weighted, start-inclusive); filtered traversal via node predicate + edge-field whitelist (prune-at-expansion semantics); depth cap raised to a configurable 256 (default 32 preserved, O(visited) memory documented); bounded simple-path enumeration (`find_simple_paths`, k-ordered, cycle-safe).
- **Graph breadth (`#140`):** whole-graph algorithms — connected components, cycle detection, topological sort, degree centrality — plus `export_graph_json` for viz consumers; undirected traversal verified working.
- **Edge-model ergonomics (`#140-7`, #166):** `edge_type` routing + `edge_match` property filters on edge-collection hops (AND when both set, inline refs exempt); additive `via` array per hit mapping every hop to its connecting edge doc (`edge_col/id`, null for inline hops); new FFI `hk_engine_find_paths_v3` and `hk_engine_find_simple_paths_v2`.
- **No C ABI breaks, no on-disk format change.** All new FFI is additive; existing signatures untouched.

### v0.19.3 — Batched sorted-keys maintenance: bulk-load O(n²) removed
- **Bulk loads no longer pay O(n²) on the sorted key index.** The storage
  engine's sorted-keys view was maintained with one binary-search + `Vec`
  insert per written key — an O(n) tail memmove whenever a new id doesn't
  sort after the current tail (unpadded counters, UUIDs, mixed prefixes).
  Commits now resolve the view once per commit (#151): tail-ascending keys
  append with zero memmove, large mid-inserting batches merge in one pass
  through a reused scratch buffer (allocation-free in steady state), and
  small batches keep the direct path byte-identical to the old behavior.
  Measured on the bench box: a 2000-doc commit with chaotic ids went from
  4.4→17.5 µs/op (growing with store size) to a flat 4.2→6.3 µs/op across
  30k docs (~2.7× at 30k, growth eliminated); single-write cost unchanged
  (the one-write mid-insert bound is documented in #151). The read contract
  is untouched — the planner and executor still slice the same sorted Vec
  under the read lock.
- **No C ABI breaks, no on-disk format change.**

### v0.19.2 — Query egress, write-path wins, and single-call JSON insert FFI
- **Query egress is 4–6× faster.** Query JSON serializes straight into one
  output buffer instead of building a string tree first (#144); index-satisfied
  query pages serve rows from a version-stamped row cache (#145); and query
  row handles are zero-copy views over the cached `Arc` — the first mutation
  clones, so handles stay snapshots (#146). Paired A/B vs v0.19.1 (11 reps,
  ABBA, std+all): Qry +408…+444%, QPS +463…+537%, Json +71…+110%, all
  significant with 11/11 wins; point reads, scans and single writes neutral.
- **Write-path invalidation without `format!`.** The batch-commit cache
  invalidation builds its keys in a thread-local scratch buffer instead of a
  `format!` allocation per written id (#147). Lane-level: `std Bulk_upd` +3.0%
  and `std Bulk_del` +47.5% (the bulk-delete lane anomaly is documented, not
  attributed); write lanes neutral-or-better.
- **Deletes resolve the old document from the hot cache.** When a still-current
  decoded copy of the pre-delete document is resident, the delete-resolution
  scan clones it instead of a storage read + decode (#148). Engine `apply*` on
  warm deletes −2.2…−2.4 µs/mut; cold deletes pay a ~0.3–0.6 µs cache probe
  first (documented trade-off).
- **`hk_engine_insert_json` / `hk_batch_set_json`.** One C-ABI call builds a
  document from a JSON object string and inserts it (owned put, no inbound
  deep clone); the batch twin queues it on an `HK_Batch` (#149, #150). The
  header regenerates via cbindgen. Construction-neutral versus the 9-call
  doc-construction chain (+0.6…+0.7 µs) — the value is the single-call surface
  for language bindings, measured honestly rather than by the study's estimate.
- **No C ABI breaks, no on-disk format change.** Existing binaries, headers
  and databases are unaffected; the two new symbols are additive.

### v0.19.1 — Get fast path and zero-copy FFI point reads
- **`get` probes the hot cache directly.** The point read clones straight out
  of the resident `Arc` again instead of routing through `get_arc`, which has
  cost an `Arc` clone/drop pair and an extra frame per hit since v0.17.0. The
  cache key is built in a thread-local scratch buffer, so an owned key is only
  allocated on a miss. Restores v0.16.5 latency and improves on it.
- **`hk_engine_get` is zero-copy.** The returned `HK_Doc` holds the cached
  `Arc` instead of a deep copy; the first mutation clones it (copy-on-write),
  so a handle is still a snapshot and the engine's document is never touched.
  Every other handle source (query rows, versioned reads, raw/view
  conversion, transactions, pipeline output) still owns its document, so the
  non-Get paths pay nothing.
- **Measured (11-rep paired A/B, `--docs=1000 --profile=Manual`).** `get`
  +15.0% `std` / +12.0% `all`; `hk_engine_get` +120.3% / +179.3% versus
  v0.19.0. Rust `Hako::get` still returns an owned `Option<HakoDoc>`;
  `get_arc` remains the zero-copy Rust API.
- **No API or C ABI change.** Same signatures, same ownership rules,
  byte-identical results.

### v0.19.0 — P4 minimum and maximum aggregation
- **`AggregateOp::Min` / `AggregateOp::Max`.** Simple aggregation now covers
  numeric min/max, matching the pipeline's `Accum::Min/Max`. New variants make
  this a minor release.
- **Index fast path and scan slow path.** Single-op min/max fold the decoded
  secondary-index values; multi-op and unindexed queries fold per document.
  Non-numeric and missing fields are skipped.
- **Absent key on an empty set.** No document with a numeric value means no
  `min_<field>` / `max_<field>` key at all (not `0.0`), so an empty result is
  unambiguous.
- **Surfaces.** `QueryBuilder::min` / `max` return `Result<Option<f64>>`;
  `hk_query_aggregate_min` / `hk_query_aggregate_max` join the C ABI.

### v0.18.1 — P3 ergonomics: serializable reports, exists, per-collection compact
- **Serializable reports.** `CollectionStats`, `DropReport`, and `RelocateReport`
  derive `Serialize`; consumers no longer hand-build their JSON.
- **`Hako::exists`.** Pins the row and validates framing without an owned
  decode or hot-cache touch. Missing collections are not materialized.
- **Per-collection compaction.** `Hako::compact_collection` (and
  `compact_collection_with_cancel`) compacts one resident shard; absent or
  unloaded collections are a no-op.

### v0.18.0 — FFI JSON read paths (P2)
- **New FFI JSON surface.** `hk_engine_get_json`, `hk_view_to_json`,
  `hk_query_execute_json`, and `hk_cursor_walk_json` emit JSON straight from
  pinned bytes; caller frees with `hk_string_free`. `hk_query_execute_json`
  matches `hk_query_execute` byte-for-byte (projection queries reuse the
  projected executor).
- **Dotted-path view getters.** `hk_view_get_path_{int,float,bool,str,bytes}`
  expose `DocView::get_path` without allocating an owned document.
- **Borrowed getters fixed.** `hk_view_get_str` / `hk_view_get_bytes` now
  return spans borrowed from the pinned view bytes instead of pointers into a
  temporary decoded `Value` (dangling/UB).

### v0.17.1 — tombstone version fix
- **Delete-then-recreate no longer false-conflicts.** A delete now drops the
  bare-key version entry instead of leaving a historical version behind, so a
  serializable transaction that read the doc as absent (`None`) can commit its
  re-create. This broke unique shadow registries (delete a user, re-create the
  same email → permanent `transaction conflict`). Keys that stay live in
  another collection in the same batch (relocate) keep their version, and
  `relocate_docs` re-bumps the moved identity after the source tombstone.

### v0.17.0 — index drops and cooperative cancellation
- **Point-read JSON fast path (#123 P0).** `DocView::write_json` /
  `to_json_bytes` emit the same bytes as `HakoDoc::write_json` straight from
  the pinned document bytes (no owned decode, no per-field `String`/map
  allocs). `Hako::get_json` returns `(logical_time, json)` and falls back to
  the existing decode + blob-resolve path only for blob-backed docs.
  `HakoDoc::write_json` now sorts maps in a stack buffer instead of allocating
  a `Vec` per nested map.
- **Query JSON and shared-cache reads (#123 P1).** `Hako::query_json` returns
  `(id, json)` rows from the raw scan when the query allows it, falling back
  to the decoded query for projections/aggregations and non-index-satisfied
  filters. Blob-backed rows are resolved per row, so bytes match
  `query` + `to_json_bytes`. `Hako::walk_json` exposes the same rows through
  a callback. `Hako::get_arc` returns the resident `Arc<HakoDoc>` on a hot
  cache hit instead of deep-cloning; `get` keeps its owned-doc signature.
- **Cloud catch-up blob/segment fix.** `CloudSync::collect_catchup_ops` now inflates
  `BlobLink` values before they reach the wire. Pending and landed blob
  skeletons previously shipped sender-local offsets, which the receiver
  could not resolve. Segment/blob pointers are also included (their
  timestamp is read from the framed doc) instead of being silently skipped.
- **Index drop APIs (#115 P0).** `drop_index`, `drop_fts_index`,
  `drop_vector_index`, `drop_composite_index`, `drop_traverse_index`, and
  `drop_edge_index` remove an index from RAM and disk. The matching C ABI
  functions ship in the same release. A drop of an absent index is a no-op;
  a composite id that belongs to another collection is rejected.
- **Cooperative cancellation (#115 P1).** New `CancelToken` (cheap clone,
  thread-safe) plus `HakoError::Cancelled` / `ErrorKind::Cancelled = 5`.
  `delete_where_with_cancel`, `patch_where_with_cancel`,
  `compact_with_cancel`, and `vacuum_with_cancel` stop at safe checkpoints.
  Bulk ops check before their single atomic batch, so cancelling leaves zero
  partial writes. Compaction removes a cancelled target segment and keeps the
  originals; vacuum removes `blobs.tmp` and keeps `blobs.dat` intact. Existing
  non-cancellable methods are unchanged wrappers. Rust API only for now.
- **Vacuum correctness.** Vacuum no longer re-acquires its own shard lock
  (self-deadlock) and now persists rewritten blob offsets to the document
  skeletons instead of leaving stale pointers.
- **Cloud status redaction (breaking for JSON consumers).**
  `hk_cloud_sync_status` no longer exposes `room_key`; use
  `CloudSync::status_redacted` / `CloudStatusRedacted` for the safe shape. The
  full `CloudStatus` Rust struct still carries the key for server-side callers.
- **Warning-free build.** Removed 77 redundant `unsafe` blocks from FFI tests
  and cleared compiler/clippy warnings across the workspace.

### v0.16.0 — cloud single-room (breaking)
- **Room as channel (net_sync parity).** `CloudSync::server` takes
  `room_name` + `room_key` and serves exactly that room; wrong-room
  handshakes are rejected before any data moves. `RoomRegistry`,
  `__hako_rooms`, storage prefixes, and all strip/remap machinery are
  gone (−449 net lines). Collections store under plain names.
- **FFI break:** `hk_cloud_sync_server_new` gains `room_name` +
  `room_key`. Old 3-arg callers against the new DLL read garbage —
  bump Go/Pascal/JS/Tauri/CLI in lockstep (done same week).
- Wire protocol unchanged (plain names were already on the wire).
  Storage break: legacy prefixed collections are ignored, not
  deleted — fresh rooms only, no migrator.
- `hakocloudserver` stays pinned to 0.8.x; its multidb migration is
  tracked separately.

### v0.15.3 — ring-only TLS + shared sync framing (patch)
- **tungstenite 0.26 → 0.30**: the new major selects no TLS provider
  itself, so rustls ships **ring-only** — `aws-lc-sys` C++ is gone from
  the tree and the DLL (zero `aws_lc` refs). Full DLL 7.37 → 6.49MB.
  Zero compile errors on the jump (Message/accept/connect surface
  source-compatible); cloud rooms 4/4 green.
- **Shared length-prefix framing** (`sync_core::frame_bytes`,
  `sync_frame::send/recv_frame`): mesh `send_raw`/`recv_raw` and socket
  `frame_packet`/`ReadHalf` unified. Side fix: mesh receive was uncapped
  (corrupt prefix could allocate gigabytes) — now fail-closed at 256MB
  like the socket plane. New `frame_bytes_roundtrip_and_caps` unit test.

### v0.15.2 — revert native-tls (release-red fix)
- **Back to vendored rustls, single aws-lc provider**: the `native-tls`
  switch in 0.15.1 broke stock Linux containers + Android NDK (`openssl-sys`
  needs system OpenSSL dev libs). Hermetic builds beat 0.5MB. The old extra
  `ring` feature is dropped too (tungstenite 0.26 forces `aws_lc_rs`, so
  ring was dead weight). 0.15.1 yanked from crates.io. Full DLL 8.66 →
  ~7.4MB, core 2.21MB unchanged. Kept: optional `compression`, thin-LTO +
  cgu1, opt-3.

### v0.15.1 — binary size (patch, behavior-neutral)
- **TLS via OS store**: `tokio-tungstenite` backend switched from
  `rustls-tls-native-roots` to `native-tls` (SChannel/OpenSSL). The old stack
  linked two crypto providers (tungstenite 0.26 forces `rustls/aws_lc_rs`;
  our `ring` feature added a second) — both are gone from the binary.
  Full DLL measured 8.66 → 5.22 MB. Linux builds now link system OpenSSL.
- **Optional compression**: new `compression` feature (default-on) gates
  zstd (2 call-sites). Builds without it store raw and fail closed on
  zstd payloads. Minimal DLL (`--no-default-features`) measured 2.21 MB.
- **Release profile**: `lto = "thin"` + `codegen-units = 1` (kept `opt-level = 3`).
- **Rejected by duel**: `opt-level = "z"` (+20–50% on hot reads) and
  `panic = "abort"` (FFI relies on `catch_unwind`).

### v0.15.0 — graph Phase B: edge collections + Dijkstra
- **`create_edge_index(col)`**: tracks the collection + secondary `_from`
  / `_to` — all existing machinery, so sync + persistence need no new
  shapes. Edge docs are plain docs with `_from`/`_to` references (+ any
  props, incl. numeric weights).
- **Weighted walks**: `TraverseSpec.via_edge/weight_field`; Dijkstra
  (cost-ordered, binary heap, deterministic ties) when set, BFS
  otherwise. Missing/non-numeric weights count 1.0, negatives clamp 0
  (documented, never silent-skip). BFS loop refactored onto the shared
  expander (behavior pinned by existing tests).
- **New API, additive only**: `hk_engine_create_edge_index`,
  `hk_engine_shortest_paths` (`find_paths` frozen); `where_traverse_weighted`
  + marker `via`/`weight` keys (old payloads parse unchanged);
  `TraverseHit.cost` (BFS = hops).
- **Incoming gate refined**: untracked anchor + incoming is loud ONLY
  when no registered edge collection can serve it (via_edge reverse
  hops need no backlinks).
- **Duel**: Dijkstra 816us p50 on 4k edges; hook ~11us/edge dev-profile
  (~3us release est., owned-state floor — profiled, not guessed);
  end-to-end write delta dominated by generic B-tree growth, hook delta
  isolated in-suite.
- Tests: traverse 9, traverse_query 5, ffi_traverse 4 (all green).

### v0.14.0 — graph traversal Phase A (issue #53)
- **Backlink index**: opt-in per target collection
  (`create_traverse_index`); outbound refs indexed from live writes,
  backfills, and recovery rescans; deletes clean both directions;
  overwrites dedupe + verify-at-query (secondary tolerance rule).
- **`find_paths`**: BFS out/in/both with edge-field filter, depth cap
  (max 32, hard errors never clamps), visited-set cycle guard,
  stale-edge re-verification, deterministic level order, limit prefix.
  Missing anchor = empty; incoming into untracked = loud error.
- **Query path**: `Operator::Traverse` + `ScanType::Traverse` + planner
  arm (shape-gated, fail-closed) executed at engine level (cross-shard
  BFS can't ride the single-shard executor — hot path untouched);
  hybrid extra filters, order/offset/limit; projected/raw/walk paths
  fail loud, never silent-empty.
- **FFI**: `hk_engine_create_traverse_index`,
  `hk_query_where_traverse`, `hk_engine_find_paths`
  (`[{"collection","id","depth","doc"}]`).
- **Sync**: traverse defs travel over mesh/cloud/socket (room-prefix
  translated); edges rebuild locally. `IndexList.traverse` is additive
  (serde default; bincode planes = same-minor lockstep per #51 rule).
- **Duel (acceptance)**: outgoing parity 0.8x vs N+1 point-gets (index
  can't beat optimal gets — documented); both-direction 335x vs
  scan-reverse (235ms -> 0.7ms); write +14% debug (~5% release est.),
  ref-bearing docs only.
- **Fix on the way**: build.rs link-search derives from OUT_DIR (shared
  CARGO_TARGET_DIR broke the FFI test link with LNK1181).
- Tests: `traverse.rs` (6), `traverse_query.rs` (4), `ffi_traverse.rs`
  (3), sync def extensions (mesh/cloud/socket).

### v0.13.3 — FFI one-shot KNN (satellite wiring enabler)
- **`hk_engine_find_near`**: nearest-first `[{"id","score","doc"}]`
  over the C ABI (owned string, `hk_string_free`); scores are the
  exact metric distance recomputed per hit (same `distance()` as the
  executor rescore, O(k·D)). Dim mismatch = hard error via
  `hk_last_error`; unindexed field = `"[]"` (fail-closed).
- **`Hako::vector_metric`** accessor behind it (index def metric for
  the recompute; no pipeline change, scores were already dropped).
- Tests: `tests/ffi_vector.rs` (order + exact scores, mismatch,
  unindexed). Unblocks hakojs/hakogo/hakopascal (#47).

### v0.13.2 — query-tail + compaction + alloc hygiene (all box-verified)
- **Query-aware maintenance shedding** (#43): the 5s tick sheds
  non-durability heavy work (compaction, spill, purge, snapshots)
  while queries fly; WAL flush stays, max 3 consecutive sheds.
  Vector p99 13.89→~10.5 median-of-3; 90s soak shows no sustained
  tail (p99 8.76).
- **Two-stage KNN rescore** (#44): approx cut to rescore_n, exact
  top-M; p50 ~8% better, recall 0.9950 unchanged on both reps.
- **Narrow-lock tier compaction** (#44): prepare/commit only under
  lock, verify-then-swap, orphan cleanup; 20s race test proves no
  lost updates.
- **Shared-bytes reads everywhere** (#45): decode borrows, zero
  behavior change (measured ~0% on inlined workloads — the
  remaining cost is owned decode output, by design).
- No API break; two additive visibility fns (`queries_inflight`,
  `tier_compactions`).

### v0.13.1 — P3 dim-scaled HNSW (duel-driven recall fix)
- Duel verdict (bench-lab, hakodb 0.13.0 vs Turso 0.9.30 @10k×384):
  recall 0.62 vs 0.92 — fixed M=16 starved high-dim graphs.
- M=`clamp(3√D,16,64)` (D=384→59, mirrors Turso `max_neighbors`),
  ef_construction 200→300 and executor ef floor 128→256 for D≥128.
  D≤16 behavior bit-identical. Result: recall 0.995 (beats Turso
  0.925) at p50 7.95ms (still 2.6× faster), build 49s (4× faster),
  size unchanged 15 MB (53× smaller). No API/contract change.

### v0.13.0 — NoSQL-native vector search (P0 exact, P1 HNSW, P2 polish)
- **API**: `create_vector_index(col, field, dim, metric)` (cosine+L2),
  `find_near(col, field, vec, k)` with hybrid Eq pre-filter, `where_near`
  builder + FFI `hk_engine_create_vector_index` / `hk_query_where_near`.
  Embeddings ride `Value::Binary` (LE f32); no new Value variant.
- **P0 exact**: `Operator::Near` + `ScanType::VectorKnn` at planner P1
  priority, fail-closed gate (unsupported shapes return empty, never
  unranked rows), brute-force top-K with deterministic id tiebreak.
- **P1 HNSW**: from-scratch in-RAM ANN (M16/ef200, heuristic selection,
  fixed-seed deterministic); ANN prunes + exact rescores; `complete` flag
  fail-closed with exact fallback; hybrid queries brute-force by design;
  recovery STEP C completes + STEP C2 rebuilds (snapshots carry no HNSW
  bytes); peers rebuild from replicated docs (no wire change).
- **P2**: asymmetric int8 graph (1 byte/dim, cosine scale-free; measured
  recall 1.000 dim32 / 0.94 dim128); inflate-on-index makes live writes
  agree with backfill on blob-resident vectors. Drive-by root fix:
  async recovery STEP C no longer wipes live RAM entries built from
  RAM-buffered Manual writes (`index_touched` gate, additive refill).
  Graph persistence skipped by measurement (rebuilds in seconds at
  embedded scale).
- Full suite green; no contract change outside the new vector surface.

### v0.12.4 — WAL reserve ratchet fix (insiden-hako-wal-20261009)
- **Root cause**: `Wal::open` grew every `wal.log` by `wal_reserve_bytes`
  on EVERY open (vacuous `len < end + reserve` guard) — consumer DB hit
  ~1GB of zero padding (exact 4MB multiples per collection) with near-zero
  real data. Reservation now tops up once for fresh/tiny files only.
- **Interval follows data**: headroom is honored by Always/OnCommit only
  (per-commit fsync is where it pays); Interval/Manual files grow exactly
  with real bytes, and compact/rewrite leaves them data-sized. No measured
  Interval benefit to lose (local A/B: no delta).
- NTFS note: `set_len` extensions allocate real clusters there (sparse
  claim in docs corrected). No contract change; full suite green.

### v0.12.3 — archive C ABI
- `hk_engine_relocate_docs(src, dst, ids_json)` → JSON
  `{moved:[...],missing:[...]}`; `hk_engine_load/unload_collection`
  (0/-1); `hk_engine_unloaded_collections` (JSON array). Wired the same
  week into Go, JS, Pascal and the CLI.
- cdylib round-trip test `archive_relocate_load_unload_round_trip`
  (11/11 FFI target green). No behavior change.

### v0.12.2 — racefix + early sweep termination + selectivity probe
- **Correctness fix (recovery)**: a late recovery import clobbered fresh
  lazy fills with stale snapshot state (deterministic fast-fail, not a
  flake). `index_touched` set: import skips touched collections, both
  orders converge; `clear_collection` keeps registrations.
- **Early termination** for unordered bounded sweeps (sequential break,
  parallel probe window): −70% measured on all-match sweep-limit20.
- **Selectivity probe**: P6 rides the smallest Eq posting instead of the
  first filter — 30× filter-order lottery fixed (634 ms → 45 ms, 20k
  rows). Deliberately no sweep fallback: index beats sweep even at 90%
  selectivity unbounded (454 ms vs 802 ms).
- Box A/B (hako-backend, FFI, steady-state): multi-Eq hot-first 142 →
  2400 qps (~17×); standard gate PASS 14/14, no regression.

### v0.12.1 — borrowed secondary inserts
- `insert_borrowed`: hot values hit the existing BTree entry (no key
  Vec alloc); doc ids ride an `Arc<str>` shared across every secondary
  field of the doc. Fuzz-locked (`borrowed_backfill` unit).

### v0.12.0 — recovery/query perf series + snapshot freshness
- **Replay bulk path** (`update_index_entry_nosort`): −22% touch time.
- **Background load** (`start_collection_load` + progress) for lazy
  collections; **selective decode** (indexed fields only): −42% wide-doc
  backfill.
- **Hang hardening**: non-blocking blob worker, single-guard resolve,
  Tx FFI shields; 10/10 gaming loops clean, full matrix no regression.
- **Snapshot freshness**: v4 WAL tails (data/file len), stale-only
  rescan, atomic tmp/rename/fsync, crash-sim test.
- **Gate test**: relocate refuses every sync-excluded side (no laundering).

### v0.11.0 — relocate_docs + lazy_collections
- `relocate_docs(src, dst, ids)` with moved/missing report; refuses
  excluded (sync-withheld/local-only) sides.
- `lazy_collections`: archived groups skipped at recovery until touched
  (touch-backfill, `load`/`unload_collection`), FS-aware backup, sync
  gate unified as `is_sync_withheld`.
- Blob-worker stop latch (hang fix).

### v0.10.1 — build trim
- Lockfile sync; box `--locked` build verifies.

### v0.10.0 — runtime group-commit setter + CI quick gate
- Admin-plane setter for gateways; `cargo check` locked all-targets gate.

### v0.9.6 — composite indexes survive restarts
- `export_state`/`import_state` carry composite trees (merge-by-id);
  legacy files trigger one-time backfill. `tests/composite_persist_restart.rs`.

### v0.9.5 — cross-type `==` correctness
- Byte/index fast paths fall back to semantic compare on undecided;
  ambiguous-class Eq routes to the alternatives union.
  `tests/eq_crosstype.rs`.

### v0.9.4 — adaptive JSON emit + restart-safe versions
- `to_json_bytes_auto` (write_json vs serde by size); `global_version`
  seeded from wall-clock (no ETag collisions across reboots).

### v0.9.3 — read-only enforcement + interval observability
- `set_read_only` gate at `write_batch` admission (replicas still
  converge); lock-wait instrumentation.

### v0.9.2 — single-pass JSON + strict-time intervals
- `write_json` (1.89×) with byte-parity tests; count/size triggers off,
  tick interval-aware; `explain()` API + index_routing probe.

### v0.9.1 — per-target headers, portable FFI test
- No checked-in header (per-target `target/<...>/hakodb.h`); MSVC
  import-lib naming; MinGW stale-shadow delete.

### v0.9.0 — sync becomes a core (`sync_core` + `socket_sync`)
- Fase A+B: WAL-tail replication core + co-located socket sync lane.

### v0.8.22 – v0.8.29 — query/decode micro-opts + hardening
- v0.8.29 cheaper batch path (apply −23%, seed −10%); v0.8.28 zero-clone
  query fan-out (−20% unindexed scans); v0.8.27 FxHash interning (+7–14%
  decode-heavy); v0.8.26 get fast path (lock-free gates); v0.8.25 TopN
  heap for unindexed order+limit; v0.8.24 ordered limit-pushdown
  correctness + public Linux matrix; v0.8.23 header rename +
  query-decode micro-opts; v0.8.22 pre-rebrand alias removal.

### v0.8.21 — rebrand to HakoDB
- Crate `hakodb`, main type `Hako` (`HakoConfig`, `HakoDoc`,
  `HakoError`), FFI prefix `HK_*`/`hk_*`, header `include/hako.h`,
  binaries `hakodb.dll` / `libhakodb.so`.
- Data plane migrates on open: `__firelite_*` directories become their
  `__hako_*` canonical names with data intact (both-present keeps
  canonical; old spellings stay sync-excluded as aliases).
- Fixed along the way: `cbindgen.toml` never loaded (relative path +
  unknown fields → silent C++ defaults for years); the header is real
  C now, with `extern "C"` guards for C++ consumers.

### v0.8.20 — repo split phase 1: core ships alone
- **Removed `fsync/`** (5-line re-export wrapper, zero references —
  redundant since FFI + sync live in one crate) and narrowed the
  workspace to the library crate alone.
- **Watch API for out-of-tree gateways**: new narrow public methods
  (`plan_for_watch`, `matches_watch`, `get_raw_bytes`) carrying the
  exact zero-decode cost of the former in-tree path; the Tauri gateway
  module + `tauri`/`rmpv` deps leave the core.
- **MSVC-ready build**: `build.rs` keeps `hakodb.lib` on MSVC targets
  (GNU/MinGW keeps the stale-shadow delete); the tag-triggered release
  workflow ships `.dll`+`.lib` (Windows), `.so`+`.rlib` (Linux),
  Android `aarch64` `.so`, all with headers + checksums.

### v0.8.19 — excluded-plane enforcement on all cloud paths
- **Correctness fix (sync)**: a hostile `Replication{collection:"__groups"}`
  was applied — server planted an `alpha___groups` shard and the relay
  rebuilt the packet under the plain name, poisoning every room member's
  real credential store. `flush_ingest_buffer` now drops excluded batches
  in either namespace (single choke point for client+server ingest, also
  suppresses relay); server tailer, client catch-up push, and catch-up
  serve skip excluded names (source-side, protects unpatched peers).
  Regression test `ingest_drops_sync_excluded_plane` fails without the
  fix, passes with it.

### v0.8.18 — sync-saving WAL fixes, 4MB reserve default, maintenance hold
- **Correctness fix (sync)**: `Wal::tail` opened a fresh read handle per
  call. The old `try_clone` + seek + buffered read shared the file
  position and dragged the writer cursor, stranding appends inside
  preallocation padding where readers stop at the first zero header —
  cloud sync broke deterministically with reserve on (rooms test failed
  at 4MB, passed at 0MB). Positional `pread` was tried first and also
  moves the cursor on some platforms; the separate handle is immune
  everywhere.
- **Correctness fix (double write)**: `flush()` wrote the buffer twice;
  every WAL record persisted 2×. Now single-write (3 committed replay
  tests green again).
- **Default `wal_reserve_bytes` to 4MB** (was 0): presence-not-size —
  steady-state appends never extend the file. No delta on fast local
  disks; decisive on cloud disks with slow file-growth metadata.
  Internal (`__`) collections still skip it.
- **Maintenance hold**: `background_maintenance=false` (config +
  `hk_config_set_background_maintenance` + bench `--no-maintenance`,
  wired in Go/Pascal/JS) pauses the 5s checkpoint/compaction tick for
  flat bench rounds; engine stays correct.
- Re-measured Always singles post-fix (local, `--no-maintenance`):
  no reserve delta on fast disks; prior cloud figures predate the
  flush fix (2× WAL bytes).

### v0.8.17 — allocation census: allocator exonerated, one copy killed
- Temporary counting allocator over every read path (deleted after —
  numbers below). Per-op allocs: walk **0.0** (zero-alloc design
  verified empirically), raw 1.0 (id String), decoded 3.0 (id + fields
  + values — optimal for owned output), point-get ~9, isolated decode
  2.0, views ~0.
- Verdict: allocation was never the bottleneck (walk costs 367ns/row
  with zero allocs; decoded costs ~2.2µs with three). Time is CPU —
  hashing, decode loop, memcpy, locks. No allocator swap, no arena,
  no unsafe: all rejected with evidence.
- Shipped from the census: `get()` decodes borrowed from the shared
  Arc instead of cloning the full bytes into a transient Vec (−1 alloc
  and −1 memcpy per point-get, mechanical certainty).

### v0.8.16 — count-cache + a real correctness fix found profiling
- **O(1) live counts**: the `collection_counts` map existed but was
  dead (never initialized). Now maintained in `update_index_entry`,
  seeded from the recovery sort, read by `count_prefix` (122µs → 164ns
  per query). Small indexed queries ~1.6x (169 → 107µs); gate medians
  roughly doubled on the re-run.
- **Correctness fix (v0.8.5 regression)**: FullCollection limit
  pushdown pre-truncated *before* filter matching — unindexed
  filtered queries with limit returned wrong (usually empty) results.
  Gated on filter-free; filtered scans collect-then-truncate. Locked
  by a keeper test (unindexed `tag` filter + limit exactness).
- **Quiescence covers backfills**: `create_*_index` rebuilds run
  detached and served partial results with no signal (caught the
  profiler red-handed: 0-row pages mid-backfill). Panic-safe in-flight
  counter on all three backfill sites, surfaced as `index_backfills`
  (Rust + FFI JSON). `apply_replicated_ops` routed through
  `update_index_entry` (also fixes its sorted_keys bypass).

### v0.8.15 — startup latency: measure first, then cut
- Measured release open→ready: 14ms fresh, 93ms per 10k warm docs
  (Always 420ms on an 11MB WAL — honest I/O+parse, ~40MB/s). The
  felt slowness was elsewhere, and both causes are fixed:
- `benchmark.cpp`: the unconditional 1.5s "waiting for indexes" sleep
  is now a readiness poll (instant on fresh DBs, ~9s saved per full
  run, more correct on real ones).
- CLI one-shot: the v0.8.14 quiescence wait was over-scoped for reads
  (blob drain/maintenance don't affect correctness and can take
  minutes) — downgraded to readiness-only with the same 30s bound.
- Non-finding, recorded so nobody rediscovers it: an 11MB-vs-0.9MB WAL
  "asymmetry" between bench dirs was just different doc counts (gate
  runs reseed Manual at 1k docs; Always still held 10k). Census
  verified: exact counts, payloads intact, overwrites/deletes correct.
  Recovery stays sequential per collection (parallelism helps only
  multi-collection DBs — skipped with the evidence).

### v0.8.14 — quiescence API (settle the engine, then measure)
- New `QuiescenceStatus` (`indexes_ready`, `pending_index_ops`,
  `pending_blob_bytes`, `queued_blob_items`, `maintenance_running`)
  with `quiescence_status()`, `is_quiescent()` and
  `await_quiescent(timeout)` (two consecutive clear samples — a
  millisecond gap between write batches must not read as settled).
  Covers all four background stages, including async index updates
  (new in-flight counter; std mpsc has no `len`) and a new
  maintenance flag on the 5s system thread.
- FFI: `hk_engine_await_quiescent` + `hk_engine_quiescence_status`
  (JSON). CLI waits for quiescence after open (was readiness-only —
  cursor queries pre-settle repeat rows). `benchmark.cpp` settles
  before scan stages.
- Gate: `Batch>=0.5xSingle` (Manual-mode thin margins: batch and
  single do near-identical work per doc without fsync; observed median
  0.82x on load — the tripwire now catches breakage, not noise).
- Test-link fix: integration tests link `hakodb.dll` (fresh import
  lib) instead of `hakodb.lib` (deleted by build.rs to stop shadow
  staleness) — the 1181 break this caused, resolved properly.

### v0.8.13 — views across SDKs; node backend resurrected
- **Go**: `ViewDoc` (`GetView`, `GetInt/Float/Bool/String/Bytes`,
  `HasField`, `ToDoc`) + `CursorWalkView` via a second cgo trampoline.
  Builds clean under GCC 16.
- **Pascal** (FPC-clean): view imports, `THKViewDoc`, `THKQuery.WalkView`,
  `THako.GetView`.
- **JS**: point-view numerics + `ViewDocSnapshot`/`viewDoc` on both
  backends and the client (`tsc` clean; koffi verified end-to-end
  against the real DLL). Strings and walk callbacks stay on
  resolve/raw paths — no backend memory reads, by design.
- **Tauri**: `indexes_ready` probe and stateless `view_get_field`
  (lazy scalar pulls, no decode) + `tauri.ts` wrappers.
- **CLI**: waits for index recovery after open (pre-readiness cursor
  queries repeated rows — correctness, not just speed).
- **Found en route**: the node/koffi backend was dead three ways —
  missing opaque declarations (load-time throw on every struct type),
  `OnSnapshotCB` vs the registered proto name, and auto-decoded
  `char*` returns that leak + crash on free. Fixed with upfront
  opaques, the proto name, and a disposable string type wired to
  `hk_string_free` (never C free — Rust allocator). Also caught a
  glued `#[no_mangle]` that hid `hk_rawdoc_to_doc` from the DLL while
  rlib tests passed.

### v0.8.12 — gate margin hardening + stale import lib, fixed
- **Gate**: median-of-3 Manual runs (justified in one session: reps
  read Qry 4832/8966/8551, Cmp 6585/7855/4617, Off 1965/6612/5704 —
  rep 0 alone fails three checks). Medians reject transients;
  `Qry>=0.85Cmp` tolerance absorbs systematic wobble (both stages are
  fixed-cost-dominated at 20 rows, so the relation measures jitter;
  the 10x+ bug classes it guards still trip). ~3x gate time.
- **Import lib**: `build.rs` no longer copies `dll.lib` → `lib` (it ran
  pre-link, so lib lagged one build forever, shadowing the fresh DLL
  in MinGW search order with ghost undefined-references). It deletes
  the shadow instead — MinGW links the always-fresh DLL directly,
  proven by relink. No consumer needed the MSVC lib.

### v0.8.11 — FFI views + lazy-vs-lazy benchmark stage
- `HK_ViewDoc` + 9 functions (`hk_view_get/free`, `field_count`,
  `has_field`, typed `get_int/float/bool/str/bytes`, `to_doc`) and
  `hk_cursor_walk_view` with `HkViewWalkCallback` (borrowed id + view
  handle, valid for the call only — stack-slot views, no alloc, no
  free protocol). Strict scalar matches; views never inflate (resolve
  via `to_doc` + `hk_doc_resolve_blobs`).
- Both harnesses gain the lazy stage: HakoDB 2-pull view walk vs
  SQLite narrow id/tenant/age select. Measured at 10k complex docs:
  **893k vs 1.11M (0.8x)** — same work, honestly close; our remainder
  is per-row framing walks (tenant sorts last) + callback hops.
- Full map at 10k: decoded ~3x (owned construction), lazy 0.8x,
  raw/key parity-or-better. Each shape now has its fair fight.
- Gate note: `Qry>=Cmp` flaked twice (Cmp spiking 2x run-to-run) then
  passed at +53% — untouched paths, transient box noise, but the
  composite path's variance deserves its own look (margin hardening).

### v0.8.10 — borrowed views: our own sharp side
- New `DocView` (pinned `Arc` + lazy per-field pulls), `db.get_view`
  and `db.walk_view`: the `sqlite3_step` + typed-accessor analog.
  Header-only validation at construction (a full up-front framing pass
  cost ~2x on scans for corrupt data storage never holds); per-field
  access is bounds-checked, `to_owned_doc` decodes strictly.
- Measured in-process release: point-view **649k ops/s** (vs 235k owned
  get), walk count-only **2.33M docs/s**, walk + one field pull **887k**.
  The lazy-vs-lazy comparison SQLite's shape always deserved is now
  winnable on our side too.

### v0.8.9 — benchmark scan parity (HakoDB vs SQLite, 1:1)
- Both harnesses grow the same full-scan trio (×5 iters, printed after
  the matrix): decoded forward/reverse over all live docs plus a
  byte/key-only scan (`hk_cursor_walk` vs id-column select). Same stage
  order (scans run before bulk delete), same math, row counts printed
  for verification.
- Measured head-to-head, same box: at 10k complex docs, decoded
  ~130–220k vs ~430k owned-vs-owned (per-row construction efficiency —
  8 mallocs + cursor step vs id Strings + field vecs + interning), raw
  walk ~6.0M vs key scan ~6–7M (parity). At 1k hot docs the walk hits
  ~10M (L2-resident Arcs).
- Honest reading: the decoded gap narrowed to construction efficiency
  once SQLite truly materialized (accessor pokes alone measured borrowed
  buffers). Raw is where the designs meet, and the walk leads there.

### v0.8.8 — SDK wiring: raw + walk everywhere it fits
- **Go** (`go/hakodb`): vendored header + `RawDoc`/`RawResultSet`
  (`ExecuteQueryRaw`, `Bytes`, `ID`, `StartAfterRaw`, `ToDoc`) and
  `Engine.CursorWalk` via a `cgo.Handle` trampoline (same pattern as the
  watch bridge; builds clean under GCC 16). `IsIndexesReady` already
  existed.
- **Pascal** (`HakoDBRaw` + `HakoDB.pas`, both compile under FPC
  3.2.2): raw imports, `THKRawDoc`/`THKRawResultSet`,
  `THKQuery.ExecuteRaw`/`StartAfterRaw`/`Walk` with `THK_WalkCallback`.
- **JS** (`native.ts` both backends + `client.ts`, `tsc` clean):
  `queryExecuteRaw`, raw set accessors, `queryStartAfterRaw`,
  `rawDocToDoc`, plus `RawQuerySnapshot`/`getRaw`/`startAfterRaw` at the
  client level (scan-many/touch-few: page raw, resolve selected rows).
  Deliberately absent: `rawDocBytes`/`Id` (need unverifiable
  backend memory reads — resolve-or-anchor covers everything) and JS
  walk callbacks (a walk you can't touch rows in is a counting loop;
  use Go/C++/Pascal for byte-level walks).
- **Tauri gateway + `tauri.ts`**: `query_raw` (bytes cross msgpack as
  bin → Uint8Array) and `decode_raw` (selected-row resolve
  server-side). Pointers never cross into TS — raw crosses by value,
  which is exactly the honest shape: cheaper protocol (bytes vs JSON),
  never zero-copy.
- CLI untouched by design (`run_query`'s 24-arg threading for an
  id+len debug print isn't worth the churn).
- Ops note: `target/debug/incremental` had eaten the disk (32GB tree,
  110MB free); cleared, 14GB back. Watch it on CI.

### v0.8.7 — integrity matrix: two real bugs caught
- New `tests/codec_integrity.rs`: codec identity on every Value arm,
  then a mixed dataset (scalars, unicode, nested, blobs, overwrites,
  deletes, 300-row volume) read back through **every** path — get,
  scans both directions + paging, offset/limit, unordered limit,
  raw+decode, walk+resolve, projections — fresh AND reopened, with
  `encode(decode(bytes)) == bytes` on every stored row.
- **Bug 1 (genuine): `Value::PartialEq` missed Binary/Array/Reference
  arms** — any `==` on docs holding those values returned false while
  `Ord` ordered them fine. Fixed; eq/cmp consistent.
- **Bug 2 (genuine): `decode` accepted truncated buffers** as silently
  short docs (iterator ran dry mid-document, no error). Decode is now
  strict: field count AND exact consumption required. All 92 tests pass
  unchanged — no caller relied on lenient decode.
- **Documented semantic**: blob storage is type-erased bytes; inflation
  restores String iff valid UTF-8 else Binary. Locked both sides in the
  matrix (changing it needs per-blob type tags — separate decision).

### v0.8.6 — FFI walk: 1.64M docs/s over the ABI
- `hk_cursor_walk(engine, query, cb, userdata)` + `HkWalkCallback`
  typedef (header-regenerated): one FFI call per scan, borrowed
  `(id, id_len, bytes, bytes_len)` per row, `false` stops early,
  returns rows visited / -1 on error. C cannot unwind so the trampoline
  needs no per-row shield; same no-reentry contract as `db.walk`.
- Measured in-process release: **1.64M docs/s** over the ABI (vs
  2.1–2.5M native with-id — the delta is one indirect call per row).
  The dbbench backend can now grow its raw branch on this (caller side).

### v0.8.5 — decoded scans 150k → 560k (fetch machinery, not codec)
- **Measured first**: codec floors are decode 950ns / encode 209ns per
  100B doc — decode is only ~14% of the 6.7µs scan row. The rest was
  phases 3–5 (offset-sort, String re-clones, restore-order map) running
  even when the index already yields final order.
- **Satisfied fast paths**: order- + filter-satisfied scans now decode
  in scan order — sequential to 2000 rows, order-preserving parallel
  beyond (`execute_satisfied_parallel`: one guard, Arc staging, par
  decode). Small unsatisfied queries keep the old ≤250 path; big
  unsatisfied keep phases 3–6. No behavior change, just skipped work.
- **FullCollection limit pushdown**: unordered TOP-N no longer collects
  the whole collection per page.
- Result: decoded keyset scans **~150k → 564k fwd / 485k rev**;
  `benchmark --gate` PASS (one noise FAIL in three runs on the Batch≈
  Single margin — read-only batch, reruns green).

### v0.8.4 — zero-alloc walk: 2.1–3.3M docs/s
- New `db.walk(query, callback)`: the engine lends each row (`&str` id,
  `&[u8]` bytes, borrowed under one read lock), `false` stops early.
  No per-row String, Arc bump, Vec, or per-page plan — SortedKeys scans
  for now, index-satisfied filters/ordering required, callback must not
  re-enter the engine (documented, same rule as nested MDBX txns).
- Measured in-process release, 20k docs: **with-id 2.1–2.5M**,
  **count-only 3.35M vs MDBX 3.66M** (0.92x — effectively parity; our
  remainder is one HashMap lookup vs their cursor bump). The 2M bar from
  the design review, cleared with room to spare.

### v0.8.3 — raw FFI surface for byte-fair benchmarks
- `HK_RawDoc` / `HK_RawResultSet` + 7 functions (`hk_query_execute_raw`,
  `hk_rawresult_{count,get,free}`, `hk_rawdoc_{bytes,id}`,
  `hk_query_start_after_raw`, `hk_rawdoc_to_doc`). Same slab + borrowed
  contract as the decoded path; same `HK_Query` builders (raw forced
  internally). Measured in-process: **~670k docs/s** over the ABI vs
  ~1.03M native raw (the gap is per-row id copies on the caller side)
  vs MDBX 3.66M pointer bumps — remaining 5x is per-row allocs + HashMap
  that only a zero-alloc cursor-callback API would remove. Honest
  raw-vs-raw comparison is now possible; `t_hakodb.cc` needs its raw
  branch (caller side).

### v0.8.2 — inline-at-write + raw scans: 1M+ docs/s
- **Raw scans hit 1.03–1.20M docs/s** (was ~289k). New `Query.raw` /
  `db.query_raw()` stops after the index walk and shares buffers
  (`read_pointer_shared`, zero copies for inlined docs) — no decode, no
  rayon. Requires index-satisfied filters/ordering; bytes are opaque
  storage encoding (decode with `HakoDoc::decode`).
- **Inline-at-write** (the bigger lever): every put used to land as
  `BlobPending` and re-encode on *every read* until background
  conversion — small docs in Manual mode never converted at all. Writes
  now store `Inlined` with the bytes already encoded for WAL (durability
  identical, worker swap no-ops, pre-flush blob reads still resolve via
  the flush queue). Fresh-state reads run at steady-state speed:
  point-gets ~105k → ~235k native, FFI+JSON ~50k → ~90-103k.
  Always-profile writes unchanged (636 WPS, in-band).
- **Two pre-existing flakes fixed**: (1) queries issued before background
  index recovery silently plan `FullCollection` (cursor bounds then
  ignored, pages repeat) — tests now poll the new public
  `is_indexes_ready()` (mirrors the FFI); benchmark authors take note.
  (2) `bulk_json_matches_per_doc` raced the blob flush (3/6 fails on
  main) — now polls for persistence instead of luck.

### v0.8.1 — reverse-cursor parity + point-get push (dbbench vs MDBX)
- **Reverse cursor 27x → ~1.1x.** Descending `ORDER BY id` with cursor
  bounds fell through the id fast path into full-scan + sort per page.
  The planner now emits `SortedKeys{reverse + bound}` for any anchor and
  the executor walks backward from a binary search
  (`sorted_key_range_reverse`, O(log N + limit)) — same path as forward.
- **Point-get 46.8k → ~80k (harness-equivalent).** Split measured:
  engine floor ~105-140k (vs MDBX 136k raw memcpy — competitive given
  full doc decode), FFI wrapper tax ~2x, `hk_doc_to_json` Binary arm
  ~11µs (100 boxed Numbers per 100-byte value). Fixes, all
  byte-identical output: streaming JSON serializer (digits need no
  escaping; keys still via serde_json; sorted order kept), borrowed C
  strings in `hk_engine_get`, single version lookup + audit-gated allocs
  in `get()`. Remainder is real work-per-row (decode + JSON text vs
  pointer bumps) — see `tests/cursor_parity.rs`.

### v0.8.0 — sync hub/server release
- The sync batch graduates to minor: managed hub
  (auth, groups, data plane, SSE, admin console, TLS, systemd + Windows
  Service), mesh discovery modes (mDNS / broadcast / both), rejoin-safe
  local-only deletes, and fail-closed encrypted sync (Layer 0 handshake
  capabilities, sender/receiver/relay enforcement — no silent plaintext
  leaks to unverified peers). `net-sync` + `cloud-sync` ride in default
  features. Core engine behavior and performance unchanged (verified with
  `benchmark --gate`, see below).

### v0.7.14 — encrypted sync goes fail-closed (Layer 0)
- Encrypted collections no longer replicate as silent plaintext to
  unverified peers. Handshakes now carry key fingerprints (`SyncCaps` on
  mesh, `enc_fp`/`enc_cols` on cloud auth); senders skip, receivers drop,
  and relays filter per recipient — all with throttled loud warnings.
  Plaintext deployments are byte-identical; mixed-version meshes stay
  connected. See [Sync encryption posture](#sync-encryption-posture-read-this-before-encrypting).

### v0.7.13 — net-sync + cloud-sync in default features
- The release DLL now exports the full mesh + cloud surface
  (`hk_net_syncer_*`, `hk_cloud_sync_*`), matching what the Go/JS/Pascal
  SDKs already wrap. Previously those symbols existed only with explicit
  features — SDK calls against the default DLL failed at runtime, not at
  compile time. `tauri-gateway` stays opt-in.

### v0.7.12 — WAL reserve off by default
- **Measured, not theorized.** A/B on the fsync-bound Always profile:
  746 WPS with reserve 0 vs 626–764 across five reserve-4MB runs — inside
  the noise band. The fsync cost dominates so completely that file-growth
  metadata is unmeasurable at this scale.
- Default `wal_reserve_bytes` is now 0 (was 4 MB): no phantom size per
  shard, no surprise floors on mobile storage. Opt back in per workload
  via `hk_config_set_wal_reserve_bytes` if a long-soak test ever shows
  fragmentation-driven fsync decay.

### v0.7.11 — WAL history compaction for hot-small collections
- **Problem.** Small-but-hot collections (sync checkpoints, carts, sessions)
  appended WAL history nothing ever reclaimed: segments never spill at that
  volume, and `compact()` early-returned before the WAL rewrite when no
  segments needed merging — not even manual compact helped.
- **Fix.** `StorageEngine::compact()` now rewrites the WAL snapshot whenever
  stale history dominates (file past the compaction threshold *and* over ~3x
  live inlined bytes — O(1) check, tombstones count as zero), even with zero
  segments to merge. Same bounded rewrite runs once at open (best-effort).
  Existing `compact` CLI/FFI/app paths reclaim automatically.

### v0.7.10 — Pascal SDK install fixes + component polish
- Canonical runtime/designtime split (`HakoDBPkg` + `HakoDBDesign`);
  the single mixed package would not install.
- Package renamed `HakoDB` → `HakoDBPkg`: the IDE auto-generates a
  `<PackageName>.pas` stub that had overwritten the engine unit, causing a
  phantom circular reference.
- Palette icon (`thakodbcomponent.lrs`, built from `.xpm` via `lazres`).
- `NetSyncEnabled` / `CloudSyncEnabled` master switches (default off);
  sync properties are inert until enabled.
- `THKDiscoveryMode` + `SetDiscoveryMode` + component `NetSyncDiscovery`
  property surface the net_sync discovery choice.

### v0.7.9 — developer-chosen discovery: mDNS / broadcast / both
- **Why.** v0.7.8 proved UDP broadcast beacons (no MulticastLock, pure Rust),
  but gated them Android-only — where no desktop listens, so mixed groups
  could never meet. Discovery must be symmetric: this release puts the choice
  in the developer's hands on every platform.
- **How.** `NetSyncer::with_discovery(DiscoveryMode::{Mdns, Broadcast, Both})`
  (mirrors `with_relay`; CLI `serve --discovery <mdns|broadcast|both>`).
  Defaults preserve history: **mDNS on desktop, broadcast on mobile** — every
  existing deployment behaves bit-for-bit as before with zero config.
- **Mixed-group recipe.** A desktop joining mobile peers opts in once
  (`--discovery both`); one-directional discovery suffices per pair (whoever
  hears, dials) and beacon gossip spreads membership group-wide. Beacons carry
  `{id, room_hash, tcp_port, known_peers}`, receivers use the UDP source IP
  (multi-interface safe — the exact failure that killed the v0.6-era beacon,
  which advertised self-reported IPs, room-unaware, dial-per-packet).
- mDNS paths untouched; no wire-protocol change; no new API beyond the
  builder flag; no cloud_sync change.

### v0.7.8 — Android UDP broadcast discovery + membership gossip
- **Why.** Android's WiFi stack filters inbound multicast without a Java-side
  `MulticastLock`, so mDNS browsing silently hears nothing. Subnet *broadcast*
  is not filtered: no lock, no new permission, pure Rust on `INTERNET`.
- **How.** On `target_os = "android"` only, each node beacons
  `{id, room_hash, tcp_port, known_peers}` to `255.255.255.255:5354` every 5s
  and listens on the same port. Receivers take the sender address from the UDP
  source (multi-interface safe) and merge gossiped peers, so finding one peer
  bootstraps the group. Stale entries expire after 45s (broadcast has no
  leave event). Desktop binaries are unchanged: same code paths, mDNS only —
  the spawn sites are the only target-gated lines.
- No new API, no wire-protocol change, no cloud_sync change.

### v0.7.8 — Android UDP broadcast discovery + membership gossip

### v0.7.7 — rejoin-safe local scope: vacuum + delta-send filter
- **net_sync rejoin leak closed.** `handle_delta_send` (mesh bootstrap/catch-up)
  now filters local-only tombstones and collections, matching the live tailer
  and both cloud catch-up paths. No handshake path can transmit a local mark.
- **Vacuum.** `vacuum_collection` purges a collection's tombstones from the
  index with zero WAL traffic (FFI `hk_engine_vacuum_collection`, CLI `vacuum`,
  Tauri `vacuum` op). Version drops to the newest live doc, so the next
  handshake pulls peer state instead of defending local deletes.
- **Rejoin recipe (reset now, restore later, wipe nothing):**
  1. `delete_where_local` / `delete_local` (or `collection-local`) — reset stays
     local; fresh tombstones keep the version ahead so no ping restores early.
  2. Optionally turn sync off while reset.
  3. To restore: `vacuum_collection` + `replicate_collection` (or
     `collection-local --off`) — marks clear, tombstones gone, version drops.
  4. Next handshake pulls the room state; nothing is pushed outward at any step.
  Without vacuum, a fresh local tombstone correctly outranks older peer puts
  under LWW (the doc stays deleted — that *is* the local-only promise).
- `replicate_collection` clears a collection's flag plus all its key marks
  (prefix-safe: `c` never eats `c2`). SDKs: Go/JS/Pascal + Tauri `vacuum`.

### v0.7.6 — local-only deletes + tombstone catch-up fix
- **Local-only signal.** `delete_local` / `delete_where_local` / `delete_ids_local`
  (FFI `hk_engine_delete_local`, `hk_query_delete_local`, CLI `--local`) mark keys
  so no sync tailer or handshake ever transmits them — the app owns the deletion.
  `set_collection_local` scopes whole collections (CLI `collection-local`, shown in
  `collections`); `replicate_key` opts a key back in. Marks persist in
  `__hako_system/local_only` across restarts.
- **Handshake-stability rule.** Local-only ops keep fresh tombstone timestamps, so
  the deleter's version clock advances and no ping/catch-up can push the doc back.
  Resurrect rule: a genuinely *newer* remote put still applies (LWW); stale
  replays are rejected.
- **Tombstone catch-up fix.** Handshake catch-up (`send_catchup_deltas`,
  `push_client_deltas_upstream`) now replays tombstones as timestamped deletes —
  previously put-only, so a peer offline during a delete never learned of it.
  The cloud ingest Delete arm gained the missing LWW check; `BlobPending` docs
  (previously also skipped) are included too.
- SDKs: Go `DeleteLocal`/`DeleteWhereLocal`/`SetCollectionLocal`/`ReplicateKey`,
  JS `deleteLocal`/`deleteWhereLocal`/`setCollectionLocal`, Tauri
  `local_only` op flag + `localOnly()` constraint, Pascal `DeleteLocal`.

### v0.7.5 — deferred blobs, parallel inflation, bulk JSON
- **`defer_blobs` query flag** — queries can skip blob inflation and return a `{"__blob__": {"len", "offset"}}` placeholder per blob field instead of the bytes. A 20-doc query over 50 KB images drops from ~1.2 ms to ~240 µs (~5×; more for larger blobs).
- **`hk_doc_resolve_blobs`** — fetch the real blob bytes for a deferred doc on demand (point-get path, stays fast).
- **Parallel blob inflation** — multi-blob docs inflate link targets on the rayon pool; link-free docs skip the scan entirely.
- **`hk_result_set_to_json`** — stream a whole result set to one JSON array in a single call (~1.92× vs per-doc `hk_doc_to_json`).
- **CLI `--defer-blobs`** on `query` (one-shot and serve mode); `get` stays eager. Tauri `QueryInput.defer_blobs` supported end to end.
- SDK surface: Go `DeferBlobs`/`ToJSON`/`ResolveBlobs`, JS `query.deferBlobs()`, Pascal `THKQuery.DeferBlobs`.
- `build.rs` refreshes the Windows import lib on every build (stale `.lib` after header regen is gone).

### v0.7.4 — durability fix + perf gate
- **Linux fdatasync restore** — WAL append/flush uses `sync_data` (fdatasync) instead of `sync_all`; codespace `Always` write throughput 535 → 1115 WPS (+109%). No-op on Windows (`FlushFileBuffers` covers both).
- **`benchmark --gate`** — CI-enforced regression gate (`.github/workflows/perf.yml`): Qry ≥ Cmp, Off/Cur within 2×, point-get > 5× query, batch ≥ single, plus smoke floors.
- `benches/read_path.rs` + `benches/write_path.rs` criterion benches tracked in git (were ignored).

### v0.7.3 — read/write path optimization
- **Zero-copy decode** — `Pointer::Inlined(Arc<Vec<u8>>)`, byte-compare matcher (`unified_match_decode`), scratch-buffer scalar encode, field-name interning.
- **Limit pushdown** — `range_scan_limit` and unordered single-`Eq` yield to the secondary index instead of the composite path; empty-`ORDER BY` limit pushdown with offset-safe limits.
- **Id-cursor fast path** — `start_at`/`start_after` on document id resolves to a `SortedKeys` Vec range instead of a composite scan.
- **Plan-cache key fix** — cursor bound tags (`start_at` vs `start_after`) included in the key; previously colliding plans could return wrong pages.
- **Write fast path** — `put_owned` / `hk_engine_insert_take` (no clone on owned docs), shard-lookup hoist, `ChangeEvent.path: Arc<str>`, 8192-entry version-stamped hot doc cache.
- **WAL headroom** — `wal_reserve_bytes` (default 4MB since v0.8.18, was
  opt-in 0 since v0.7.12; sparse, internal collections skip it) via
  `HakoConfig::wal_reserve_bytes` / `hk_config_set_wal_reserve_bytes`.
- **Write-phase timers** — `WRITE_STATS` + `write_stats_report()` / `hk_debug_write_stats()`; `benchmark --profile=<mode> --wstats` attributes write latency (Manual ~11.7 µs after shard hoist, −24%).

### v0.7.2 — pagination, WAL hardening, FFI slab
- **O(1) offset pagination** — `sorted_key_range` slice + `offset_to_apply_later`; descending order via `SortedKeys` reverse ranges.
- **WAL decoder + recovery fixes** — padding-safe replay/tail/reset, Manual-mode double-size fix, recovery-vs-write race fix (`entry().or_insert`).
- **FFI slab allocator** — `Vec<HK_Doc>` slab refactor for result sets; `eprintln!` → log sink; `tests/ffi_roundtrip.rs` + `tests/write_path.rs`.
- **Fair benchmark** — all four query shapes decode the same 20 docs (limits raised 5 → 20), so Qry/Cmp vs Off/Cur numbers are comparable.
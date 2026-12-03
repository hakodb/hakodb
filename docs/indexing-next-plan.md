# Next indexing work: #369 phase 2/3 + #354, in one order

Status: plan. Recovered from session `ses_e18c759b9ffeAVXY7e2DUkfMT2` and its
22 sub-agent sessions (see "Sources"). Nothing here is implemented yet.

## 1. What the earlier discussion actually decided

Owner, parent seq=65312 (2026-11-30): field-id existed in the Firelite era and
cost read+write overhead to resolve/encode names; a design that removes that
overhead is worth a minor bump. `#337` (adopting proven engine techniques) is
interesting. And: "ada diskusi tentang restructur/refactor system indexing karena
lebih rumit dari sistem engine lain yang menggunakan row (jika tidak salah),
bagaimana dengan ini?"

Findings from the two research sub-agents and the quantitative study:

- Firelite `Catalog` (`src/util/catalog.rs`) lived 2026-03-24..27, removed in
  `b13862d "no catalog"`. Overhead came from a **global first-use id registry**
  (`RwLock` per field, `format!` per encode, occasional full-file rewrites) and
  **peer divergence** (ids assigned by local first-use order). Not from field ids
  per se. Replacement today is `FIELD_NAMES` TLS interning, which needs no ids at
  all.
- The row-vs-encoded-framing gap is real: projected scans still do
  pointer -> bytes -> `HakoDocView::iter()` per candidate, even when only two
  fields are wanted. Cheap fixes do not close it:
  - idea A (stream TopN) shipped in v0.23.39, idea B (cached matcher) in
    v0.23.40: **1.55x on the diagnostic order-unsatisfied lane, no gain on the
    standard lane** (which is order-satisfied, `secondary_index_range(key)`).
  - idea C (top-k threshold pruning): reverted, no reliable gain.
  - field-offset sidecar **per pointer**: reverted, 6.305 -> 7.256 ms.
  - block bloom per 16 docs: reverted, 2.615 -> 3.807 ms (#365).
- Conclusion recorded in #363 and in the recommendation docs: the only remaining
  design for the standard lane is a **dense columnar array keyed by scan slot**
  (#269/#337), which is a representation decision and needs an explicit minor
  bump.

`#337` is the study umbrella. **`#369` is the execution tracker**: Phase 1 format
(shipped in v0.24.0), Phase 2 query wiring, Phase 3 columnar sidecar by scan slot
if gaps remain. `#363` and `#276` are closed; `#337`, `#269`, `#329`, `#336`,
`#365` are open.

## 2. Where we are after v0.24.1

- #341 fixed (plan-cache offset key + memoised secondary-only set, PR #371).
- #369 phase 2 step 1 done: v7 = u16 field ids (PRs #372/#373), 158.4 -> 98.4
  B/doc on the probe shape, v0.24.0 bytes still decode, collision probe safe.
- #354 diagnosed: reopen ~125 ms decomposes into `Hako::open` ~18 ms plus
  `await_quiescent` ~60 ms, of which **57-58 ms is one-threaded
  `IndexManager::import_state`** (`src/index/manager.rs:496`) - the bincode
  deserialize of the whole RAM index. `with_fixint_encoding` changed nothing;
  moving the snapshot write inside `Drop` changed nothing (both rejected).
- Standard-lane gaps are unchanged: `full_scan` ~1.8 ms vs SQLite ~0.41 ms,
  `cursor`/`offset` ~3x, `range_query`/`aggregation` ~2.4x.

## 3. Execution order (A and B are independent, C depends on B)

### A. #354 - parallel snapshot import (no format change to documents)

`import_state` is one `bincode::deserialize` of
`(secondary, fts, composite_trees, tails, hnsw)`. Split the snapshot into
per-family frames and decode them on rayon workers (rayon is already a dep),
then merge. Expected 57 ms -> ~15-20 ms on 4 cores.

- Keep the existing single-blob format as a **fallback read branch**; the import
  already has three format branches, so old stores keep working.
- Write the new framed format only after the reader is proven to accept both.
- Gate: reopen median <= 40 ms on the hako-backend box, 17/17 checksums, no
  `point_read`/`write` regression, cold/warm reported separately.
- Files: `src/index/manager.rs` (export/import), `src/engine/engine.rs`
  (recovery STEP A), new test for old-format fallback.

### B. #369 phase 2 - id-based matching in the residual read path

**Superseded (v0.25.0, #386):** the v6/v7/v8 field-id layouts are removed, so
there is no id in the body to match on and the id-based matcher is gone with
them. The idea - compare an integer instead of a name - needs a persisted
schema (dense field ranks), not a hash folded into the document; that is a
larger design question, tracked in #386.

The original proposal (for the record): v7 documents already carry `u16` ids in
the body. The residual matcher (`worker.rs::match_preverified_fields`, used by
`matches_filters_view_cached`) still resolves every field name per candidate.
Change the *filter side* instead: compute `field_id(filter.field)` **once per
query**, compare the body id as an integer, and only on an id hit confirm the
name from the doc header (guards the u16 collision case). Non-matching fields
cost no name resolution at all.

- No registry, no persistence, no format change: the header is self-describing,
  so the id hit is verified against the inline name before matching.
- Applies to v6 (u64) and v7 (u16) via the existing `read_id()` widening.
- Gate: checksums `100:25782`, `100:321100`, `100:304950`, `543:2114619`,
  `100:123750` identical; `point_read`/`write` within noise; cold/warm split.
- Files: `src/query/executor/worker.rs`, `src/document/hako_doc.rs` (expose the
  id to the iterator instead of re-resolving), new parity test.

### C. #369 phase 3 / #337 - dense columnar sidecar by scan slot

Only after B is measured. This is the structural fix for the standard lane and
it must be designed **together with the snapshot format** so reopen does not get
slower:

- Per collection, per hot projected field: a dense array of encoded values in
  **scan order** (the `SecondaryIndexRange(key)` order), not a per-pointer map.
  A projected scan then walks two arrays instead of doing pointer -> bytes ->
  framing per candidate.
- Derived, rebuildable state: on-disk documents stay v5, no new index on
  the filtered field, no `QueryPlan`/public API change. Invalidation rides the
  existing shard write version (`global_version`), never a per-candidate lock.
- Persist it inside the index snapshot with a bulk-decodable layout (arrays of
  fixed-stride values where possible). That is also what makes A cheaper: bulk
  array decode instead of nested `HashMap` + per-entry BTree inserts.
- Owner approval required before any format/version bump. Until then it is a
  design doc plus a probe, not a format change.

## 4. Gates common to all three

- 5 warm + 5 cold runs, interleaved, medians + CV; report both directions once
  (an earlier `write`/`seed` "regression" was an artifact of always running the
  candidate second and flipped on reversal).
- 17/17 checksum MATCH on the harness; no lane-shape changes, no new index on
  the filtered field, no durability change.
- Full suite + `cargo clippy --all-targets` zero warnings.
- Negative results get written down with numbers, not just "reverted".

## 5. Sources (context recovery)

- Parent session `ses_e18c759b9ffeAVXY7e2DUkfMT2`: owner seq=65312, and the
  response/field-id history at seq=65342-65354.
- `ses_dd418ae25ffe5OMO56xbIxk10I` "find indexing refactor discussion" - the
  exact owner quote, the deferred/rejected list, and the "dense column arrays
  keyed by scan slot" conclusion.
- `ses_dd4196863ffeH3M7WxG8uvIPRC` "find old field-id implementation" - Firelite
  `Catalog` history and why it was removed.
- `ses_dd67836f7ffeRY5OFKhTHztEXQ` "design block pruning sidecar" - why bloom
  per block does not fit the harness distribution (name cycles every 25 docs,
  inlined pointers, no segment block to key on).
- `ses_dd5d895daffeSJ4NysBrEUZ4p9` "quantitative cost model study" - per-lane
  equations and the ceilings for A1/A2/A3 vs A6 (columnar).
- `ses_dd3f7bfccffeBwQdxUUGZyY0M2` "design phase1 v6 field-id" - the Phase 1
  self-describing-header decision and the list of Phase 2/3 items.
- `#354` comment of 2026-12-01: the reopen phase probe and the rejected
  experiments above.

Context extraction helper added at `C:\Dev\tools\ocfix\occtx.py` (`children`,
`grep`, `tail`, `session`; read-only, stdlib only) so this can be repeated
without ad-hoc scripts.

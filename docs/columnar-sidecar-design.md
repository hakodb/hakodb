# C: dense columnar sidecar by scan slot (#369 phase 3 / #337)

Status: **design proposal, not implemented.** Needs an explicit go-ahead before
any code lands, because it changes what the index snapshot contains (not the
document format).

## Why C is still needed after A and B

Measured on hako-backend, 10k docs, 5 warm + 5 cold runs, `--profile optimal`:

| lane | SQLite | HakoDB (v0.24.1) | after B |
|---|---:|---:|---:|
| `full_scan` | 0.397 ms | 1.646 ms | **1.825 ms** on the opt-in v6/v7 path (was 1.913) |
| reopen | 0.38 ms | 125-131 ms | **90-96 ms** after A |

B (id-based residual matching) buys ~4.5% on the opt-in residual lane. The
standard lane's dominant cost is unchanged: pointer -> bytes -> framing walk per
candidate, even when only two fields are wanted. Cheap fixes have been tried and
measured out: streaming TopN + cached matcher only helped the diagnostic lane,
top-k threshold pruning reverted, per-pointer field-offset sidecar reverted,
block bloom reverted, lazy header parse reverted (2.304 ms).

So the remaining fix is structural: give a projected scan a dense array to walk
instead of a pointer indirection per row.

## Form

Per collection, for each hot projected field, a dense array **in scan order**
(the `SecondaryIndexRange(key)` order), not a per-pointer map:

```
struct ColumnarSidecar {
    generation: u64,                  // shard write version it was built from
    keys: Vec<Arc<str>>,              // sorted doc ids, aligned with every field
    fields: HashMap<Arc<str>, Column>,
}
enum Column {
    Ints(Vec<i64>),
    Strs(Vec<Arc<str>>),
    Bools(Vec<bool>),
    // other scalar types as needed; non-scalar/absent = Absent column
    Absent,
}
```

A projected scan (`name = ? ORDER BY key LIMIT 100`) then walks positions
`i in 0..keys.len()`, compares `fields["name"][i]`, and only materialises
`fields["key"][i]` and `fields["score"][i]` for survivors. No `read_pointer_shared`,
no `HakoDocView::new`, no framing walk per row.

The sidecar is **derived, rebuildable state**: on-disk documents stay v5/v6/v7,
no new index on the filtered field, no `QueryPlan` or public API change. When it
is missing or stale, execution uses today's pointer path, so it is fail-closed by
construction (never a wrong row, only a slower one).

## Build and invalidation

- Build on demand at the first covering query whose scan order matches the
  sidecar (today: `SecondaryIndexRange(key)`), from a full shard scan, and stamp
  it with the shard write version (`global_version`).
- A write bumps `global_version`, so the next covering query sees a stale stamp
  and rebuilds once. That is a *correctness-preserving* fallback, not a cache you
  can read stale data from.
- Incremental maintenance (insert/delete by key) is **out of scope for the first
  slice**: `sorted_keys` already pays that maintenance on the write path, and
  #329 explicitly forbids adding write-path cost. Rebuild-on-version-change is
  the cheap correct starting point.
- Reopen starts with an empty sidecar unless the snapshot carries it (below).

## Snapshot integration (why this is also the #354 fix)

The index snapshot gains one more section kind (`SNAP_SEC_COLUMNS`). Because a
column is a dense array of scalars, it serializes as:

- `key_len: u32`, then `keys.len` doc ids (length-prefixed UTF-8),
- per field: tag, count, then a contiguous value buffer.

That is **bulk-decodable**: `memcpy` + pointer fixups instead of nested
`HashMap` + per-entry `BTreeMap` inserts. It is the same shape that makes A's
parallel import cheap, and it is why C and #354 belong together: adding columns
to the snapshot should *reduce* reopen time further, not increase it.

The reader keeps the existing single-blob and framed fallbacks, so an old store
without `SNAP_SEC_COLUMNS` simply has no sidecar and uses the pointer path.

## Gates

- `full_scan` standard lane: from ~1.8 ms to **<= 0.8 ms** (2x SQLite), without
  changing the lane shape, filter, projection, index set, or durability.
- No `point_read`/`write`/`index_build` regression beyond noise; in particular
  no new write-path work on the hot path (sidecar is built on read, not write).
- `17/17` checksums on the harness; cold and warm reported separately.
- Reopen median does not regress from the ~90-96 ms A achieved; target lower if
  the column snapshot is used.
- Full suite + `cargo clippy --all-targets` zero warnings.
- Explicitly rejected designs are not reintroduced: no per-pointer sidecar, no
  per-candidate lock, no block bloom, no new index on the filtered field.

## Open decisions for the owner

1. **Field set**: all scalar top-level fields, or only fields the query actually
   projects? All-scalar is simpler and helps every projected lane; per-projection
   is smaller but needs a planner hint. Recommendation: all scalar fields of the
   collection (bounded by a cap, e.g. 64 fields).
2. **Opt-in flag**: `HakoConfig.columnar_sidecar: bool` (default **false**), so
   there is no release-visible change until the numbers are proven. The flag is
   cheap to add later; it is not a document-format bump.
3. **Maintenance model**: rebuild-on-version-change (recommended first slice) vs
   incremental insert/delete (later, only if the write path is proven free).
4. **Snapshot version**: add the section kind and keep both old readers working;
   a store without the section just has no sidecar.

## What is explicitly out of scope

- No new document format version and no field-id/schema registry.
- No index on the filtered field, no harness lane changes, no durability change.
- No `QueryPlan` struct change and no public API/FFI change.
- No incremental write-path maintenance in the first slice.

use crate::document::value::Value;
use crate::index::composite::key_encoder::OrderKey;
use crate::index::index_key::IndexKey;
use crate::index::vector::Metric;
use std::ops::Bound;

use super::filter::{Filter, Operator};
use super::order::OrderBy;
use super::query::ElemMatch;

type OverlayRead = dyn Fn(&str) -> Option<Vec<String>> + Send + Sync;

/// #788: the pending-op overlay: reads the doc ids touched by a collection's
/// queued index ops. The closure reads the engine's live queue, so callers
/// that hold the storage read lock see a queue consistent with the storage
/// rows (writes enqueue inside the shard write lock).
#[derive(Clone)]
pub struct IndexOverlay {
    read: std::sync::Arc<OverlayRead>,
}

impl std::fmt::Debug for IndexOverlay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("IndexOverlay")
    }
}

impl IndexOverlay {
    pub fn new(
        read: impl Fn(&str) -> Option<Vec<String>> + Send + Sync + 'static,
    ) -> Self {
        Self {
            read: std::sync::Arc::new(read),
        }
    }

    /// The sorted, deduplicated ids a collection's queued ops touch. `None`
    /// when no op is queued (or the queue cannot be read).
    pub fn ids(&self, collection: &str) -> Option<Vec<String>> {
        (self.read)(collection)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ScanType {
    FullCollection,
    /// Direct slice over the storage engine's sorted_keys vec. Used when the
    /// planner can determine that the query's natural key order matches the
    /// requested order (or no order is requested) — i.e. the executor would
    /// otherwise materialise the entire index and skip N entries by hand.
    /// `start_key` is the inclusive start; combined with the plan's
    /// `offset` and `limit` to derive the actual slice.
    SortedKeys {
        start_key: Option<String>,
        /// true = `start_after` (exclusive bound), false = `start_at`
        /// (inclusive) or no bound. Meaningful whenever `start_key` is
        /// Some, in either direction.
        start_exclusive: bool,
        /// true = descending walk (highest key first). Carries the same
        /// optional upper `start_key` bound as the ascending path; `None`
        /// means from the top.
        reverse: bool,
    },
    CompositeIndex {
        index_id: u32,
        fields: Vec<String>,
        values: Vec<Value>,
        reverse: bool,
    },
    #[allow(clippy::type_complexity)]
    CompositeIndexRange {
        index_id: u32,
        ranges: Vec<(Bound<OrderKey>, Bound<OrderKey>)>,
        reverse: bool,
    },
    SecondaryIndexRange {
        field: String,
        start: Bound<IndexKey>,
        end: Bound<IndexKey>,
        reverse: bool,
    },
    SecondaryIndex {
        field: String,
        value: IndexKey,
    },
    UnionIndex {
        scans: Vec<ScanType>,
    },
    InvertedIndex {
        field: String,
        query: String,
        prefix: bool,
    },
    /// Exact KNN (P0 brute-force; P1 swaps the scan internals for HNSW).
    /// `query` is the raw LE-f32 Binary (mirrors the filter value); the
    /// arm scores every doc and returns ids nearest-first. `metric` is
    /// fixed by the index definition at plan time. `extra` carries the
    /// plan's remaining (non-Near) filters — the arm verifies them
    /// itself (the plan is marked satisfied, and `execute_single_scan`
    /// takes no filter list, so they must ride the scan).
    VectorKnn {
        field: String,
        query: Vec<u8>,
        metric: Metric,
        extra: Vec<Filter>,
    },
    /// Graph BFS from one anchor (issue #53). `start_col`/`start_id`
    /// ride the marker filter's field/value; `spec` carries direction,
    /// edge field, depth, limit. `extra` like VectorKnn (verified by the
    /// executor itself). Hits are filtered to the queried collection —
    /// traversal crosses collections internally, results don't (the
    /// pipeline's rows are single-collection; cross-collection hits ride
    /// the `find_paths` engine API instead).
    Traverse {
        start_col: String,
        start_id: String,
        // Boxed: TraverseSpec carries several (String, Value) predicate
        // fields — inline would dominate the enum's smaller variants.
        spec: Box<crate::index::traverse::TraverseSpec>,
        extra: Vec<Filter>,
    },
    // UPDATED: CursorIndex now defines a strict range
    CursorIndex {
        start: Bound<OrderKey>,
        end: Bound<OrderKey>,
        index_id: u32,
        reverse: bool,
    },
}

/// #578: the scan kinds the fused residual lane can drive (the executor's
/// `residual_scan_supported`).
///
/// A plan over one of these may carry a **candidate budget** only when every
/// candidate the scan yields is a match: a residual matcher (a filter the
/// index cannot answer) makes the scan yield candidates, so the budget would
/// cut the page over the candidates - a short page (#554's bug class) - and
/// the fused lane would decline the plan (the executor's veto).
pub(crate) fn residual_capable_scan(scan: &ScanType) -> bool {
    matches!(
        scan,
        ScanType::FullCollection
            | ScanType::SortedKeys { .. }
            | ScanType::SecondaryIndex { .. }
            | ScanType::SecondaryIndexRange { .. }
            | ScanType::CompositeIndex { .. }
            | ScanType::CompositeIndexRange { .. }
    )
}

#[derive(Debug, Clone)]
pub struct QueryPlan {
    pub collection: String,
    pub scan: ScanType,
    pub filters: Vec<Filter>,
    pub or_groups: Vec<Vec<crate::query::filter::Filter>>, // <--- ADD THIS
    /// The **negated** groups (issue #503): each group is evaluated with
    /// its own logic and then negated. They are matcher passes - no index
    /// can answer them, so a plan with not groups is always residual.
    pub not_groups: Vec<crate::query::filter::FilterGroup>,
    /// hakodb#71 F3 — elemMatch clauses riding the plan. Non-empty
    /// plans always decode (the clauses are matcher passes), so
    /// `make_plan` forces `filters_satisfied_by_index` false and the
    /// raw/walk gate refuses them.
    pub elem_match: Vec<ElemMatch>,
    pub order_by: Vec<OrderBy>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    pub projection: Vec<String>,
    /// The **distinct** fields (issue #675): the de-dup keys. Empty = no
    /// de-dup. The plan carries them so the plan-cache key can tell a
    /// distinct query from a plain one (the #522 lesson) - and so the
    /// engine's query funnel knows which keys to de-dup on.
    pub distinct: Vec<String>,
    pub scan_limit: Option<usize>,
    pub order_by_satisfied: bool,
    pub filters_satisfied_by_index: bool,
    /// ponytail: mirrors `Query::defer_blobs` — part of the plan (and the
    /// plan-cache key) because it changes what the executor returns.
    pub defer_blobs: bool,
    /// ponytail: mirrors `Query::raw` — the executor's raw path reads this,
    /// and it keys the plan cache (a raw query must never reuse a decoded
    /// plan's output shape or vice versa).
    pub raw: bool,
    /// True when the query carries cursor bounds. Unsatisfied-order scans
    /// cannot apply them natively (the driver post-filters), so the TopN
    /// lane refuses such plans and they keep the legacy full path.
    pub has_cursor_bounds: bool,
    /// #482: the cursor window THIS scan does not carry natively. The
    /// executor applies it after the sort and before the offset/limit.
    /// The index paths that bake the bounds into their walk (`SortedKeys`,
    /// `SecondaryIndexRange`, `CompositeIndexRange`) leave it None - the
    /// window must not be applied twice.
    pub cursor_window: Option<crate::query::cursor::CursorWindow>,
    /// #703: the equality-class buckets for the plan's wide `In`/`NotIn`
    /// value lists, built once on the first matcher hit. The plan-cache key
    /// hashes the filter values, so every clone of a cached plan shares the
    /// same lists; `rebind_cached_plan` only rewrites range bounds.
    pub(crate) in_buckets: std::sync::Arc<
        std::sync::OnceLock<crate::query::filter::InBuckets>,
    >,
    /// #788: the doc ids touched by index ops still queued when the plan was
    /// built. While this is present the executor reads the index with the
    /// overlay: index candidates for touched ids are dropped and their
    /// current stored rows are folded in, through the full matcher and sort,
    /// so the plan stays usable instead of falling back to a sweep.
    pub index_overlay: Option<IndexOverlay>,
    /// #444: the per-collection counter of index updates still in flight
    /// (the handle, not the value - the scan reads it at scan time).
    ///
    /// A non-zero counter means an index update for this collection has not
    /// been applied yet, so the tree can still carry a row's PREVIOUS value:
    /// an index-backed scan must verify the row it returns. Zero (the
    /// common case) means the tree matches the documents, and the scan
    /// trusts it - the index is the whole point of the lane.
    pub index_pending: Option<std::sync::Arc<std::sync::atomic::AtomicUsize>>,
    /// #723: the requested index hint (None = no hint). `honored` tells
    /// whether the chosen scan actually rides that index; `required` means
    /// the engine must refuse the query when it is not honored.
    pub index_hint: Option<String>,
    pub index_hint_required: bool,
    pub index_hint_honored: bool,
}

impl ScanType {
    /// Human-readable scan kind for explain and metrics labels.
    pub fn describe(&self) -> String {
        match self {
            ScanType::FullCollection => "full_collection".into(),
            ScanType::SortedKeys { .. } => "sorted_keys".into(),
            ScanType::CompositeIndex { fields, .. } => {
                format!("composite_index({})", fields.join(","))
            }
            ScanType::CompositeIndexRange { index_id, .. } => {
                format!("composite_index_range({index_id})")
            }
            ScanType::SecondaryIndex { field, .. } => format!("secondary_index({field})"),
            ScanType::SecondaryIndexRange { field, .. } => {
                format!("secondary_index_range({field})")
            }
            ScanType::UnionIndex { scans } => {
                let parts: Vec<String> = scans.iter().map(|s| s.describe()).collect();
                format!("union({})", parts.join("|"))
            }
            ScanType::InvertedIndex { field, .. } => format!("inverted_index({field})"),
            ScanType::VectorKnn { field, .. } => format!("vector_knn({field})"),
            ScanType::Traverse { .. } => "traverse".into(),
            ScanType::CursorIndex { index_id, .. } => format!("cursor_index({index_id})"),
        }
    }

    /// #723: does this scan ride the named index? A secondary hint names
    /// its field; a composite hint names its fields joined with `,`.
    pub fn uses_hint(
        &self,
        indexes: &crate::index::manager::IndexManager,
        index_name: &str,
    ) -> bool {
        match self {
            ScanType::SecondaryIndex { field, .. } | ScanType::SecondaryIndexRange { field, .. } => {
                field == index_name
            }
            ScanType::CompositeIndex { index_id, .. }
            | ScanType::CompositeIndexRange { index_id, .. }
            | ScanType::CursorIndex { index_id, .. } => indexes
                .composite
                .get(*index_id)
                .is_some_and(|idx| {
                    let joined = idx
                        .definition
                        .fields
                        .iter()
                        .map(|f| f.field.as_str())
                        .collect::<Vec<_>>()
                        .join(",");
                    joined == index_name
                }),
            ScanType::UnionIndex { scans } => scans
                .iter()
                .all(|s| s.uses_hint(indexes, index_name)),
            _ => false,
        }
    }

    /// The index a scan rides, or None for plain collection/key walks.
    /// This is the label the per-index hit counters use.
    pub fn index_label(&self) -> Option<String> {
        match self {
            ScanType::FullCollection | ScanType::SortedKeys { .. } | ScanType::Traverse { .. } => {
                None
            }
            other => Some(other.describe()),
        }
    }
}

impl QueryPlan {
    /// #703: the compiled equality-class buckets for the plan's `In`/`NotIn`
    /// value lists. Built once per plan on the first matcher hit; queries
    /// without a matcher pass (index-satisfied scans) never pay for them.
    #[inline]
    pub(crate) fn in_buckets(&self) -> &crate::query::filter::InBuckets {
        self.in_buckets
            .get_or_init(|| crate::query::filter::InBuckets::build(self))
    }

    /// hakodb#71 F6 / hakodb#22 - index-only (covering) projection. The
    /// projected values must be known from the plan itself; the executor
    /// can then answer without reading a single document.
    ///
    /// Supported shapes:
    /// - composite point lookup whose prefix covers the projection;
    /// - secondary equality where the projection is the indexed field;
    /// - `id` alone on an index-backed scan (the row id is the output key).
    ///
    /// Fail-closed by construction: anything not provably covered returns
    /// None and the normal decode path runs.
    pub fn covering_projection(&self) -> Option<Vec<(String, Value)>> {
        if !self.filters_satisfied_by_index
            || !self.order_by_satisfied
            || self.has_cursor_bounds
            || self.raw
            || self.projection.is_empty()
            || !self.elem_match.is_empty()
            || !self.not_groups.is_empty()
            // #675: a distinct plan answers from the index bytes that carry
            // only the projected pairs - the de-dup keys on the row's own
            // values, so the covering path declines the plan (fail-closed).
            || !self.distinct.is_empty()
        {
            return None;
        }
        let mut out = Vec::with_capacity(self.projection.len());
        for path in &self.projection {
            if path == "id" {
                // The executor already carries the row id; projection APIs
                // return it outside the field list.
                self.scan.index_label()?;
                continue;
            }
            if path.contains('.') {
                // Nested rebuild from an index prefix is a later step; the
                // decode path handles it correctly today.
                return None;
            }
            let value = match &self.scan {
                ScanType::CompositeIndex { fields, values, .. } => {
                    let pos = fields.iter().position(|f| f == path)?;
                    values.get(pos)?.clone()
                }
                ScanType::SecondaryIndex { field, .. } => {
                    // The planner only marks a secondary scan satisfied for
                    // a single equality filter on this field.
                    if field != path {
                        return None;
                    }
                    let mut filters = self
                        .filters
                        .iter()
                        .filter(|f| f.field == *field && f.op == Operator::Eq);
                    let filter = filters.next()?;
                    if filters.next().is_some() {
                        return None;
                    }
                    filter.value.clone()
                }
                _ => return None,
            };
            out.push((path.clone(), value));
        }
        Some(out)
    }
}

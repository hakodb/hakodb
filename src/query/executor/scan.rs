//! One candidate stream and one rule set shared by every scan path (#789).
//!
//! Every scan source yields [`Candidate`] rows in scan order. A candidate
//! carries the document id, the pointer when the source already has it, and
//! the index key bytes when the source is a key range; the bytes are resolved
//! through [`Candidate::resolve`] so liveness/tombstone handling is written
//! once. On top of the stream live the shared filter rule ([`Matcher`]) and
//! the shared page rules ([`page_offset`], [`finish_ordered_rows`]).

use std::ops::Bound;
use std::sync::Arc;

use crate::document::hako_doc::{DocView, HakoDoc, HakoDocView};
use crate::document::value::Value;
use crate::error::Result;
use crate::index::manager::IndexManager;
use crate::query::order::OrderBy;
use crate::query::plan::{QueryPlan, ScanType};
use crate::storage::engine::{Pointer, StorageEngine};

/// One candidate in scan order. `ptr` is `Some` when the source already has
/// the primary pointer; `None` means the consumer resolves it when it reads
/// the bytes (the parallel residual lanes move that lookup to their workers,
/// #399 P2c). `key` carries the index key bytes for range scans so the
/// covering read can build a row from them.
#[derive(Clone, Copy)]
pub(crate) struct Candidate<'a> {
    pub(crate) id: &'a str,
    pub(crate) ptr: Option<&'a Pointer>,
}

impl<'a> Candidate<'a> {
    /// The candidate's live primary pointer: the pointer the source handed
    /// over, or the primary-index lookup for the id-only sources. Missing and
    /// tombstoned entries are dropped here - the one liveness rule.
    #[inline]
    pub(crate) fn resolve_ptr<'s>(
        &'s self,
        storage: &'s StorageEngine,
    ) -> Option<&'s Pointer> {
        let ptr = match self.ptr {
            Some(ptr) => ptr,
            None => storage.index.get(self.id)?,
        };
        if matches!(ptr, Pointer::Deleted { .. }) {
            None
        } else {
            Some(ptr)
        }
    }

    /// Pointer lookup for byte resolution: `read_pointer_shared` answers
    /// `None` for a tombstone itself, so the hot residual path pays no extra
    /// liveness branch here.
    #[inline(always)]
    fn raw_ptr<'s>(&'s self, storage: &'s StorageEngine) -> Option<&'s Pointer> {
        match self.ptr {
            Some(ptr) => Some(ptr),
            None => storage.index.get(self.id),
        }
    }

    /// Read the bytes behind a pointer through the one shared-read rule.
    #[inline(always)]
    pub(crate) fn bytes_of(
        storage: &StorageEngine,
        ptr: &Pointer,
    ) -> Result<Option<Arc<Vec<u8>>>> {
        storage.read_pointer_shared(ptr)
    }

    /// The candidate's bytes through the raw pointer rule (tombs handled by
    /// the shared read); unreadable rows drop.
    #[inline(always)]
    pub(crate) fn bytes(&self, storage: &StorageEngine) -> Option<Arc<Vec<u8>>> {
        let ptr = self.raw_ptr(storage)?;
        Self::bytes_of(storage, ptr).ok().flatten()
    }

    /// The candidate's bytes as a borrowed slice when the pointer already
    /// holds them (`Inlined` / `BlobPendingData`), else one owned read with
    /// no `Arc` wrapping (#803): the hot residual match path needs no shared
    /// ownership per candidate.
    #[inline(always)]
    pub(crate) fn borrowed_bytes<'s>(
        &'s self,
        storage: &'s StorageEngine,
    ) -> Option<std::borrow::Cow<'s, [u8]>> {
        use std::borrow::Cow;
        let ptr = self.raw_ptr(storage)?;
        match ptr {
            Pointer::Inlined(shared) => Some(Cow::Borrowed(shared.as_slice())),
            Pointer::BlobPendingData { data, .. } => Some(Cow::Borrowed(data.as_slice())),
            other => storage
                .read_pointer_internal(other, true)
                .ok()
                .flatten()
                .map(Cow::Owned),
        }
    }
}

/// The scan window passed into the candidate stream. The offset/limit rules
/// are the same on every scan kind; only the pushdown placement differs by
/// arm (a range posting skips before the storage lookup, a composite range
/// skips over verified rows, the id slice bakes the offset into its bounds).
#[derive(Clone, Copy)]
pub(crate) struct ScanPass {
    pub(crate) limit: Option<usize>,
    pub(crate) offset: Option<usize>,
    pub(crate) apply_offset: bool,
    /// Offset baked into the SortedKeys slice (`Some(plan.offset)` only when
    /// every scanned row is a match).
    pub(crate) sorted_offset: Option<usize>,
    /// Resolve pointers and apply liveness/live-check during the walk (the
    /// materialising collector). Streaming lanes leave this false so the
    /// primary lookup stays in the worker (#399 P2c).
    pub(crate) resolve: bool,
}

impl ScanPass {
    /// The unbounded streaming pass used by the fused residual lanes, raw
    /// residual egress and the streaming TopN lane.
    pub(crate) fn stream() -> Self {
        Self {
            limit: None,
            offset: None,
            apply_offset: false,
            sorted_offset: None,
            resolve: false,
        }
    }

    /// The materialising pass used by `execute_single_scan_raw`.
    pub(crate) fn collect(
        plan: &QueryPlan,
        limit: Option<usize>,
        offset: Option<usize>,
        apply_offset: bool,
    ) -> Self {
        Self {
            limit,
            offset,
            apply_offset,
            sorted_offset: if scan_rows_are_matches(plan) {
                offset
            } else {
                None
            },
            resolve: true,
        }
    }

    /// The SortedKeys walk pass: the offset is baked into the sorted slice.
    pub(crate) fn walk(plan: &QueryPlan) -> Self {
        Self {
            limit: plan.limit,
            offset: plan.offset,
            apply_offset: false,
            sorted_offset: plan.offset,
            resolve: false,
        }
    }

    pub(crate) fn skip_in_scan(&self) -> usize {
        if self.apply_offset {
            self.offset.unwrap_or(0)
        } else {
            0
        }
    }

    pub(crate) fn max_ids(&self) -> usize {
        self.limit
            .map(|l| {
                if self.apply_offset {
                    l.saturating_sub(self.skip_in_scan())
                } else {
                    l
                }
            })
            .unwrap_or(usize::MAX)
    }
}

/// True when **every row the scan yields is a match**: the index answered
/// every predicate and no matcher pass rides the plan.
pub(crate) fn scan_rows_are_matches(plan: &QueryPlan) -> bool {
    plan.filters_satisfied_by_index
        && plan.or_groups.is_empty()
        && plan.elem_match.is_empty()
        && plan.not_groups.is_empty()
}

/// #444: true when an index update for the plan's collection is still in
/// flight. The tree can then still carry a row's PREVIOUS value.
pub(crate) fn index_update_in_flight(plan: &QueryPlan) -> bool {
    plan.index_pending
        .as_ref()
        .is_some_and(|p| p.load(std::sync::atomic::Ordering::Acquire) != 0)
}

/// The live re-check of an index scan that cannot trust the tree (#444).
pub(crate) struct LiveCheck<'a> {
    plan: &'a QueryPlan,
    matcher: std::cell::OnceCell<Option<crate::query::match_key::MatchKeys>>,
    storage: &'a StorageEngine,
    pending: &'a std::sync::atomic::AtomicUsize,
}

impl<'a> LiveCheck<'a> {
    pub(crate) fn new(plan: &'a QueryPlan, storage: &'a StorageEngine) -> Option<Self> {
        if !plan.filters_satisfied_by_index || plan.filters.is_empty() {
            return None;
        }
        let pending = plan.index_pending.as_ref()?;
        Some(LiveCheck {
            plan,
            matcher: std::cell::OnceCell::new(),
            storage,
            pending,
        })
    }

    pub(crate) fn accepts(&self, doc_id: &str, ptr: &Pointer) -> bool {
        if self.pending.load(std::sync::atomic::Ordering::Acquire) == 0 {
            return true;
        }
        let keys = self
            .matcher
            .get_or_init(|| crate::query::match_key::MatchKeys::compile_fast_eq(&self.plan.filters));
        let Ok(Some(bytes)) = self.storage.read_pointer_shared(ptr) else {
            return false;
        };
        match keys {
            Some(keys) => crate::query::executor::worker::matches_filters_view_cached(
                doc_id,
                &bytes,
                self.plan,
                keys,
                false,
                &mut crate::query::executor::worker::BlobCtx::new(self.storage.blob_manager.as_ref()),
            ),
            None => crate::query::executor::worker::matches_filters_view(
                doc_id,
                &bytes,
                self.plan,
                &mut crate::query::executor::worker::BlobCtx::new(self.storage.blob_manager.as_ref()),
            ),
        }
    }
}

/// Resolve one candidate for the materialising walk: primary lookup when the
/// source only knows the id, tombstone skip and the #444 live re-check.
fn resolve_live<'a>(
    storage: &'a StorageEngine,
    live: Option<&LiveCheck<'a>>,
    id: &str,
    ptr: Option<&'a Pointer>,
) -> Option<&'a Pointer> {
    let ptr = match ptr {
        Some(ptr) => ptr,
        None => storage.index.get(id)?,
    };
    if matches!(ptr, Pointer::Deleted { .. }) {
        return None;
    }
    if let Some(check) = live {
        if !check.accepts(id, ptr) {
            return None;
        }
    }
    Some(ptr)
}

/// Inverted bounds guard (#472/#473): the range matches no row.
pub(crate) fn range_is_empty<T: Ord>(
    start: &Bound<T>,
    end: &Bound<T>,
) -> bool {
    let (Bound::Included(s) | Bound::Excluded(s), Bound::Included(e) | Bound::Excluded(e)) =
        (start, end)
    else {
        return false;
    };
    match s.cmp(e) {
        std::cmp::Ordering::Greater => true,
        std::cmp::Ordering::Equal => matches!(
            (start, end),
            (Bound::Included(_), Bound::Excluded(_))
        ),
        std::cmp::Ordering::Less => false,
    }
}

/// The single candidate stream over the borrowed-storage scan arms.
///
/// Yields rows in the exact scan order of the arm, in either direction, with
/// the arm's offset/limit pushdown. The streaming pass leaves pointer
/// resolution to the consumer; the materialising pass resolves/live-checks
/// here. Union/vector/FTS remain materialising-only (their results are owned
/// vectors) and Traverse keeps its loud error in the collector.
pub(crate) fn visit_candidates<'a, F>(
    storage: &'a StorageEngine,
    indexes: &'a IndexManager,
    plan: &'a QueryPlan,
    scan: &'a ScanType,
    pass: ScanPass,
    visit: &mut F,
) -> Result<bool>
where
    F: FnMut(Candidate<'a>, Option<&'a [u8]>, Option<&'a Arc<str>>) -> Result<bool>,
{
    let collection = plan.collection.as_str();
    let max_ids = pass.max_ids();
    let skip_in_scan = pass.skip_in_scan();
    let live = if pass.resolve {
        LiveCheck::new(plan, storage)
    } else {
        None
    };
    let mut emitted = 0usize;
    let mut skipped = 0usize;

    match scan {
        ScanType::FullCollection => {
            if !pass.resolve && max_ids == usize::MAX {
                for (key, ptr) in storage.index.iter() {
                    if matches!(ptr, Pointer::Deleted { .. }) {
                        continue;
                    }
                    if !visit(Candidate { id: key.as_str(), ptr: Some(ptr) }, None, None)? {
                        return Ok(false);
                    }
                }
                return Ok(true);
            }
            for (key, ptr) in storage.index.iter() {
                if emitted >= max_ids {
                    return Ok(false);
                }
                if matches!(ptr, Pointer::Deleted { .. }) {
                    continue;
                }
                emitted += 1;
                if !visit(Candidate { id: key.as_str(), ptr: Some(ptr) }, None, None)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        ScanType::SortedKeys {
            start_key,
            start_exclusive,
            reverse,
        } => {
            let (start, end) = sorted_walk_bounds(
                storage,
                start_key.as_deref(),
                *start_exclusive,
                pass.sorted_offset,
                pass.limit,
                *reverse,
            );
            if !pass.resolve && max_ids == usize::MAX && pass.sorted_offset.is_none() && pass.limit.is_none() {
                if *reverse {
                    for key in storage.sorted_keys[start..end].iter().rev() {
                        let Some(ptr) = storage.index.get(key) else { continue };
                        if matches!(ptr, Pointer::Deleted { .. }) {
                            continue;
                        }
                        if !visit(Candidate { id: key.as_str(), ptr: Some(ptr) }, None, None)? {
                            return Ok(false);
                        }
                    }
                } else {
                    for key in &storage.sorted_keys[start..end] {
                        let Some(ptr) = storage.index.get(key) else { continue };
                        if matches!(ptr, Pointer::Deleted { .. }) {
                            continue;
                        }
                        if !visit(Candidate { id: key.as_str(), ptr: Some(ptr) }, None, None)? {
                            return Ok(false);
                        }
                    }
                }
                return Ok(true);
            }
            if *reverse {
                for key in storage.sorted_keys[start..end].iter().rev() {
                    if emitted >= max_ids {
                        return Ok(false);
                    }
                    let Some(ptr) = storage.index.get(key) else { continue };
                    if matches!(ptr, Pointer::Deleted { .. }) {
                        continue;
                    }
                    emitted += 1;
                    if !visit(Candidate { id: key.as_str(), ptr: Some(ptr) }, None, None)? {
                        return Ok(false);
                    }
                }
            } else {
                for key in &storage.sorted_keys[start..end] {
                    if emitted >= max_ids {
                        return Ok(false);
                    }
                    let Some(ptr) = storage.index.get(key) else { continue };
                    if matches!(ptr, Pointer::Deleted { .. }) {
                        continue;
                    }
                    emitted += 1;
                    if !visit(Candidate { id: key.as_str(), ptr: Some(ptr) }, None, None)? {
                        return Ok(false);
                    }
                }
            }
            Ok(true)
        }
        ScanType::SecondaryIndex { field, value } => {
            let Some(index) = indexes
                .secondary
                .get(collection)
                .and_then(|m| m.get(field))
            else {
                return Ok(true);
            };
            let Some(doc_ids) = index.get_map().get(value) else {
                return Ok(true);
            };
            for doc_id in doc_ids {
                let id = doc_id.as_ref();
                if pass.resolve {
                    if emitted >= max_ids {
                        return Ok(false);
                    }
                    let Some(ptr) = resolve_live(storage, live.as_ref(), id, None) else {
                        continue;
                    };
                    emitted += 1;
                    if !visit(Candidate { id, ptr: Some(ptr) }, None, Some(doc_id))? {
                        return Ok(false);
                    }
                } else if !visit(Candidate { id, ptr: None }, None, Some(doc_id))? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        ScanType::SecondaryIndexRange {
            field,
            start,
            end,
            reverse,
        } => {
            let Some(index) = indexes
                .secondary
                .get(collection)
                .and_then(|m| m.get(field))
            else {
                return Ok(true);
            };
            if range_is_empty(start, end) {
                return Ok(true);
            }
            if !pass.resolve && skip_in_scan == 0 {
                let slices = index.get_map().range_slices((start.clone(), end.clone()));
                if *reverse {
                    'stream: for chunk in slices.rev() {
                        for (key, ids) in chunk.iter().rev() {
                            for doc_id in ids.iter().rev() {
                                if !visit(Candidate { id: doc_id.as_ref(), ptr: None }, Some(key.as_bytes()), Some(doc_id))? {
                                    break 'stream;
                                }
                            }
                        }
                    }
                } else {
                    'stream: for chunk in slices {
                        for (key, ids) in chunk {
                            for doc_id in ids.iter() {
                                if !visit(Candidate { id: doc_id.as_ref(), ptr: None }, Some(key.as_bytes()), Some(doc_id))? {
                                    break 'stream;
                                }
                            }
                        }
                    }
                }
                return Ok(true);
            }
            // Collect the per-posting walk in one closure so the direction
            // arms share the same offset/budget/liveness rule. The OFFSET
            // skip is handled per posting bucket beforehand (#803): a whole
            // bucket inside the skipped prefix costs one length check, not a
            // per-posting branch/closure call, and it stays ahead of the
            // storage lookup.
            let mut push = |key: &'a crate::index::index_key::IndexKey,
                            doc_id: &'a Arc<str>|
             -> Result<bool> {
                let id = doc_id.as_ref();
                if pass.resolve {
                    if emitted >= max_ids {
                        return Ok(false);
                    }
                    let Some(ptr) = resolve_live(storage, live.as_ref(), id, None) else {
                        return Ok(true);
                    };
                    emitted += 1;
                    visit(Candidate { id, ptr: Some(ptr) }, Some(key.as_bytes()), Some(doc_id))
                } else {
                    visit(Candidate { id, ptr: None }, Some(key.as_bytes()), Some(doc_id))
                }
            };
            if *reverse {
                let slices = index.get_map().range_slices((start.clone(), end.clone()));
                'scan: for chunk in slices.rev() {
                    for (key, ids) in chunk.iter().rev() {
                        let n = ids.len();
                        let rem = if skipped < skip_in_scan {
                            let rem = (skip_in_scan - skipped).min(n);
                            skipped += rem;
                            rem
                        } else {
                            0
                        };
                        for doc_id in ids[..n - rem].iter().rev() {
                            if !push(key, doc_id)? {
                                break 'scan;
                            }
                        }
                    }
                }
            } else {
                let slices = index.get_map().range_slices((start.clone(), end.clone()));
                'scan: for chunk in slices {
                    for (key, ids) in chunk {
                        let n = ids.len();
                        let rem = if skipped < skip_in_scan {
                            let rem = (skip_in_scan - skipped).min(n);
                            skipped += rem;
                            rem
                        } else {
                            0
                        };
                        for doc_id in ids[rem..].iter() {
                            if !push(key, doc_id)? {
                                break 'scan;
                            }
                        }
                    }
                }
            }
            Ok(true)
        }
        ScanType::CompositeIndex {
            index_id,
            values,
            reverse,
            ..
        } => {
            let Some(idx) = indexes.composite.get(*index_id) else {
                return Ok(true);
            };
            let range = crate::index::composite::range_builder::build_prefix_range(
                &idx.definition,
                values,
            );
            let iter = idx.tree.range((
                Bound::Included(range.start),
                Bound::Included(range.end),
            ));
            let mut push = |doc_id: &'a Arc<str>,
                            key: &'a crate::index::composite::key_encoder::CompositeKey|
             -> Result<bool> {
                let id = doc_id.as_ref();
                if pass.resolve {
                    if emitted >= max_ids {
                        return Ok(false);
                    }
                    let Some(ptr) = resolve_live(storage, live.as_ref(), id, None) else {
                        return Ok(true);
                    };
                    emitted += 1;
                    visit(Candidate { id, ptr: Some(ptr) }, Some(key.as_bytes()), Some(doc_id))
                } else {
                    if skipped < skip_in_scan {
                        skipped += 1;
                        return Ok(true);
                    }
                    visit(Candidate { id, ptr: None }, Some(key.as_bytes()), Some(doc_id))
                }
            };
            if *reverse {
                'scan: for (key, doc_id) in iter.rev() {
                    if !push(doc_id, key)? {
                        break 'scan;
                    }
                }
            } else {
                'scan: for (key, doc_id) in iter {
                    if !push(doc_id, key)? {
                        break 'scan;
                    }
                }
            }
            Ok(true)
        }
        ScanType::CompositeIndexRange {
            index_id,
            ranges,
            reverse,
        } => {
            let Some(idx) = indexes.composite.get(*index_id) else {
                return Ok(true);
            };
            if !pass.resolve && skip_in_scan == 0 {
                for (start_bound, end_bound) in ranges {
                    if range_is_empty(start_bound, end_bound) {
                        continue;
                    }
                    let iter = idx.tree.range((start_bound.clone(), end_bound.clone()));
                    if *reverse {
                        'stream: for (key, doc_id) in iter.rev() {
                            if !visit(Candidate { id: doc_id.as_ref(), ptr: None }, Some(key.as_bytes()), Some(doc_id))? {
                                break 'stream;
                            }
                        }
                    } else {
                        'stream: for (key, doc_id) in iter {
                            if !visit(Candidate { id: doc_id.as_ref(), ptr: None }, Some(key.as_bytes()), Some(doc_id))? {
                                break 'stream;
                            }
                        }
                    }
                }
                return Ok(true);
            }
            let mut push = |doc_id: &'a Arc<str>,
                            key: &'a crate::index::composite::key_encoder::CompositeKey|
             -> Result<bool> {
                let id = doc_id.as_ref();
                if pass.resolve {
                    if emitted >= max_ids {
                        return Ok(false);
                    }
                    let Some(ptr) = resolve_live(storage, live.as_ref(), id, None) else {
                        return Ok(true);
                    };
                    // The offset counts verified rows: a stale key must not
                    // eat one of the skipped slots.
                    if skipped < skip_in_scan {
                        skipped += 1;
                        return Ok(true);
                    }
                    emitted += 1;
                    visit(Candidate { id, ptr: Some(ptr) }, Some(key.as_bytes()), Some(doc_id))
                } else {
                    if skipped < skip_in_scan {
                        skipped += 1;
                        return Ok(true);
                    }
                    visit(Candidate { id, ptr: None }, Some(key.as_bytes()), Some(doc_id))
                }
            };
            for (start_bound, end_bound) in ranges {
                if range_is_empty(start_bound, end_bound) {
                    continue;
                }
                let iter = idx.tree.range((start_bound.clone(), end_bound.clone()));
                if *reverse {
                    'scan: for (key, doc_id) in iter.rev() {
                        if !push(doc_id, key)? {
                            break 'scan;
                        }
                    }
                } else {
                    'scan: for (key, doc_id) in iter {
                        if !push(doc_id, key)? {
                            break 'scan;
                        }
                    }
                }
            }
            Ok(true)
        }
        ScanType::CursorIndex {
            index_id,
            start,
            end,
            reverse,
        } => {
            let Some(idx) = indexes.composite.get(*index_id) else {
                return Ok(true);
            };
            let iter = idx.tree.range((start.clone(), end.clone()));
            let mut push = |doc_id: &'a Arc<str>| -> Result<bool> {
                let id = doc_id.as_ref();
                if pass.resolve {
                    if emitted >= max_ids {
                        return Ok(false);
                    }
                    let Some(ptr) = resolve_live(storage, None, id, None) else {
                        return Ok(true);
                    };
                    emitted += 1;
                    visit(Candidate { id, ptr: Some(ptr) }, None, Some(doc_id))
                } else {
                    visit(Candidate { id, ptr: None }, None, Some(doc_id))
                }
            };
            if *reverse {
                'scan: for (_, doc_id) in iter.rev() {
                    if !push(doc_id)? {
                        break 'scan;
                    }
                }
            } else {
                'scan: for (_, doc_id) in iter {
                    if !push(doc_id)? {
                        break 'scan;
                    }
                }
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Bounds for a SortedKeys walk in either direction: binary-search the
/// optional anchor, apply the baked offset, take the limit downward.
fn sorted_walk_bounds(
    storage: &StorageEngine,
    start_key: Option<&str>,
    start_exclusive: bool,
    offset: Option<usize>,
    limit: Option<usize>,
    reverse: bool,
) -> (usize, usize) {
    if reverse {
        storage
            .sorted_key_range_reverse(start_key, start_exclusive, offset, limit)
            .unwrap_or((0, 0))
    } else {
        storage
            .sorted_key_range(start_key, start_exclusive, offset, limit)
            .unwrap_or((0, 0))
    }
}

/// The one predicate rule: decide a candidate against the plan. A scan that
/// the index answered (and whose tree is not stale) trusts every candidate;
/// otherwise the compiled byte keys or the generic matcher decide.
pub(crate) struct Matcher<'a> {
    plan: &'a QueryPlan,
    keys: Option<&'a crate::query::match_key::MatchKeys>,
    need_match: bool,
}

impl<'a> Matcher<'a> {
    pub(crate) fn new(
        plan: &'a QueryPlan,
        keys: Option<&'a crate::query::match_key::MatchKeys>,
    ) -> Self {
        let need_match = !plan.filters.is_empty()
            || !plan.or_groups.is_empty()
            || !plan.not_groups.is_empty()
            || !plan.elem_match.is_empty();
        Self {
            plan,
            keys,
            need_match,
        }
    }

    pub(crate) fn accepts(
        &self,
        id: &str,
        bytes: &[u8],
        strict_keys: bool,
        blob_ctx: &mut crate::query::executor::worker::BlobCtx<'_>,
    ) -> bool {
        if !self.need_match
            || (self.plan.filters_satisfied_by_index && !index_update_in_flight(self.plan))
        {
            return true;
        }
        self.accepts_untrusted_with(id, bytes, strict_keys, blob_ctx)
    }

    /// The untrusted residual lane decision: every predicate goes through the
    /// compiled keys or the generic matcher (the one matcher rule; no
    /// trust/stale branch on the per-candidate hot path).
    #[inline]
    pub(crate) fn accepts_untrusted_with(
        &self,
        id: &str,
        bytes: &[u8],
        strict_keys: bool,
        blob_ctx: &mut crate::query::executor::worker::BlobCtx<'_>,
    ) -> bool {
        match self.keys {
            Some(keys) => crate::query::executor::worker::matches_filters_view_cached(
                id, bytes, self.plan, keys, strict_keys, blob_ctx,
            ),
            None => crate::query::executor::worker::matches_filters_view(
                id, bytes, self.plan, blob_ctx,
            ),
        }
    }
}

/// The shared offset rule: `base` is the offset over matches when the scan
/// did not skip it; `push` is what a bounded range walk may skip natively;
/// `apply_later` is what remains for the page tail.
pub(crate) struct PageOffset {
    pub(crate) push: usize,
    pub(crate) apply_later: usize,
}

pub(crate) fn page_offset(plan: &QueryPlan) -> PageOffset {
    let base = if matches!(plan.scan, ScanType::SortedKeys { .. })
        && scan_rows_are_matches(plan)
    {
        0
    } else {
        plan.offset.unwrap_or(0)
    };
    let can_push = base > 0
        && (plan.order_by.is_empty() || plan.order_by_satisfied)
        && plan.filters_satisfied_by_index
        && plan.or_groups.is_empty()
        && plan.elem_match.is_empty()
        && plan.not_groups.is_empty()
        && !plan.has_cursor_bounds
        && matches!(
            plan.scan,
            ScanType::SecondaryIndexRange { .. } | ScanType::CompositeIndexRange { .. }
        );
    let push = if can_push { base } else { 0 };
    let apply_later = if push > 0 { 0 } else { base };
    PageOffset { push, apply_later }
}

/// The shared early-stop rule: the number of matches the page needs when the
/// scan has no pushed page and the output is in scan order.
pub(crate) fn early_stop_need(plan: &QueryPlan, can_push_offset: bool) -> Option<usize> {
    if plan.index_overlay.is_some() {
        return None;
    }
    if !(plan.order_by.is_empty() || plan.order_by_satisfied) || plan.has_cursor_bounds {
        return None;
    }
    let limit = plan.limit?;
    if can_push_offset {
        Some(limit)
    } else {
        Some(limit + plan.offset.unwrap_or(0))
    }
}

/// The shared ORDER BY key extraction over a row representation.
pub(crate) trait OrderRow {
    fn field(&self, name: &str) -> Option<&Value>;
    fn field_owned(&self, name: &str) -> Option<Value> {
        self.field(name).cloned()
    }
    fn time(&self) -> Option<i64> {
        None
    }
}

impl OrderRow for HakoDoc {
    fn field(&self, name: &str) -> Option<&Value> {
        self.get_path(name)
    }
    fn field_owned(&self, name: &str) -> Option<Value> {
        if name == "_time" {
            Some(Value::Int(self._time))
        } else {
            self.get_path(name).cloned()
        }
    }
    fn time(&self) -> Option<i64> {
        Some(self._time)
    }
}

impl OrderRow for crate::query::executor::executor::RowRef {
    fn field(&self, name: &str) -> Option<&Value> {
        self.doc().get_path(name)
    }
    fn field_owned(&self, name: &str) -> Option<Value> {
        if name == "_time" {
            Some(Value::Int(self.doc()._time))
        } else {
            self.doc().get_path(name).cloned()
        }
    }
    fn time(&self) -> Option<i64> {
        Some(self.doc()._time)
    }
}

/// The projected row: top-level fields with the projected nested shape.
impl OrderRow for Vec<(String, Value)> {
    fn field(&self, name: &str) -> Option<&Value> {
        projected_order_value(self, name)
    }
}

/// The raw row's framing view: ORDER BY values from the borrowed encoding.
impl OrderRow for DocView {
    fn field(&self, _name: &str) -> Option<&Value> {
        None
    }
    fn field_owned(&self, name: &str) -> Option<Value> {
        if name == "_time" {
            Some(Value::Int(self.time()))
        } else {
            self.get_path(name)
        }
    }
    fn time(&self) -> Option<i64> {
        Some(self.time())
    }
}

/// The ORDER BY value of a projected row (#467): the flat field, or the
/// nested value under a dotted path.
pub(crate) fn projected_order_value<'a>(
    fields: &'a [(String, Value)],
    path: &str,
) -> Option<&'a Value> {
    let (top, rest) = match path.split_once('.') {
        Some((top, rest)) => (top, Some(rest)),
        None => (path, None),
    };
    let value = fields.iter().find(|(k, _)| k.as_str() == top).map(|(_, v)| v)?;
    match rest {
        Some(rest) => crate::document::value::value_at_path(value, rest),
        None => Some(value),
    }
}

/// The shared ORDER BY comparator (dot/`_time`/blob rules).
pub(crate) fn cmp_ordered_rows<R: OrderRow>(
    id_a: &str,
    a: &R,
    id_b: &str,
    b: &R,
    orders: &[OrderBy],
    blobs: Option<&crate::storage::blob::BlobManager>,
) -> std::cmp::Ordering {
    for order in orders {
        let cmp = match order.field.as_str() {
            "id" => id_a.cmp(id_b),
            "_time" => match (a.time(), b.time()) {
                (Some(x), Some(y)) => x.cmp(&y),
                _ => crate::query::executor::worker::cmp_sort_keys(
                    a.field("_time"),
                    b.field("_time"),
                    blobs,
                ),
            },
            _ => crate::query::executor::worker::cmp_sort_keys(
                a.field(&order.field),
                b.field(&order.field),
                blobs,
            ),
        };
        if cmp != std::cmp::Ordering::Equal {
            return if order.ascending { cmp } else { cmp.reverse() };
        }
    }
    std::cmp::Ordering::Equal
}

fn window_value<R: OrderRow>(
    row: &R,
    id: &str,
    field: &str,
    blobs: Option<&crate::storage::blob::BlobManager>,
) -> Value {
    window_value_for(Some(row), id, field, blobs)
}

/// The shared cursor key extraction: `id`, `_time`, then dotted/flat ORDER BY
/// field with blob resolution; a missing view/row yields Null.
pub(crate) fn window_value_for<R: OrderRow>(
    row: Option<&R>,
    id: &str,
    field: &str,
    blobs: Option<&crate::storage::blob::BlobManager>,
) -> Value {
    match field {
        "id" => Value::String(id.to_string()),
        "_time" => match row.and_then(|r| r.time()) {
            Some(t) => Value::Int(t),
            None => crate::query::executor::worker::resolve_sort_key(
                row.and_then(|r| r.field_owned("_time")).unwrap_or(Value::Null),
                blobs,
            ),
        },
        f => crate::query::executor::worker::resolve_sort_key(
            row.and_then(|r| r.field_owned(f)).unwrap_or(Value::Null),
            blobs,
        ),
    }
}

/// Apply the plan's cursor window in the ORDER BY key space.
pub(crate) fn apply_cursor_window<R: OrderRow>(
    rows: &mut Vec<(String, R)>,
    plan: &QueryPlan,
    blobs: Option<&crate::storage::blob::BlobManager>,
) {
    if let Some(window) = &plan.cursor_window {
        window.apply(&plan.order_by, rows, |field, id, row| {
            window_value(row, id, field, blobs)
        });
    }
}

/// The raw lane's cursor window: one framing view per row, shared key rule.
pub(crate) fn apply_cursor_window_bytes(
    rows: &mut Vec<(String, Arc<Vec<u8>>)>,
    plan: &QueryPlan,
    blobs: Option<&crate::storage::blob::BlobManager>,
) {
    if let Some(window) = &plan.cursor_window {
        rows.retain(|(id, bytes)| {
            let view = DocView::new(bytes.clone());
            window.keeps(&plan.order_by, |field| {
                window_value_for(view.as_ref(), id, field, blobs)
            })
        });
    }
}

/// Sort by ORDER BY unless the scan already satisfied the order.
pub(crate) fn sort_rows_by_order<R: OrderRow>(
    rows: &mut [(String, R)],
    plan: &QueryPlan,
    blobs: Option<&crate::storage::blob::BlobManager>,
) {
    if !plan.order_by_satisfied && !plan.order_by.is_empty() {
        rows.sort_by(|(id_a, row_a), (id_b, row_b)| {
            cmp_ordered_rows(id_a, row_a, id_b, row_b, &plan.order_by, blobs)
        });
    }
}

/// Apply one offset/limit page to a materialised row vector.
pub(crate) fn slice_page<R>(
    rows: &mut Vec<(String, R)>,
    offset: usize,
    limit: Option<usize>,
) {
    if offset > 0 {
        let skip = offset.min(rows.len());
        rows.drain(..skip);
    }
    if let Some(limit) = limit {
        rows.truncate(limit);
    }
}

/// The shared ordered-page tail: cursor window, ORDER BY sort, offset/limit.
pub(crate) fn finish_ordered_rows<R: OrderRow>(
    rows: &mut Vec<(String, R)>,
    plan: &QueryPlan,
    blobs: Option<&crate::storage::blob::BlobManager>,
    offset_later: usize,
) {
    apply_cursor_window(rows, plan, blobs);
    sort_rows_by_order(rows, plan, blobs);
    slice_page(rows, offset_later, plan.limit);
}

/// The ORDER BY value of a row pulled from the framing view (TopN heap keys):
/// dotted paths descend maps, flat fields decode one value.
pub(crate) fn view_order_value(view: &HakoDocView, field: &str) -> Option<Value> {
    if field.contains('.') {
        view.get_path(field)
    } else {
        view.iter()
            .find(|(k, _, _)| *k == field)
            .and_then(|(_, tag, data)| crate::document::hako_doc::decode_value(tag, data))
    }
}

use crate::document::hako_doc::{HakoDoc, HakoDocView};
use crate::document::value::Value;
use super::task::QueryTask;
use crate::query::filter::Operator;
use std::cell::RefCell;

/// Reusable per-thread match buffers: and flags, OR flags, id lookup.
type MatchScratchSlot = MatchScratch;

thread_local! {
    /// Scratch buffer for encoding filter values during byte-compare matching.
    /// Reused across rows so the fast match pass allocates nothing.
    static ENC_SCRATCH: RefCell<Vec<u8>> = RefCell::new(Vec::with_capacity(256));
    /// Scratch per-row match flags. Reused across rows so filtering
    /// allocates nothing after warmup (~2 small Vecs per row otherwise,
    /// i.e. ~20k allocs per 10k-row scan).
    ///
    /// ponytail: the scratch is BORROWED in place instead of taken and
    /// parked back per row. The ping-pong copied three Vec headers in and
    /// out on every row (4.5% of the scan profile).
    static MATCH_SCRATCH: RefCell<MatchScratchSlot> =
        const { RefCell::new(MatchScratch::new()) };
}

/// Per-row match buffers borrowed from [`MATCH_SCRATCH`]. A nested call
/// (reentrant matcher) degrades to fresh Vecs instead of panicking — never
/// panics, never leaks correctness, at worst one throwaway allocation.
struct MatchScratch {
    and_matches: Vec<bool>,
    or_group_results: Vec<bool>,
    /// Filter name -> this document's id, resolved once per document.
    wanted_ids: Vec<Option<u64>>,
}

impl MatchScratch {
    const fn new() -> Self {
        Self { and_matches: Vec::new(), or_group_results: Vec::new(), wanted_ids: Vec::new() }
    }

    /// Run `f` with the per-thread scratch sized for `n_and`/`n_or` filters.
    /// Reuses the pooled buffers when the slot is free; a busy (reentrant)
    /// or torn-down slot falls back to fresh Vecs — correct either way.
    fn with<R>(n_and: usize, n_or: usize, f: impl FnOnce(&mut MatchScratch) -> R) -> R {
        let mut f = Some(f);
        let mut pooled = None;
        let _ = MATCH_SCRATCH.try_with(|slot| {
            let Ok(mut slot) = slot.try_borrow_mut() else { return };
            slot.and_matches.clear();
            slot.and_matches.resize(n_and, false);
            slot.or_group_results.clear();
            slot.or_group_results.resize(n_or, false);
            slot.wanted_ids.clear();
            slot.wanted_ids.resize(n_and, None);
            pooled = f.take().map(|f| f(&mut slot));
        });
        if let Some(r) = pooled {
            return r;
        }
        let mut fresh = MatchScratch::new();
        fresh.and_matches.resize(n_and, false);
        fresh.or_group_results.resize(n_or, false);
        fresh.wanted_ids.resize(n_and, None);
        match f {
            Some(f) => f(&mut fresh),
            None => unreachable!("matcher callback consumed twice"),
        }
    }
}

/// Value types with canonical byte encoding: same value <=> same bytes.
/// Float excluded (-0.0 == 0.0 but different bits); Map/Array excluded
/// (field order not canonical). Everything else memcmps exactly.
fn byte_safe(v: &Value) -> bool {
    !matches!(v, Value::Float(_) | Value::Map(_) | Value::Array(_))
}

pub fn run_task(task: QueryTask) -> Vec<(String, HakoDoc)> {
    let mut out = Vec::new();
    let storage_guard = task.storage.as_ref().unwrap().read().unwrap();
    let blob_manager = storage_guard.blob_manager.as_ref();

    let optimized_plan = prepare_optimized_plan(&task.plan);
    let proj_prefixes = crate::document::value::projection_prefixes(&task.plan.projection);

    for (id, pointer) in task.docs {
        // ponytail: same borrowed-Inlined fast path as execute() â€” decode
        // borrows the Arc-shared buffer, zero copy per row. Skeletons only;
        // blob inflation happens once below, concurrently (see execute()).
        match pointer {
            crate::storage::engine::Pointer::Inlined(shared) => {
                decode_row(id, &shared, &task.plan, &optimized_plan, &proj_prefixes, &mut out);
            }
            other => {
                // ponytail: shared read (see run_task above) â€” decode
                // borrows, no per-row clone.
                if let Ok(Some(bytes)) = storage_guard.read_pointer_shared(&other) {
                    decode_row(id, &bytes, &task.plan, &optimized_plan, &proj_prefixes, &mut out);
                }
            }
        }
    }

    // ponytail: parallel blob inflation (same shape as execute(): skip when
    // deferred or link-free). run_task already runs on worker threads;
    // rayon nests via work-stealing, no oversubscription deadlock.
    if !task.plan.defer_blobs {
        if let Some(bm) = blob_manager {
            if out.iter().any(|(_, doc)| doc_has_links(doc)) {
                use rayon::prelude::*;
                out.par_iter_mut().for_each(|(_, doc)| {
                    let _ = inflate_blobs(doc, bm);
                });
            }
        }
    }
    out
}

/// Shared decode+push helper for run_task's borrowed/owned sources.
/// Inflation is the caller's job (once, concurrently â€” see above).
fn decode_row(
    id: String,
    bytes: &[u8],
    plan: &crate::query::plan::QueryPlan,
    optimized_plan: &crate::query::plan::QueryPlan,
    prefixes: &[&str],
    out: &mut Vec<(String, HakoDoc)>,
) {
    // CRITICAL FIX: If index handled everything, bypass `unified_match_decode` completely.
    // Skeletons only â€” the caller inflates once, concurrently (see above).
    if !plan.projection.is_empty() {
        // issue #234: decode only projected/filter/order fields.
        if let Some(doc) = unified_match_projected_doc(&id, bytes, optimized_plan, prefixes) {
            out.push((id, doc));
        }
    } else if plan.filters_satisfied_by_index {
        if let Some(doc) = HakoDoc::decode(bytes) {
            out.push((id, doc));
        }
    } else {
        // Slower Path: Query contains filters that the index couldn't verify
        if let Some(doc) = unified_match_decode(&id, bytes, optimized_plan) {
            out.push((id, doc));
        }
    }
}

pub fn run_task_projected(task: QueryTask) -> Vec<(String, Vec<(String, Value)>)> {
    let mut out = Vec::new();
    let storage_guard = task.storage.as_ref().unwrap().read().unwrap();
    let blob_manager = storage_guard.blob_manager.clone();

    let optimized_plan = prepare_optimized_plan(&task.plan);

    for (id, pointer) in task.docs {
        if optimized_plan.filters_satisfied_by_index
            && optimized_plan.or_groups.is_empty()
            && optimized_plan.elem_match.is_empty()
        {
            if let Some(cached) = storage_guard.projected_sidecar_get(&id, &optimized_plan.projection) {
                out.push((id, cached));
                continue;
            }
        }
        // ponytail: shared read â€” the projected match borrows, no clone.
        if let Ok(Some(bytes)) = storage_guard.read_pointer_shared(&pointer) {
            // HIGH PERFORMANCE: Single-pass filtering and partial decoding.
            if let Some(fields) = unified_match_projected(&id, &bytes, &optimized_plan) {
                storage_guard.projected_sidecar_put(&id, &fields);
                out.push((id, fields));
            }
        }
    }

    // ponytail: parallel blob inflation over rows (same shape as run_task).
    // Link-free rows skip via one scan â€” no rayon dispatch when idle.
    if !task.plan.defer_blobs {
        if let Some(ref manager) = blob_manager {
            let has_links = out.iter().any(|(_, fields)| {
                fields.iter().any(|(_, v)| matches!(v, Value::BlobLink { .. }))
            });
            if has_links {
                use rayon::prelude::*;
                out.par_iter_mut().for_each(|(_, fields)| {
                    for (_, val) in fields.iter_mut() {
                        if let Value::BlobLink { offset, len } = *val {
                            *val = resolve_single_blob_in_worker(manager, offset, len);
                        }
                    }
                });
            }
        }
    }
    out
}

/// ponytail: fast BlobLink probe â€” lets callers skip the inflate pass
/// entirely for link-free rows (the common small-doc case) instead of
/// paying per-doc scan+Vec overhead inside `inflate_blobs`.
#[inline]
pub(crate) fn doc_has_links(doc: &HakoDoc) -> bool {
    doc.fields.iter().any(|(_, v)| matches!(v, Value::BlobLink { .. }))
}

/// Pre-converts numeric 'id' filters into strings to avoid allocations in the document loop.
pub(crate) fn prepare_optimized_plan(plan: &crate::query::plan::QueryPlan) -> crate::query::plan::QueryPlan {
    let mut p = plan.clone();
    let stringify_id = |f: &mut crate::query::filter::Filter| {
        if f.field == "id" {
            match f.value {
                Value::Int(i) => f.value = Value::String(i.to_string()),
                Value::Float(fv) => f.value = Value::String(fv.to_string()),
                _ => {}
            }
        }
    };

    for f in &mut p.filters { stringify_id(f); }
    for group in &mut p.or_groups {
        for f in group { stringify_id(f); }
    }
    p
}

/// Unified decoder for full documents. Combines filter checking with object construction.
///
/// ponytail: two-pass shape. When every undecided filter is a byte-comparable
/// Eq/Ne on a body field (no OR groups), pass 1 memcmps the row's encoded
/// bytes against the filter's encoding â€” zero allocation â€” and only rows
/// that match pay for pass 2 (full decode). Non-matching rows previously paid
/// a full decode (~15 allocs) just to be discarded.
/// Shared final verdict for both decoders: dotted clauses and elemMatch are
/// matcher passes, so they run only when the top-level verdict is not already
/// proven (refactor; identical logic, no extra allocation).
fn finish_match(
    view: &HakoDocView<'_>,
    plan: &crate::query::plan::QueryPlan,
    bufs: &mut MatchScratch,
    verified: bool,
) -> bool {
    let verified = verified || {
        apply_dotted_filters(view, plan, &mut bufs.and_matches, &mut bufs.or_group_results);
        validate_final_match(plan, &bufs.and_matches, &bufs.or_group_results)
    };
    verified && elem_match_pass(view, plan)
}

pub(crate) fn unified_match_decode(doc_id: &str, bytes: &[u8], plan: &crate::query::plan::QueryPlan) -> Option<HakoDoc> {
    MatchScratch::with(plan.filters.len(), plan.or_groups.len(), |match_bufs| {
        unified_match_decode_with(doc_id, bytes, plan, match_bufs)
    })
}

fn unified_match_decode_with(
    doc_id: &str,
    bytes: &[u8],
    plan: &crate::query::plan::QueryPlan,
    match_bufs: &mut MatchScratch,
) -> Option<HakoDoc> {
    let view = HakoDocView::new(bytes)?;

    // NOTE: fields are addressed as `match_bufs.and/or_...` (not
    // destructured) so call sites keep their `&mut Vec -> &mut [bool]`
    // coercions. (The name avoids the inner `scratch` used below.)

    // 1. Metadata check (id and _time)
    if !check_metadata_filters(doc_id, view._time, plan, &mut match_bufs.and_matches, &mut match_bufs.or_group_results) {
        return None; 
    }

    // PASS 0 (byte lane): an Eq-only predicate list is decided on the
    // encoded bytes, so a row that misses is rejected BEFORE the body is
    // decoded (the old path decoded every field of every candidate row).
    let mut verified = false;
    if byte_filter_lane(plan) {
        verified = byte_filter_verdict(&view, plan, match_bufs);
        if !verified {
            return None;
        }
    }

    // 2. Fast path eligibility: no ORs, every undecided filter an Eq on a
    // byte-encodable scalar. Ne stays OUT: a byte-miss means "different
    // bytes", but cross-type values (Int 7 vs String "7") compare EQUAL
    // semantically â€” trusting the miss would wrongly KEEP the row, and the
    // add-only match buffers cannot retract it. Ne always verifies below.
    let mut fast = plan.or_groups.is_empty();
    if fast {
        for (i, f) in plan.filters.iter().enumerate() {
            if match_bufs.and_matches[i] || f.field == "id" || f.field == "_time" { continue; }
            if !(matches!(f.op, Operator::Eq) && byte_safe(&f.value)) {
                fast = false;
                break;
            }
        }
    }

    // PASS 1 (fast only): match on encoded bytes â€” exact-type equality is
    // provably identical to the semantic compare (deterministic encoding),
    // so hits are final. Misses are NOT final: a cross-type value encodes
    // differently yet compares equal (the DHP `passw` hole: stored Int vs
    // String filter matched `>=` but `==` returned nothing). Undecided
    // filters fall through to the semantic compare in the body scan.
    if fast && !verified {
        ENC_SCRATCH.with(|scratch| {
            let mut enc = scratch.borrow_mut();
            for (key, tag, data) in view.iter_raw() {
                for (i, f) in plan.filters.iter().enumerate() {
                    if match_bufs.and_matches[i] || key != f.field.as_bytes() { continue; }
                    enc.clear();
                    HakoDoc::encode_value_to(&f.value, &mut enc);
                    let hit = enc.first().copied() == Some(tag) && &enc[1..] == data;
                    if hit && f.op == Operator::Eq {
                        match_bufs.and_matches[i] = true;
                    }
                }
            }
        });
        // Missing field => stays false => rejected, same as the old path.
        verified = validate_final_match(plan, &match_bufs.and_matches, &match_bufs.or_group_results);
        if !verified {
            apply_dotted_filters(&view, plan, &mut match_bufs.and_matches, &mut match_bufs.or_group_results);
            verified = validate_final_match(plan, &match_bufs.and_matches, &match_bufs.or_group_results);
        }
    }

    // 2/3. Body Field Scanning (Decodes every field for the final object).
    // Slow path reaches here directly; fast path only for proven winners.
    // Unverified fast queries re-verify the undecided filters semantically
    // here (decode is already paid for the object; apply_filter_logic only
    // ever ADDS matches, so byte-proven hits stay proven).
    let mut fields = Vec::with_capacity(view.field_count()); 
    for (key, tag, data) in view.iter() {
        let val = crate::document::hako_doc::decode_value(tag, data)?;

        if !verified {
            apply_filter_logic(key, &val, plan, &mut match_bufs.and_matches, &mut match_bufs.or_group_results);
        }
        fields.push((crate::document::hako_doc::intern_field(key), val));
    }

    // Dotted filters decided post-scan when the top-level pass could not;
    // elemMatch clauses are matcher passes too â€” final verdict includes
    // them (any clause without a matching element rejects the row).
    if finish_match(&view, plan, match_bufs, verified) {
        Some(HakoDoc { fields, _time: view._time })
    } else {
        None
    }
}

/// The plan's fields that a projected decode must resolve, with their
/// compile-time ids.
///
/// ponytail: the field-id layouts carry the id in the body, so a wanted
/// field is found by comparing two u16s instead of a name memcmp — and a
/// name is resolved only for the fields the plan actually wants (the
/// name-based path built a per-document id->name table, an allocation plus
/// a binary search per field, for every row).
const MAX_WANTED: usize = 8;

struct Wanted<'a> {
    ids: [u16; MAX_WANTED],
    names: [&'a str; MAX_WANTED],
    len: usize,
}

impl<'a> Wanted<'a> {
    fn new() -> Self {
        Self { ids: [0; MAX_WANTED], names: [""; MAX_WANTED], len: 0 }
    }

    fn push(&mut self, name: &'a str) -> bool {
        if self.len == MAX_WANTED {
            return false;
        }
        self.ids[self.len] = crate::document::hako_doc::field_id(name.as_bytes());
        self.names[self.len] = name;
        self.len += 1;
        true
    }

    fn as_ids(&self) -> &[u16] {
        &self.ids[..self.len]
    }

    fn as_names(&self) -> &[&str] {
        &self.names[..self.len]
    }
}

/// Collect the fields a projected decode needs: the projection prefixes,
/// the top-level filter fields and the ORDER BY fields. `None` when the
/// plan touches more fields than the fixed table holds (the caller falls
/// back to the name-based path).
fn wanted_fields<'a>(
    plan: &'a crate::query::plan::QueryPlan,
    prefixes: &[&'a str],
) -> Option<Wanted<'a>> {
    let mut w = Wanted::new();
    for p in prefixes {
        if !w.push(p) {
            return None;
        }
    }
    for f in &plan.filters {
        // Dotted filters are decided by the path walker, not by the body scan.
        if !f.field.contains('.') && !w.push(&f.field) {
            return None;
        }
    }
    for group in &plan.or_groups {
        for f in group {
            if !f.field.contains('.') && !w.push(&f.field) {
                return None;
            }
        }
    }
    for o in &plan.order_by {
        if !w.push(&o.field) {
            return None;
        }
    }
    Some(w)
}

/// True when every predicate can be decided by comparing the encoded bytes:
/// `Eq` over a byte-safe value, no dotted path, no OR group, no elemMatch.
///
/// ponytail: `id`/`_time` are allowed — the metadata check already decided
/// them, so the body walk never has to look at them.
fn byte_filter_lane(plan: &crate::query::plan::QueryPlan) -> bool {
    !plan.filters.is_empty()
        && plan.or_groups.is_empty()
        && plan.elem_match.is_empty()
        && plan.filters.iter().all(|f| {
            !f.field.contains('.')
                && f.op == Operator::Eq
                && crate::query::match_key::byte_safe(&f.value)
        })
}

/// Decide the predicates on the encoded bytes. Returns false when the row
/// does not match — and no value was decoded.
///
/// The codec is deterministic per type, so for a byte-safe value the stored
/// bytes equal the filter bytes exactly when the values are equal. A stored
/// value with another tag may still compare equal (Int 7 vs String "7"), so
/// that case falls back to the semantic comparator.
fn byte_filter_verdict(
    view: &HakoDocView,
    plan: &crate::query::plan::QueryPlan,
    match_bufs: &mut MatchScratch,
) -> bool {
    ENC_SCRATCH.with(|scratch| {
        let mut enc = scratch.borrow_mut();
        for (key, tag, data) in view.iter_raw() {
            for (i, f) in plan.filters.iter().enumerate() {
                if match_bufs.and_matches[i] || key != f.field.as_bytes() { continue; }
                enc.clear();
                HakoDoc::encode_value_to(&f.value, &mut enc);
                if enc.first().copied() == Some(tag) {
                    // Same canonical tag: byte equality IS value equality.
                    if &enc[1..] == data {
                        match_bufs.and_matches[i] = true;
                    }
                    // A miss stays undecided: a later duplicate field may
                    // still match, and the final verdict rejects the row.
                } else if compare_raw_bytes(tag, data, &f.op, &f.value) {
                    match_bufs.and_matches[i] = true;
                }
            }
        }
    });
    validate_final_match(plan, &match_bufs.and_matches, &match_bufs.or_group_results)
}

/// True when a predicate looks at this field.
fn is_predicate_field(plan: &crate::query::plan::QueryPlan, key: &str) -> bool {
    plan.filters.iter().any(|f| f.field == key)
        || plan.or_groups.iter().any(|g| g.iter().any(|f| f.field == key))
}

/// Decide the row's predicates. Returns false when the row does not match.
///
/// ponytail: the byte lane answers an Eq-only predicate list without
/// decoding anything; the semantic path decodes only the fields a predicate
/// looks at (not the whole document).
fn row_matches_filters(
    view: &HakoDocView,
    plan: &crate::query::plan::QueryPlan,
    match_bufs: &mut MatchScratch,
) -> bool {
    if byte_filter_lane(plan) {
        return byte_filter_verdict(view, plan, match_bufs);
    }
    for (key, tag, data) in view.iter() {
        if !is_predicate_field(plan, key) { continue; }
        let Some(val) = crate::document::hako_doc::decode_value(tag, data) else {
            return false;
        };
        apply_filter_logic(key, &val, plan, &mut match_bufs.and_matches, &mut match_bufs.or_group_results);
    }
    finish_match(view, plan, match_bufs, false)
}

/// Byte-equal name check with a first-byte shortcut.
///
/// ponytail: the field names in a document are short (a few bytes), and the
/// libc `memcmp` call costs more than the comparison itself — the first byte
/// decides most names without a call.
#[inline]
fn name_bytes_eq(name: &[u8], wanted: &[u8]) -> bool {
    name.first() == wanted.first() && name == wanted
}

/// Unified decoder for projected queries. Only decodes fields needed for filters or results.
pub(crate) fn unified_match_projected(doc_id: &str, bytes: &[u8], plan: &crate::query::plan::QueryPlan) -> Option<Vec<(String, Value)>> {
    MatchScratch::with(plan.filters.len(), plan.or_groups.len(), |match_bufs| {
        unified_match_projected_with(doc_id, bytes, plan, match_bufs, |k| k.to_string())
    })
}

/// Projected decode that writes the caller's key type directly.
///
/// ponytail: the doc path wants an interned `Arc<str>` and the FFI path an
/// owned `String`; building the caller's key here avoids the `String`
/// round-trip (one allocation + one free per field per row) that the
/// intermediate `Vec<(String, Value)>` used to pay.
fn unified_match_projected_with<K>(
    doc_id: &str,
    bytes: &[u8],
    plan: &crate::query::plan::QueryPlan,
    match_bufs: &mut MatchScratch,
    make_key: impl Fn(&str) -> K,
) -> Option<Vec<(K, Value)>> {
    let view = HakoDocView::new(bytes)?;

    if !check_metadata_filters(doc_id, view._time, plan, &mut match_bufs.and_matches, &mut match_bufs.or_group_results) {
        return None;
    }

    let proj_prefixes = crate::document::value::projection_prefixes(&plan.projection);

    if view.is_field_id() {
        // Legacy field-id layout: the id walk answers the predicates and the
        // projection in one pass (the ids make it cheap).
        let mut extracted: Vec<(K, Value)> = Vec::with_capacity(plan.projection.len());
        // issue #237: _time lives in the document header, not the field body —
        // emit it as a pseudo-field when requested so projected ORDER BY can sort on it.
        if plan.projection.iter().any(|p| p == "_time") {
            extracted.push((make_key("_time"), Value::Int(view._time)));
        }
        match projected_by_id(
            &view,
            plan,
            &proj_prefixes,
            &mut extracted,
            Some(match_bufs),
            false,
            &make_key,
        ) {
            IdPath::Done => {
                return if finish_match(&view, plan, match_bufs, false) {
                    Some(extracted)
                } else {
                    None
                };
            }
            // A corrupt value rejects the row, exactly like the name-based path.
            IdPath::Corrupt => return None,
            IdPath::Fallback => {}
        }
    }

    // PASS 1: the predicates decide the row. A row that misses never
    // decodes the projection (the old path decoded it and threw it away).
    if !row_matches_filters(&view, plan, match_bufs) {
        return None;
    }

    // PASS 2: the projection, for the winner only. The name walk compares
    // bytes, so a field nobody asked for costs no UTF-8 validation.
    let mut extracted: Vec<(K, Value)> = Vec::with_capacity(plan.projection.len());
    if plan.projection.iter().any(|p| p == "_time") {
        extracted.push((make_key("_time"), Value::Int(view._time)));
    }
    for (key_bytes, tag, data) in view.iter_raw() {
        if !proj_prefixes.iter().any(|p| name_bytes_eq(key_bytes, p.as_bytes())) { continue; }
        let Some(key) = std::str::from_utf8(key_bytes).ok() else { continue; };
        let Some(val) = crate::document::hako_doc::decode_value(tag, data) else { return None; };
        if let Some(pruned) = projected_value(val, plan, key) {
            extracted.push((make_key(key), pruned));
        }
    }
    Some(extracted)
}

/// The projected value of `key`: the decoded value itself when the
/// projection names the field outright (moved, never cloned), pruned only
/// for a dotted path.
fn projected_value(
    val: Value,
    plan: &crate::query::plan::QueryPlan,
    key: &str,
) -> Option<Value> {
    if plan.projection.iter().any(|p| p == key) { return Some(val); }
    crate::document::value::prune_field_value_owned(val, &plan.projection, key)
}

/// Outcome of an id-based decode attempt.
enum IdPath {
    /// The fields were decoded by id.
    Done,
    /// The layout cannot answer by id — the caller uses the name-based path.
    Fallback,
    /// The document is corrupt — the row must be rejected.
    Corrupt,
}

/// Projected decode for the field-id layouts: the body is walked by id and
/// a name is resolved only for the fields the plan wants.
///
/// Returns `Fallback` when the layout cannot answer by id (a shifted id, an
/// unparsable header, or a plan with more fields than the table holds) —
/// the caller then uses the name-based path.
fn projected_by_id<'a, K>(
    view: &HakoDocView,
    plan: &'a crate::query::plan::QueryPlan,
    prefixes: &[&'a str],
    extracted: &mut Vec<(K, Value)>,
    mut match_bufs: Option<&mut MatchScratch>,
    include_order: bool,
    make_key: impl Fn(&'a str) -> K,
) -> IdPath {
    if !view.trusted_ids() {
        return IdPath::Fallback;
    }
    let Some(wanted) = wanted_fields(plan, prefixes) else { return IdPath::Fallback };
    let mut verified = [false; MAX_WANTED];
    if !view.verify_wanted(wanted.as_ids(), wanted.as_names(), &mut verified) {
        return IdPath::Fallback;
    }
    let Some(iter) = view.iter_ids() else { return IdPath::Fallback };
    for (id, tag, data) in iter {
        let mut hit = None;
        for i in 0..wanted.len {
            // A hash collision resolves to another field: the header check
            // (`verified`) rejects it, so only the wanted name is taken.
            if u64::from(wanted.ids[i]) == id && verified[i] {
                hit = Some(i);
                break;
            }
        }
        let Some(i) = hit else { continue };
        let key = wanted.names[i];
        let want_filter = match_bufs.is_some()
            && (plan.filters.iter().any(|f| f.field == key)
                || plan.or_groups.iter().any(|g| g.iter().any(|f| f.field == key)));
        let is_needed_for_proj = prefixes.contains(&key);
        let is_needed_for_order = include_order && plan.order_by.iter().any(|o| o.field == key);
        if !want_filter && !is_needed_for_proj && !is_needed_for_order {
            continue;
        }
        let Some(val) = crate::document::hako_doc::decode_value(tag, data) else {
            return IdPath::Corrupt;
        };
        if let Some(bufs) = match_bufs.as_deref_mut() {
            apply_filter_logic(key, &val, plan, &mut bufs.and_matches, &mut bufs.or_group_results);
        }
        if is_needed_for_proj {
            if let Some(pruned) = projected_value(val, plan, key) {
                extracted.push((make_key(key), pruned));
            }
        } else if is_needed_for_order {
            extracted.push((make_key(key), val));
        }
    }
    IdPath::Done
}

/// Pull one field by name from a field-id document without building the
/// name table: the id is compared directly and the header confirms the
/// stored name (a 16-bit hash collision never resolves to another field).
fn get_field_by_id(view: &HakoDocView, name: &str) -> Option<Value> {
    if !view.trusted_ids() {
        return None;
    }
    let id = crate::document::hako_doc::field_id(name.as_bytes());
    let mut verified = [false; 1];
    if !view.verify_wanted(&[id], &[name], &mut verified) || !verified[0] {
        return None;
    }
    for (fid, tag, data) in view.iter_ids()? {
        if fid == u64::from(id) {
            return crate::document::hako_doc::decode_value(tag, data);
        }
    }
    None
}

/// Projection-aware sibling of [`unified_match_decode`]: decode only the
/// fields needed for filters/projection plus any ORDER BY field the executor
/// still has to sort on. The engine's final materialization prunes the extra
/// order fields from the returned document (issue #234).
/// Lean path for index-satisfied filters: the index already verified every
/// predicate, so skip the matcher entirely and decode only projected/order
/// fields. Dotted projections are pruned later at materialization.
fn decode_projected_fields<'a>(
    bytes: &[u8],
    plan: &'a crate::query::plan::QueryPlan,
    prefixes: &[&'a str],
) -> Option<HakoDoc> {
    let view = HakoDocView::new(bytes)?;
    let mut fields = Vec::with_capacity(plan.projection.len() + plan.order_by.len());
    // Field-id layouts answer by id: the body is walked by id and only the
    // wanted fields get a name. The name-based walk below builds a
    // per-document id->name table, which cost more than the decode itself.
    match projected_by_id(
        &view,
        plan,
        prefixes,
        &mut fields,
        None,
        true,
        crate::document::hako_doc::intern_field,
    ) {
        IdPath::Done => return Some(HakoDoc { fields, _time: view._time }),
        IdPath::Corrupt => return None,
        IdPath::Fallback => {}
    }
    // ponytail: the raw walk compares the name bytes, so only a field we
    // actually decode pays the UTF-8 validation (the old path validated all
    // 11 names of every row). A name that is not valid UTF-8 is skipped —
    // the same fail-soft shape a corrupt value has.
    for (key_bytes, tag, data) in view.iter_raw() {
        let wanted = prefixes.iter().any(|p| name_bytes_eq(key_bytes, p.as_bytes()))
            || plan.order_by.iter().any(|o| name_bytes_eq(key_bytes, o.field.as_bytes()));
        if !wanted {
            continue;
        }
        let Some(key) = std::str::from_utf8(key_bytes).ok() else { continue; };
        if let Some(value) = crate::document::hako_doc::decode_value(tag, data) {
            fields.push((crate::document::hako_doc::intern_field(key), value));
        }
    }
    Some(HakoDoc { fields, _time: view._time })
}

pub(crate) fn unified_match_projected_doc<'a>(
    doc_id: &str,
    bytes: &[u8],
    plan: &'a crate::query::plan::QueryPlan,
    prefixes: &[&'a str],
) -> Option<HakoDoc> {
    if plan.filters_satisfied_by_index && plan.or_groups.is_empty() && plan.elem_match.is_empty() {
        return decode_projected_fields(bytes, plan, prefixes);
    }
    let view = HakoDocView::new(bytes)?;
    // ponytail: the projected fields are built in their final shape (an
    // interned `Arc<str>` key), so no `String` per field per row is
    // allocated and thrown away on the way to the `HakoDoc`.
    let mut fields = MatchScratch::with(plan.filters.len(), plan.or_groups.len(), |match_bufs| {
        unified_match_projected_with(doc_id, bytes, plan, match_bufs, |k| {
            crate::document::hako_doc::intern_field(k)
        })
    })?;
    // _time is carried in HakoDoc._time; do not duplicate it as a field.
    fields.retain(|(key, _)| key.as_ref() != "_time");
    for order in &plan.order_by {
        let name = order.field.as_str();
        if name == "id" || name == "_time" || fields.iter().any(|(key, _)| key.as_ref() == name) {
            continue;
        }
        // Field-id layouts answer by id (no per-document name table).
        let found = get_field_by_id(&view, name).or_else(|| {
            view.iter_raw()
                .find(|(key, _, _)| *key == name.as_bytes())
                .and_then(|(_, tag, data)| crate::document::hako_doc::decode_value(tag, data))
        });
        if let Some(value) = found {
            fields.push((crate::document::hako_doc::intern_field(name), value));
        }
    }
    Some(HakoDoc { fields, _time: view._time })
}

/// Internal helper to check ID and Timestamp without scanning document body.
fn check_metadata_filters(
    doc_id: &str, 
    doc_time: i64, 
    plan: &crate::query::plan::QueryPlan,
    and_matches: &mut [bool],
    or_group_results: &mut [bool],
) -> bool {
    // Check ANDs
    for (i, f) in plan.filters.iter().enumerate() {
        if f.field == "id" {
            if matches_id_flexible(doc_id, &f.op, &f.value) { and_matches[i] = true; }
            else { return false; } // Early exit for AND failure
        } else if f.field == "_time" {
            if crate::query::filter::compare_values(&Value::Int(doc_time), &f.op, &f.value) { and_matches[i] = true; }
            else { return false; }
        }
    }
    // Check ORs
    for (gi, group) in plan.or_groups.iter().enumerate() {
        for f in group {
            let matched = match f.field.as_str() {
                "id" => matches_id_flexible(doc_id, &f.op, &f.value),
                "_time" => crate::query::filter::compare_values(&Value::Int(doc_time), &f.op, &f.value),
                _ => false,
            };
            if matched { or_group_results[gi] = true; }
        }
    }
    true
    // Optimization: Create Value objects once per document check
    // let id_val = Value::String(doc_id.to_string());
    // let time_val = Value::Int(doc_time);

    // // 1. Check AND Filters
    // for (i, f) in plan.filters.iter().enumerate() {
    //     if f.field == "id" {
    //         if crate::query::filter::compare_values(&id_val, &f.op, &f.value) { 
    //             and_matches[i] = true; 
    //         } else { return false; } // Early exit
    //     } else if f.field == "_time" {
    //         if crate::query::filter::compare_values(&time_val, &f.op, &f.value) { 
    //             and_matches[i] = true; 
    //         } else { return false; }
    //     }
    // }

    // // 2. Check OR Groups
    // for (gi, group) in plan.or_groups.iter().enumerate() {
    //     if or_group_results[gi] { continue; }
    //     for f in group {
    //         if f.field == "id" {
    //             if crate::query::filter::compare_values(&id_val, &f.op, &f.value) { 
    //                 or_group_results[gi] = true; 
    //                 break;
    //             }
    //         } else if f.field == "_time" {
    //             if crate::query::filter::compare_values(&time_val, &f.op, &f.value) { 
    //                 or_group_results[gi] = true; 
    //                 break;
    //             }
    //         }
    //     }
    // }
    // true
}

#[inline]
fn apply_filter_logic(key: &str, val: &Value, plan: &crate::query::plan::QueryPlan, and_matches: &mut [bool], or_group_results: &mut [bool]) {
    for (i, f) in plan.filters.iter().enumerate() {
        if !and_matches[i] && key == f.field
            && crate::query::filter::compare_values(val, &f.op, &f.value) { and_matches[i] = true; }
    }
    for (gi, group) in plan.or_groups.iter().enumerate() {
        if or_group_results[gi] { continue; }
        for f in group {
            if key == f.field && crate::query::filter::compare_values(val, &f.op, &f.value) {
                or_group_results[gi] = true;
            }
        }
    }
}

#[inline]
fn validate_final_match(plan: &crate::query::plan::QueryPlan, and_matches: &[bool], or_group_results: &[bool]) -> bool {
    let and_final = plan.filters.is_empty() || and_matches.iter().all(|&m| m);
    let or_final = plan.or_groups.is_empty() || or_group_results.iter().any(|&m| m);
    and_final && or_final
}

fn matches_id_flexible(doc_id: &str, op: &Operator, filter_val: &Value) -> bool {
    match filter_val {
        Value::String(s) => match op {
            Operator::Eq => doc_id == s,
            Operator::Ne => doc_id != s,
            Operator::StartsWith => doc_id.starts_with(s),
            _ => compare_default_filter(doc_id, op, filter_val),
        },
        Value::Array(items) => {
            // Handing "IN" logic: where id in ["6", "9"]
            if matches!(op, Operator::In) {
                items.iter().any(|v| {
                    if let Value::String(s) = v { s == doc_id } else { false }
                })
            } else if matches!(op, Operator::NotIn) {
                !items.iter().any(|v| {
                    if let Value::String(s) = v { s == doc_id } else { false }
                })
            } else {
                compare_default_filter(doc_id, op, filter_val)
            }
        },
        _ => compare_default_filter(doc_id, op, filter_val)
    }
}

fn compare_default_filter (doc_id: &str, op: &Operator, filter_val: &Value) -> bool {
    let id_val = Value::String(doc_id.to_string());
    crate::query::filter::compare_values(&id_val, op, filter_val)
}

/// Remaining logic (inflate_blobs, matches_filters_view, etc.) kept for internal use.
pub(crate) fn inflate_blobs(doc: &mut HakoDoc, blob_manager: &crate::storage::blob::BlobManager) -> Result<(), crate::error::HakoError> {
    let links: Vec<&mut Value> = doc.fields.iter_mut()
        .map(|(_, v)| v)
        .filter(|v| matches!(v, Value::BlobLink { .. }))
        .collect();

    if links.is_empty() { return Ok(()); }
    for val in links {
        if let Value::BlobLink { offset, len } = *val {
            let data = blob_manager.read_at(offset, len)?;
            *val = match String::from_utf8(data) {
                Ok(s) => Value::String(s),
                Err(e) => Value::Binary(e.into_bytes()),
            };
        }
    }
    Ok(())
}

/// Dotted filters (hakodb#71 F2): the per-field passes above never see
/// nested keys. Post-pass applies each dotted filter straight from the
/// view (raw walk, terminal decode only, Map-only descent). Absent
/// path => no match for EVERY op including ne (fail-closed, decided in
/// #71); null != absent; type mismatch fail-closed; array mid-path is
/// F3 territory and reads absent until then.
fn apply_dotted_filters(
    view: &HakoDocView,
    plan: &crate::query::plan::QueryPlan,
    and_matches: &mut [bool],
    or_group_results: &mut [bool],
) {
    if !plan.filters.iter().any(|f| f.field.contains('.'))
        && !plan.or_groups.iter().any(|g| g.iter().any(|f| f.field.contains('.')))
    {
        return;
    }
    for (i, f) in plan.filters.iter().enumerate() {
        if and_matches[i] || !f.field.contains('.') { continue; }
        if let Some(v) = view.get_path(&f.field) {
            if crate::query::filter::compare_values(&v, &f.op, &f.value) {
                and_matches[i] = true;
            }
        }
    }
    for (gi, group) in plan.or_groups.iter().enumerate() {
        if or_group_results[gi] { continue; }
        for f in group {
            if !f.field.contains('.') { continue; }
            if let Some(v) = view.get_path(&f.field) {
                if crate::query::filter::compare_values(&v, &f.op, &f.value) {
                    or_group_results[gi] = true;
                    break;
                }
            }
        }
    }
}

/// F2 map-only path walk over a decoded Value (element-relative paths in
/// elemMatch clauses; mirrors `HakoDoc::get_path` semantics: absent,
/// empty segments and descent into non-Map values all read absent).
fn value_path<'a>(mut v: &'a Value, path: &str) -> Option<&'a Value> {
    if path.is_empty() {
        return Some(v);
    }
    for seg in path.split('.') {
        if seg.is_empty() {
            return None;
        }
        match v {
            Value::Map(m) => {
                v = &m.iter().find(|(k, _)| k.as_ref() == seg)?.1;
            }
            _ => return None,
        }
    }
    Some(v)
}

/// hakodb#71 F3 â€” elemMatch pass. True iff EVERY clause finds an array
/// element holding all its sub-filters. Fail-closed: missing stored
/// field, non-array values (incl. maps/scalars), missing element paths
/// and empty sub-filter lists (refused at plan time; belt at runtime)
/// all match nothing. Cheap precondition: clauses usually absent.
fn elem_match_pass(view: &HakoDocView, plan: &crate::query::plan::QueryPlan) -> bool {
    if plan.elem_match.is_empty() {
        return true;
    }
    'clauses: for clause in &plan.elem_match {
        let Some(v) = view.get_path(&clause.field) else { return false };
        let Value::Array(items) = v else { return false };
        for elem in items {
            if clause.filters.iter().all(|f| {
                // Absent element path => the sub-filter fails (absent is
                // never null â€” F2 rule); the element is just ineligible.
                value_path(&elem, &f.field)
                    .is_some_and(|v| crate::query::filter::compare_values(v, &f.op, &f.value))
            }) {
                continue 'clauses;
            }
        }
        return false;
    }
    true
}

/// [`matches_filters_view`] with a pre-compiled key per predicate.
///
/// Only valid when `keys` covers `plan.filters` positionally and every slot is
/// non-empty, which the fused page lane guarantees. Semantics are those of
/// `matches_filters_view`, with one shortcut that is safe for the admitted
/// types (`Eq` + byte-safe value):
///
/// * stored tag == key tag and bytes equal -> `Eq` is true (no `String`
///   materialisation needed for that conjunct);
/// * stored tag == key tag and bytes differ -> this occurrence is a miss, but
///   a duplicate field later in the framing may still match, so keep walking;
/// * stored tag != key tag -> cross-type equality is possible; fall back to
///   `compare_raw_bytes` (semantic) for that field.
///
/// Metadata filters, dotted paths and `elemMatch` keep the exact code paths of
/// `matches_filters_view`.
fn match_preverified_fields<'a, I, K>(
    plan: &crate::query::plan::QueryPlan,
    keys: &crate::query::match_key::MatchKeys,
    match_bufs: &mut MatchScratch,
    fields: I,
) where
    I: Iterator<Item = (K, u8, &'a [u8])>,
    K: AsRef<[u8]>,
{
    for (key, tag, data) in fields {
        let key = key.as_ref();
        for (i, f) in plan.filters.iter().enumerate() {
            if match_bufs.and_matches[i] || key != f.field.as_bytes() { continue; }
            let Some(expected) = keys.filters.get(i) else { continue };
            if expected.is_empty() { continue; }
            if f.op == Operator::Eq && expected.tag() == Some(tag) {
                // Same canonical tag: byte equality IS value equality.
                if !expected.matches(tag, data) {
                    // This occurrence is a miss, but a later duplicate field
                    // may still match — keep walking, like the legacy matcher.
                    continue;
                }
                match_bufs.and_matches[i] = true;
            } else if compare_raw_bytes(tag, data, &f.op, &f.value) {
                match_bufs.and_matches[i] = true;
            }
        }
        for (gi, group) in plan.or_groups.iter().enumerate() {
            if match_bufs.or_group_results[gi] { continue; }
            for f in group {
                if key == f.field.as_bytes() && compare_raw_bytes(tag, data, &f.op, &f.value) {
                    match_bufs.or_group_results[gi] = true;
                }
            }
        }
    }
}

/// Field-id variant of [`match_preverified_fields`]: the filter's id is already
/// compiled into `keys` (per fused page), so a candidate field costs one integer
/// compare instead of a name lookup. The name is only resolved on an id hit,
/// which is what makes a u16 fold collision safe: the id alone never proves the
/// field name.
///
/// ponytail: the fold-collision check is kept out of line. Inlined, it
/// pushed this function past the inline budget and cost the id iterator
/// its inlining (-6% on the scan lanes).
#[inline(never)]
fn trusted_name_matches(view: &HakoDocView, id: u64, name: &str) -> bool {
    view.name_for_id(id) == Some(name)
}

fn match_preverified_fields_ids(
    plan: &crate::query::plan::QueryPlan,
    keys: &crate::query::match_key::MatchKeys,
    match_bufs: &mut MatchScratch,
    view: &HakoDocView,
) {
    let Some(iter) = view.iter_ids() else { return };
    // A trusted header needs no name lookup at all; other layouts resolve
    // each filter name once per document, not once per field occurrence.
    let trusted = view.trusted_ids();
    if !trusted {
        for (i, f) in plan.filters.iter().enumerate() {
            match_bufs.wanted_ids[i] = view.id_of(f.field.as_str());
        }
    }
    for (id, tag, data) in iter {
        for (i, f) in plan.filters.iter().enumerate() {
            if match_bufs.and_matches[i] {
                continue;
            }
            // The document's own header decides which id this name maps to:
            // a collision probe at encode time may have shifted it, so hashing
            // the filter name again would miss the shifted entry.
            let wanted = if trusted {
                keys.ids[i] as u64
            } else {
                let Some(w) = match_bufs.wanted_ids[i] else { continue };
                w
            };
            if wanted != id {
                continue;
            }
            let Some(expected) = keys.filters.get(i) else { continue };
            if expected.is_empty() {
                continue;
            }
            let hit = if f.op == Operator::Eq && expected.tag() == Some(tag) {
                // Same canonical tag: byte equality IS value equality.
                if !expected.matches(tag, data) {
                    // A later duplicate field may still match, keep walking.
                    continue;
                }
                true
            } else {
                compare_raw_bytes(tag, data, &f.op, &f.value)
            };
            if !hit {
                continue;
            }
            // The trusted path trusts the compile-time id, so a 16-bit fold
            // collision with ANOTHER field name would match the wrong field.
            // The document's header decides: only a hit whose stored name is
            // the filter's name counts. Checked on a hit only (the only case
            // that can produce a wrong row), so Eq filters pay nothing.
            if trusted && !trusted_name_matches(view, wanted, f.field.as_str()) {
                continue;
            }
            match_bufs.and_matches[i] = true;
        }
    }
}

pub(crate) fn matches_filters_view_cached(
    doc_id: &str,
    bytes: &[u8],
    plan: &crate::query::plan::QueryPlan,
    keys: &crate::query::match_key::MatchKeys,
    strict_keys: bool,
) -> bool {
    MatchScratch::with(plan.filters.len(), plan.or_groups.len(), |match_bufs| {
        matches_filters_view_cached_with(doc_id, bytes, plan, keys, strict_keys, match_bufs)
    })
}

fn matches_filters_view_cached_with(
    doc_id: &str,
    bytes: &[u8],
    plan: &crate::query::plan::QueryPlan,
    keys: &crate::query::match_key::MatchKeys,
    strict_keys: bool,
    match_bufs: &mut MatchScratch,
) -> bool {
    let doc_time = i64::from_le_bytes(bytes[2..10].try_into().unwrap_or([0;8]));

    if !check_metadata_filters(
        doc_id,
        doc_time,
        plan,
        &mut match_bufs.and_matches,
        &mut match_bufs.or_group_results,
    ) {
        return false;
    }

    let Some(view) = HakoDocView::new(bytes) else { return false; };
    // Field-id documents match on the integer id first; v5 keeps the byte-key
    // walk. OR groups stay on the name-based path (their predicates are not
    // precompiled into `keys`).
    if view.is_field_id() && plan.or_groups.is_empty() && !view.has_duplicate_ids() {
        match_preverified_fields_ids(plan, keys, match_bufs, &view);
    } else if strict_keys {
        if view.is_field_id() {
            match_preverified_fields(plan, keys, match_bufs, view.iter());
        } else {
            match_preverified_fields(plan, keys, match_bufs, view.iter_v5());
        }
    } else if view.is_field_id() {
        match_preverified_fields(plan, keys, match_bufs, view.iter_raw());
    } else {
        match_preverified_fields(plan, keys, match_bufs, view.iter_raw_v5());
    }
    apply_dotted_filters(&view, plan, &mut match_bufs.and_matches, &mut match_bufs.or_group_results);
    validate_final_match(plan, &match_bufs.and_matches, &match_bufs.or_group_results)
        && elem_match_pass(&view, plan)
}

pub(crate) fn matches_filters_view(doc_id: &str, bytes: &[u8], plan: &crate::query::plan::QueryPlan) -> bool {
    let doc_time = i64::from_le_bytes(bytes[2..10].try_into().unwrap_or([0;8]));
    let mut and_matches = vec![false; plan.filters.len()];
    let mut or_group_results = vec![false; plan.or_groups.len()];

    if !check_metadata_filters(doc_id, doc_time, plan, &mut and_matches, &mut or_group_results) {
        return false;
    }
    
    let Some(view) = HakoDocView::new(bytes) else { return false; };
    for (key, tag, data) in view.iter() {
        for (i, f) in plan.filters.iter().enumerate() {
            if !and_matches[i] && key == f.field
                && compare_raw_bytes(tag, data, &f.op, &f.value) { and_matches[i] = true; }
        }
        for (gi, group) in plan.or_groups.iter().enumerate() {
            if or_group_results[gi] { continue; }
            for f in group {
                if key == f.field && compare_raw_bytes(tag, data, &f.op, &f.value) {
                    or_group_results[gi] = true;
                }
            }
        }
    }
    // Dotted filters (hakodb#71 F2): the top-level scan above never
    // sees nested keys â€” resolve them from the view instead.
    apply_dotted_filters(&view, plan, &mut and_matches, &mut or_group_results);
    validate_final_match(plan, &and_matches, &or_group_results)
        && elem_match_pass(&view, plan)
}

// fn compare_raw_bytes(tag: u8, data: &[u8], op: &Operator, b: &Value) -> bool {
//     // --- 1. Handle Super Tags (Zero-length headers) ---
//     if tag == 0xC0 { return crate::query::filter::compare_values(&Value::Null, op, b); }
//     if tag == 0xC2 { return crate::query::filter::compare_values(&Value::Bool(true), op, b); }
//     if tag == 0xC3 { return crate::query::filter::compare_values(&Value::Bool(false), op, b); }
//     if (tag & 0xF0) == 0x10 { 
//         return crate::query::filter::compare_values(&Value::Int((tag & 0x0F) as i64), op, b); 
//     }
//     if (tag & 0xF8) == 0x40 { 
//         let len = (tag & 0x07) as usize;
//         if let Ok(s) = std::str::from_utf8(&data[..len]) {
//             return crate::query::filter::compare_values(&Value::String(s.to_string()), op, b);
//         }
//         return false;
//     }

//     // --- 2. Handle Standard Tags (4-byte length prefix + Body) ---
//     if data.len() < 4 { return false; }
    
//     // The actual payload starts after the 4-byte length header
//     let body = &data[4..];

//     let physical_val = match tag {
//         3 | 7 => { // Int or Timestamp (Zigzag Varint)
//             let mut p = 0; 
//             if let Some(val) = crate::util::varint::decode_varint(body, &mut p) {
//                 let decoded = crate::util::varint::zigzag_decode(val);
//                 let val_obj = if tag == 3 { Value::Int(decoded) } else { Value::Timestamp(decoded) };
//                 return crate::query::filter::compare_values(&val_obj, op, b);
//             }
//         }
//         4 => { // Float (8 bytes LE)
//             if let Ok(bits) = body.try_into().map(f64::from_le_bytes) {
//                 return crate::query::filter::compare_values(&Value::Float(bits), op, b);
//             }
//         }
//         5 => { // String
//             // Fix: We must respect the length provided in the header for exact slices
//             let v_len = u32::from_le_bytes(data[0..4].try_into().unwrap()) as usize;
//             if let Some(s_bytes) = body.get(..v_len) {
//                 if let Ok(s) = std::str::from_utf8(s_bytes) {
//                     match (op, b) {
//                         (Operator::Eq, Value::String(t)) => return s == t,
//                         (Operator::StartsWith, Value::String(t)) => return s.starts_with(t),
//                         _ => return crate::query::filter::compare_values(&Value::String(s.to_string()), op, b),
//                     }
//                 }
//             }
//         }
//         _ => {
//             // Fallback for complex types (Map, Array, Reference)
//             if let Some(v) = crate::document::hako_doc::decode_value(tag, data) {
//                 return crate::query::filter::compare_values(&v, op, b);
//             }
//         }
//     }
//     if let Some(val) = physical_val {
//         // Use the flexible compare_values we just fixed
//         return crate::query::filter::compare_values(&val, op, query_val);
//     }
//     false
// }

fn compare_raw_bytes(tag: u8, data: &[u8], op: &Operator, b: &Value) -> bool {
    // --- 1. Handle Super Tags (Zero-length headers / Tags with inlined data) ---
    if tag == 0xC0 { return crate::query::filter::compare_values(&Value::Null, op, b); }
    if tag == 0xC2 { return crate::query::filter::compare_values(&Value::Bool(true), op, b); }
    if tag == 0xC3 { return crate::query::filter::compare_values(&Value::Bool(false), op, b); }
    
    // Tag 0x10 - 0x1F: Small Integers
    if (tag & 0xF0) == 0x10 { 
        return crate::query::filter::compare_values(&Value::Int((tag & 0x0F) as i64), op, b); 
    }
    
    // Tag 0x40 - 0x47: Small Strings
    if (tag & 0xF8) == 0x40 { 
        let len = (tag & 0x07) as usize;
        if let Ok(s) = std::str::from_utf8(&data[..len]) {
            return crate::query::filter::compare_values(&Value::String(s.to_string()), op, b);
        }
        return false;
    }

    // --- 2. Handle Standard Tags (4-byte length prefix + Body) ---
    if data.len() < 4 { return false; }
    
    // Payload starts after 4-byte header
    let body = &data[4..];

    let physical_val = match tag {
        3 | 7 => { // Int or Timestamp (Zigzag Varint)
            let mut p = 0; 
            crate::util::varint::decode_varint(body, &mut p).map(|val| {
                let decoded = crate::util::varint::zigzag_decode(val);
                if tag == 3 { Value::Int(decoded) } else { Value::Timestamp(decoded) }
            })
        }
        4 => { // Float (8 bytes LE)
            body.get(..8)
                .and_then(|slice| slice.try_into().ok())
                .map(|arr| Value::Float(f64::from_le_bytes(arr)))
        }
        5 => { // String
            let v_len = u32::from_le_bytes(data[0..4].try_into().unwrap_or([0;4])) as usize;
            body.get(..v_len)
                .and_then(|s_bytes| std::str::from_utf8(s_bytes).ok())
                .map(|s| Value::String(s.to_string()))
        }
        6 => { // Binary
            let v_len = u32::from_le_bytes(data[0..4].try_into().unwrap_or([0;4])) as usize;
            body.get(..v_len).map(|bytes| Value::Binary(bytes.to_vec()))
        }
        _ => {
            // Fallback for complex types (Map, Array, Reference, BlobLink)
            crate::document::hako_doc::decode_value(tag, data)
        }
    };

    // If we successfully resolved a value from the disk, 
    // run it through the flexible comparison logic.
    if let Some(val) = physical_val {
        return crate::query::filter::compare_values(&val, op, b);
    }
    
    false
}

pub(crate) fn resolve_single_blob_in_worker(
    blob_manager: &crate::storage::blob::BlobManager,
    offset: u64, 
    len: u32,
) -> Value {
    // If read fails, return Null rather than panicking the worker
    let Ok(data) = blob_manager.read_at(offset, len) else {
        return Value::Null;
    };

    match String::from_utf8(data) {
        Ok(s) => Value::String(s),
        Err(e) => Value::Binary(e.into_bytes()),
    }
}

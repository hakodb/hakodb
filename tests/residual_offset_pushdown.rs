//! #577 (#407 G5): the deep offset over a **residual** matcher must not
//! re-walk (and re-decode) the rejected prefix.
//!
//! The shape: `WHERE <a filter no index answers> ORDER BY id LIMIT k
//! OFFSET <deep>`. The plan used to be a FullCollection sweep + a
//! post-sort: the executor materialised every row as a `(String,
//! Pointer)` pair, decoded the candidates one by one and only then
//! dropped the first `offset` matches. A deep offset therefore cost the
//! whole collection on every page.
//!
//! The fix has three halves:
//!
//! * the planner: `ORDER BY id` rides the `id`-ordered slice
//!   (`SortedKeys`) when the filter is **residual** (no index answers it)
//!   - the scan order IS the output order, so the residual lane may serve
//!   the plan; an index-served filter keeps its (small) posting;
//! * the executor: the lane's stale veto ("the SortedKeys scan applies
//!   the offset inside its own walk") is gone - since #553 the scan does
//!   so only when every row it yields is a match, and the lane serves
//!   only the plans whose filters the index did NOT answer, so the
//!   offset cuts over the MATCHES in both;
//! * the lane: the match and the build are two steps - the rows the
//!   offset rejects are matched (the walk must know they match) but
//!   never built (the rejected prefix costs the scan, not the decode).
//!
//! The contract to keep: the page is the query's own page sliced (the
//! offset counts over the MATCHES - #553), the decoded and the projected
//! lanes agree, the plan's scan is the `id`-ordered slice, and the
//! rejected prefix is never decoded.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::query::executor::executor::{residual_built_rows, residual_parallel_runs};
use hakodb::query::filter::Operator;
use hakodb::query::plan::ScanType;
use hakodb::query::query::Query;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;

const COLL: &str = "records";
const ROWS: usize = 4000;
/// The rows below `KEEP_FROM` do not match: the first chunks of the walk
/// hold no match at all, so the lane sizes the next chunk from the
/// observed (zero) rate and filters it in parallel.
const KEEP_FROM: usize = 100;

fn keeps(i: usize) -> bool {
    i >= KEEP_FROM
}

fn id(i: usize) -> String {
    format!("r{i:04}")
}

/// The counters are process-wide - serialize the tests that read them.
fn serial() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-g5-offset-{}-{}-{}",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&p);
    p
}

/// Doc `i` carries `keep = (i >= KEEP_FROM)` and `ord = i`. The `keep`
/// field is NOT indexed: the filter is residual.
fn seed(tag: &str) -> Hako {
    let cfg = HakoConfig {
        durability_mode: DurabilityMode::Manual,
        background_maintenance: false,
        ..Default::default()
    };
    let db = Hako::open(dir(tag), cfg).expect("open");
    let batch: Vec<_> = (0..ROWS)
        .map(|i| BatchMutation::Put {
            collection: COLL.to_string(),
            doc_id: id(i),
            doc: {
                let mut d = HakoDoc::default();
                d.insert("keep", Value::Bool(keeps(i)));
                d.insert("ord", Value::Int(i as i64));
                d
            },
        })
        .collect();
    db.write_batch(batch).expect("seed");
    db.await_quiescent(Duration::from_secs(30));
    db
}

fn ids(db: &Hako, q: &Query) -> Vec<String> {
    db.query(q.clone())
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

fn projected_ids(db: &Hako, q: &Query) -> Vec<String> {
    db.query_projected(q.clone(), &["ord".to_string()])
        .expect("projected")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

/// The truth: the matching rows in the ascending id order, sliced.
fn truth(offset: usize, limit: usize) -> Vec<String> {
    (0..ROWS)
        .filter(|i| keeps(*i))
        .map(id)
        .skip(offset)
        .take(limit)
        .collect()
}

/// The shape: a residual filter over the `id`-ordered slice.
fn shape() -> Query {
    Query::new(COLL)
        .where_filter("keep", Operator::Eq, Value::Bool(true))
        .order_by("id", true)
}

/// The page must be the query's own page sliced - the offset counts over
/// the MATCHES, and both lanes agree.
#[test]
fn the_deep_offset_page_is_the_sliced_match_set() {
    let _guard = serial();
    let db = seed("page");
    for (offset, limit) in [(0usize, 10usize), (5, 10), (100, 25), (250, 10), (0, 1000)] {
        let q = shape().offset(offset).limit(limit);
        let want = truth(offset, limit);
        assert_eq!(ids(&db, &q), want, "decoded: offset={offset} limit={limit}");
        assert_eq!(
            projected_ids(&db, &q),
            want,
            "projected: offset={offset} limit={limit}"
        );
    }
}

/// The plan: the `id`-ordered slice, and the plan stays residual (the
/// index did not answer the filter).
#[test]
fn the_plan_rides_the_id_ordered_slice() {
    let _guard = serial();
    let db = seed("plan");
    let plan = db.explain(shape().offset(200).limit(10)).expect("explain");
    assert!(
        matches!(plan.scan, ScanType::SortedKeys { .. }),
        "the scan shape changed: {:?}",
        plan.scan
    );
    assert!(
        !plan.filters_satisfied_by_index,
        "the residual filter must not be marked index-satisfied"
    );
    assert!(
        plan.order_by_satisfied,
        "the `id`-ordered slice satisfies the ORDER BY"
    );
}

/// An index-served filter keeps its (small) posting: the `id`-ordered
/// slice is the scan only for a residual filter.
#[test]
fn an_index_served_filter_keeps_its_index() {
    let _guard = serial();
    let db = seed("indexed");
    db.create_index(COLL, "keep").expect("index");
    while !db.is_indexes_ready() {
        std::thread::sleep(Duration::from_millis(10));
    }
    db.await_quiescent(Duration::from_secs(30));
    let plan = db.explain(shape().offset(200).limit(10)).expect("explain");
    assert!(
        plan.filters_satisfied_by_index,
        "the index must answer the filter: {:?}",
        plan.scan
    );
    assert!(
        !matches!(plan.scan, ScanType::SortedKeys { .. }),
        "the whole collection must not be walked: {:?}",
        plan.scan
    );
    // The page is still the query's own page.
    let q = shape().offset(200).limit(10);
    assert_eq!(ids(&db, &q), truth(200, 10));
}

/// The engagement proof: the lane serves the deep-offset shape, and the
/// rejected prefix is **matched but never built** - the built winners stay
/// at the page size.
#[test]
fn the_rejected_prefix_is_matched_but_never_built() {
    let _guard = serial();
    let db = seed("engage");
    let q = shape().offset(1000).limit(10);
    let before_par = residual_parallel_runs();
    let before_built = residual_built_rows();
    let got = ids(&db, &q);
    let parallel = residual_parallel_runs() - before_par;
    let built = residual_built_rows() - before_built;
    assert!(parallel > 0, "the deep offset must ride the residual lane");
    assert_eq!(
        built, 10,
        "the rejected prefix must not be decoded (built={built})"
    );
    assert_eq!(got, truth(1000, 10));
}

/// The cursor shape: the anchor rides the slice, and the offset still
/// cuts over the matches.
#[test]
fn the_cursor_anchor_and_the_offset_agree() {
    let _guard = serial();
    let db = seed("cursor");
    let anchor = id(100);
    let base = shape().start_after(vec![Value::String(anchor.clone())]);
    let all = ids(&db, &base);
    let want_all: Vec<String> = (0..ROWS)
        .filter(|i| keeps(*i) && id(*i) > anchor)
        .map(id)
        .collect();
    assert_eq!(all, want_all, "the anchor rides the slice");

    for (offset, limit) in [(0usize, 10usize), (3, 5), (50, 10)] {
        let q = base.clone().offset(offset).limit(limit);
        let want: Vec<String> = want_all.iter().skip(offset).take(limit).cloned().collect();
        assert_eq!(ids(&db, &q), want, "decoded: offset={offset} limit={limit}");
        assert_eq!(
            projected_ids(&db, &q),
            want,
            "projected: offset={offset} limit={limit}"
        );
    }
}

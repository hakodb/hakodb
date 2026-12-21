//! #554: the composite prefix-order plan must not truncate the CANDIDATES
//! before the residual filter runs.
//!
//! The `#250 follow-up` planner route (a composite index whose leading
//! field carries an Eq filter and whose next field is the ORDER BY field)
//! keeps a candidate budget of `limit + offset` on the range scan. The
//! budget is computed from the ORDER alone, so a plan that also carries a
//! residual predicate (a filter the composite does not carry) truncates the
//! candidate set before the residual filter runs - and the page comes up
//! short (or differs from the sweep's).
//!
//! The contract: the scan supplies **candidates**, the matcher decides the
//! **matches**, and the offset/limit cut over the matches. A candidate
//! budget may only be pushed into the scan when EVERY candidate is a match.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::index::composite::definition::SortDirection;
use hakodb::query::filter::Operator;
use hakodb::query::plan::ScanType;
use hakodb::query::query::Query;

/// The composite paths only ride the index when the collection is big
/// enough (`work_per_thread > 50`, four query workers by default) - below
/// that the query takes the scan path and the test would prove nothing.
const ROWS: usize = 300;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "hako-composite-budget-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&path);
    path
}

fn ids(db: &Hako, q: Query) -> Vec<String> {
    db.query(q)
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

/// The same ROW SET and the same ORDER.
fn same_page(db: &Hako, tag: &str, q: impl Fn(&str) -> Query) {
    let indexed = ids(db, q("idx"));
    let scanned = ids(db, q("scan"));
    assert_eq!(indexed, scanned, "the index plan and the scan plan disagree: {tag}");
}

/// Doc `i` carries `score = i`, `tenant = "t1"` and `name = "x"` for every
/// fourth row ("y" for the rest).
fn open(path: &std::path::Path) -> Hako {
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(path, cfg).expect("open");
    let mut batch = Vec::new();
    for i in 0..ROWS {
        let mut doc = HakoDoc::default();
        doc.insert("score", Value::Int(i as i64));
        doc.insert("tenant", Value::String("t1".into()));
        doc.insert("name", Value::String(if i % 4 == 0 { "x".into() } else { "y".into() }));
        for col in ["idx", "scan"] {
            batch.push(BatchMutation::Put {
                collection: col.into(),
                doc_id: format!("d{i:03}"),
                doc: doc.clone(),
            });
        }
    }
    db.write_batch(batch).expect("seed");
    db
}

/// The candidate budget must not cut the page: the residual filter decides
/// the matches, and the offset/limit cut over the matches.
#[test]
fn the_residual_filter_decides_the_page_not_the_candidate_budget() {
    let dir = temp_dir("budget");
    let db = open(&dir);
    db.create_composite_index(
        "idx",
        vec![
            ("tenant".to_string(), SortDirection::Asc),
            ("score".to_string(), SortDirection::Asc),
        ],
    )
    .expect("composite");
    assert!(db.await_quiescent(std::time::Duration::from_secs(60)), "the index settled");

    // The residual filter ("name" is NOT in the composite) rejects three of
    // every four candidates: the first `limit + offset` candidates hold
    // fewer matches than the page asks for.
    let q = |c: &str| {
        Query::new(c)
            .where_filter("tenant", Operator::Eq, Value::String("t1".into()))
            .where_filter("score", Operator::Gte, Value::Int(0))
            .where_filter("name", Operator::Eq, Value::String("x".into()))
            .order_by("score", true)
            .limit(10)
            .offset(5)
    };
    // The route under test: the composite range scan with the ORDER BY on
    // the composite's second field.
    let plan = db.explain(q("idx")).expect("explain");
    assert!(
        matches!(plan.scan, ScanType::CompositeIndexRange { .. }),
        "the composite range must serve the page: {:?}",
        plan.scan
    );
    same_page(&db, "residual-budget", q);

    // The answer itself, spelled out: the matches are the rows whose score
    // is a multiple of four; the offset skips the first five of them.
    let expected: Vec<String> = (5..15).map(|k| format!("d{:03}", k * 4)).collect();
    assert_eq!(ids(&db, q("idx")), expected, "the page must be cut over the matches");

    // The same shape without the offset: the whole match set.
    same_page(&db, "residual-no-offset", |c| {
        Query::new(c)
            .where_filter("tenant", Operator::Eq, Value::String("t1".into()))
            .where_filter("score", Operator::Gte, Value::Int(0))
            .where_filter("name", Operator::Eq, Value::String("x".into()))
            .order_by("score", true)
            .limit(10)
    });

    let _ = std::fs::remove_dir_all(&dir);
}

/// The control: when EVERY filter is carried by the composite, every
/// candidate IS a match, so the candidate budget may stay in the scan.
#[test]
fn the_index_satisfied_shape_keeps_its_candidate_budget() {
    let dir = temp_dir("satisfied");
    let db = open(&dir);
    db.create_composite_index(
        "idx",
        vec![
            ("tenant".to_string(), SortDirection::Asc),
            ("score".to_string(), SortDirection::Asc),
        ],
    )
    .expect("composite");
    assert!(db.await_quiescent(std::time::Duration::from_secs(60)), "the index settled");

    let q = |c: &str| {
        Query::new(c)
            .where_filter("tenant", Operator::Eq, Value::String("t1".into()))
            .where_filter("score", Operator::Gte, Value::Int(0))
            .order_by("score", true)
            .limit(10)
            .offset(5)
    };
    let plan = db.explain(q("idx")).expect("explain");
    assert!(
        matches!(plan.scan, ScanType::CompositeIndexRange { .. }),
        "the composite range must serve the page: {:?}",
        plan.scan
    );
    assert!(
        plan.scan_limit.is_some(),
        "the index-satisfied shape keeps its candidate budget: {:?}",
        plan.scan_limit
    );
    same_page(&db, "index-satisfied", q);

    let _ = std::fs::remove_dir_all(&dir);
}

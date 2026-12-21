//! #550: the cursor's bounds and the filter's bounds meet in the index
//! range.
//!
//! The planner merges the cursor bounds into the index range. Two wrong
//! answers follow from the way it does it:
//!
//! 1. the cursor's bound REPLACES the filter's bound - and the filter is
//!    then marked "satisfied by the index", so nothing re-checks it: the
//!    page carries rows the query rejects;
//! 2. the cursor's bound is not DIRECTIONAL: in a descending scan the
//!    anchor is the page's FIRST row (the page walks down), but the
//!    planner puts the anchor at the range's lower end - so the page
//!    comes from the other end of the range.
//!
//! The answers must match the sweep's (the unindexed plan) - the index
//! may only make the same answer cheaper.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::index::composite::definition::SortDirection;
use hakodb::query::filter::{Filter, Operator};
use hakodb::query::query::Query;
use std::path::PathBuf;
use std::time::Duration;

const N: i64 = 1000;

fn open_db(name: &str) -> (PathBuf, Hako) {
    let dir = std::env::temp_dir().join(format!("hakodb-cursor-bounds-{}-{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    cfg.background_maintenance = false;
    let db = Hako::open(&dir, cfg).expect("open");
    (dir, db)
}

fn seed(db: &Hako) {
    for i in 0..N {
        let mut doc = HakoDoc::default();
        doc.insert("score", Value::Int(i));
        doc.insert("cat", Value::String(format!("c{}", i % 4)));
        doc.insert("name", Value::String(format!("n{i:04}")));
        db.put("recs", &format!("d{i:04}"), &doc).expect("put");
    }
}

fn ids(db: &Hako, q: Query) -> Vec<String> {
    db.query(q).expect("query").into_iter().map(|(id, _)| id).collect()
}

/// The secondary-index range: ORDER BY score, an optional range filter on
/// score, and a cursor anchor.
fn score_query(anchor: i64, ascending: bool, filter: Option<(Operator, i64)>) -> Query {
    let mut q = Query::new("recs");
    q.order_by.push(hakodb::query::order::OrderBy {
        field: "score".into(),
        ascending,
    });
    if let Some((op, value)) = filter {
        q.filters.push(Filter {
            field: "score".into(),
            op,
            value: Value::Int(value),
        });
    }
    q.start_at = Some(vec![Value::Int(anchor)]);
    q.limit = Some(5);
    q
}

/// The cursor's bound and the filter's bound must INTERSECT: the page is
/// the rows the filter accepts, at/after the anchor.
#[test]
fn the_cursor_and_the_filter_bound_intersect() {
    let (di, indexed) = open_db("intersect-indexed");
    let (dp, plain) = open_db("intersect-plain");
    seed(&indexed);
    seed(&plain);
    indexed.create_index("recs", "score").expect("index");
    assert!(indexed.await_quiescent(Duration::from_secs(60)), "quiescent");
    assert!(plain.await_quiescent(Duration::from_secs(60)), "quiescent");

    for op in [Operator::Gt, Operator::Gte, Operator::Lt, Operator::Lte] {
        for anchor in [0i64, 50, 200, 999] {
            let page = ids(&indexed, score_query(anchor, true, Some((op, 100))));
            let sweep = ids(&plain, score_query(anchor, true, Some((op, 100))));
            assert_eq!(
                page, sweep,
                "the cursor page at {anchor} with {op:?} must match the sweep"
            );
        }
    }

    let _ = std::fs::remove_dir_all(&di);
    let _ = std::fs::remove_dir_all(&dp);
}

/// A descending page starts AT the anchor and walks down.
#[test]
fn a_descending_cursor_page_starts_at_the_anchor() {
    let (di, indexed) = open_db("desc-indexed");
    let (dp, plain) = open_db("desc-plain");
    seed(&indexed);
    seed(&plain);
    indexed.create_index("recs", "score").expect("index");
    assert!(indexed.await_quiescent(Duration::from_secs(60)), "quiescent");
    assert!(plain.await_quiescent(Duration::from_secs(60)), "quiescent");

    for anchor in [0i64, 50, 500, 999] {
        let page = ids(&indexed, score_query(anchor, false, None));
        let sweep = ids(&plain, score_query(anchor, false, None));
        assert_eq!(
            page, sweep,
            "the descending cursor page at {anchor} must match the sweep"
        );
        assert_eq!(
            page.first().map(String::as_str),
            Some(format!("d{anchor:04}").as_str()),
            "the page starts at the anchor"
        );
    }

    let _ = std::fs::remove_dir_all(&di);
    let _ = std::fs::remove_dir_all(&dp);
}

/// The plan cache must not hand the second query a plan whose scan bounds
/// hold the FIRST query's range bound: with a cursor the scan's bounds are
/// the intersection of the filter's bound and the anchor.
#[test]
fn the_plan_cache_does_not_reuse_another_range_bound() {
    let (dir, db) = open_db("cache");
    seed(&db);
    db.create_index("recs", "score").expect("index");
    assert!(db.await_quiescent(Duration::from_secs(60)), "quiescent");

    // The same shape and the same anchor, a different range bound - the
    // plan cache's TTL is a second, so the repeats hit the cache.
    for bound in [100i64, 500, 100, 42, 500] {
        let page = ids(&db, score_query(0, true, Some((Operator::Gt, bound))));
        let want: Vec<String> = (1..=5)
            .map(|i| format!("d{:04}", bound + i))
            .collect();
        assert_eq!(page, want, "the page at the bound {bound}");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// The composite index's cursor window is directional too.
#[test]
fn a_descending_composite_page_starts_at_the_anchor() {
    let (dir, db) = open_db("composite-desc");
    seed(&db);
    db.create_composite_index(
        "recs",
        vec![
            ("score".to_string(), SortDirection::Asc),
            ("name".to_string(), SortDirection::Asc),
        ],
    )
    .expect("composite");
    assert!(db.await_quiescent(Duration::from_secs(60)), "quiescent");

    for anchor in [0i64, 50, 500] {
        let mut q = Query::new("recs");
        q.order_by.push(hakodb::query::order::OrderBy {
            field: "score".into(),
            ascending: false,
        });
        q.start_at = Some(vec![Value::Int(anchor)]);
        q.limit = Some(5);
        let page = ids(&db, q);
        assert_eq!(
            page.first().map(String::as_str),
            Some(format!("d{anchor:04}").as_str()),
            "the descending composite page at {anchor} starts at the anchor: {page:?}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

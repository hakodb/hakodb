//! #607 (study #410 stage 3): the **parallel** map - the caller's map runs
//! in the worker threads.
//!
//! The contract (the same one #428 pinned for the sequential twin):
//! * the **same rows, the same order, the same page** as `query()` - the
//!   map must not change the row set;
//! * the **same limit/offset cut point** (over the scanned rows) - the map
//!   runs after the cut, so it never sees a row the caller would not get;
//! * the map must **not** enter the plan or the plan cache;
//! * a failing map must **abort** the query and propagate the error (no
//!   partial page) - the first error **in row order**;
//! * the closure crosses the worker boundary: `Fn + Send + Sync + 'static`.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-map-parallel-{}-{}-{}",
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

/// Ten rows: `id = r00..r09`, `n = 0..9`, `tenant = t0/t1`.
fn open(tag: &str) -> (std::path::PathBuf, Hako) {
    let d = dir(tag);
    let cfg = HakoConfig {
        durability_mode: DurabilityMode::Manual,
        ..Default::default()
    };
    let db = Hako::open(&d, cfg).expect("open");
    for i in 0..10 {
        let mut doc = HakoDoc::default();
        doc.insert("n", Value::Int(i as i64));
        doc.insert("tenant", Value::String(format!("t{}", i % 2)));
        doc.insert("name", Value::String(format!("n{i}")));
        db.put("c", &format!("r{i:02}"), &doc).expect("put");
    }
    (d, db)
}

/// The mapped page has the same rows, the same order and the same values as
/// the unmapped page.
#[test]
fn the_parallel_mapped_page_is_the_unmapped_page() {
    let (d, db) = open("same");

    let plain: Vec<(String, i64)> = db
        .query(Query::new("c"))
        .expect("query")
        .into_iter()
        .map(|(id, doc)| {
            let n = match doc.get("n") {
                Some(Value::Int(n)) => *n,
                other => panic!("the n field must be an int: {other:?}"),
            };
            (id, n)
        })
        .collect();

    let mapped: Vec<(String, i64)> = db
        .query_mapped_parallel(Query::new("c"), |_id, doc| match doc.get("n") {
            Some(Value::Int(n)) => *n,
            other => panic!("the n field must be an int: {other:?}"),
        })
        .expect("mapped");

    assert_eq!(mapped, plain, "the map must not change the page");

    // The map sees the id too.
    let ids: Vec<String> = db
        .query_mapped_parallel(Query::new("c"), |id, _doc| id.to_string())
        .expect("mapped")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let plain_ids: Vec<String> = plain.into_iter().map(|(id, _)| id).collect();
    assert_eq!(ids, plain_ids);

    let _ = std::fs::remove_dir_all(&d);
}

/// The map runs **after** the limit/offset cut: it never sees a row the
/// caller would not get.
#[test]
fn the_parallel_map_runs_after_the_limit_and_offset_cut() {
    let (d, db) = open("cut");

    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = calls.clone();
    let rows = db
        .query_mapped_parallel(Query::new("c").limit(3).offset(2), move |_id, _doc| {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        })
        .expect("mapped");
    assert_eq!(rows.len(), 3, "the page is three rows");
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        3,
        "the map must run exactly once per page row"
    );

    // The same cut, unmapped: the same rows.
    let plain: Vec<String> = db
        .query(Query::new("c").limit(3).offset(2))
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let mapped: Vec<String> = rows.into_iter().map(|(id, _)| id).collect();
    assert_eq!(mapped, plain, "the same page");

    let _ = std::fs::remove_dir_all(&d);
}

/// A failing map aborts the query: the error propagates and there is **no
/// partial page**. The error that aborts is the **first in row order**, not
/// the first to be raised (the map runs in parallel).
#[test]
fn a_failing_parallel_map_aborts_the_query_with_the_first_error() {
    let (d, db) = open("fail");

    // The first error **in row order** aborts the query - the row order is
    // the engine's scan order, not the id order.
    let order: Vec<String> = db
        .query(Query::new("c"))
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let first_failing = order
        .iter()
        .find(|id| *id == "r03" || *id == "r07")
        .expect("a failing row");

    let err = db
        .query_try_mapped_parallel(Query::new("c"), |id, _doc| {
            if id == "r03" {
                Err(hakodb::error::HakoError::QueryError("boom-r03".into()))
            } else if id == "r07" {
                Err(hakodb::error::HakoError::QueryError("boom-r07".into()))
            } else {
                Ok(0i64)
            }
        })
        .expect_err("the map's error must abort the query");
    assert!(
        err.to_string().contains(first_failing.as_str()),
        "the FIRST error in row order ({first_failing}) must propagate: {err}"
    );

    // The engine is still healthy after the aborted query.
    let rows = db.query(Query::new("c")).expect("query after the abort");
    assert_eq!(rows.len(), 10, "the engine keeps working");

    let _ = std::fs::remove_dir_all(&d);
}

/// The map is not part of the query: a mapped query does not change the
/// plan (or the result) of an unmapped one.
#[test]
fn the_parallel_map_does_not_enter_the_plan() {
    let (d, db) = open("plan");

    let before: Vec<String> = db
        .query(Query::new("c"))
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();

    let _mapped: Vec<(String, ())> = db
        .query_mapped_parallel(Query::new("c"), |_id, _doc| ())
        .expect("mapped");

    let after: Vec<String> = db
        .query(Query::new("c"))
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(before, after, "the unmapped query is unaffected");

    let _ = std::fs::remove_dir_all(&d);
}

/// The cursor, range and offset lanes are the same `Query`: the parallel
/// map works on all of them, with the same page.
#[test]
fn the_parallel_map_covers_the_cursor_range_and_offset_lanes() {
    let (d, db) = open("lanes");

    // A range filter.
    let q = || Query::new("c").where_filter("n", Operator::Gte, Value::Int(5));
    let plain: Vec<String> = db
        .query(q())
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let mapped: Vec<String> = db
        .query_mapped_parallel(q(), |id, _doc| id.to_string())
        .expect("mapped")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(mapped, plain);
    assert_eq!(plain.len(), 5, "the range is five rows");

    // An offset page.
    let plain: Vec<String> = db
        .query(Query::new("c").offset(7))
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let mapped: Vec<String> = db
        .query_mapped_parallel(Query::new("c").offset(7), |id, _doc| id.to_string())
        .expect("mapped")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(mapped, plain);

    // A cursor page.
    let plain: Vec<String> = db
        .query(Query::new("c").limit(4))
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let mapped: Vec<String> = db
        .query_mapped_parallel(Query::new("c").limit(4), |id, _doc| id.to_string())
        .expect("mapped")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(mapped, plain);

    let _ = std::fs::remove_dir_all(&d);
}

/// The map sees the same document shape as `query()`: a missing field is
/// absent, not `Null`.
#[test]
fn the_parallel_map_sees_the_same_document_shape() {
    let (d, db) = open("shape");

    let mut doc = HakoDoc::default();
    doc.insert("n", Value::Int(42));
    db.put("c", "r99", &doc).expect("put");

    let rows: Vec<(String, Option<Value>)> = db
        .query_mapped_parallel(Query::new("c"), |_id, doc| doc.get("tenant").cloned())
        .expect("mapped");
    assert_eq!(rows.len(), 11, "every row is mapped");
    let missing: Vec<&String> = rows
        .iter()
        .filter(|(_, tenant)| tenant.is_none())
        .map(|(id, _)| id)
        .collect();
    assert_eq!(
        missing,
        vec!["r99"],
        "only the row without the field is absent (not Null): {rows:?}"
    );

    let _ = std::fs::remove_dir_all(&d);
}

//! #428: the map-style result API - a query/cursor/range/offset page mapped
//! by a caller function.
//!
//! The contract:
//! * the **same rows, the same order, the same page** as `query()` - the
//!   map must not change the row set;
//! * the **same limit/offset cut point** (over the scanned rows) - the map
//!   runs after the cut, so it never sees a row the caller would not get;
//! * the map must **not** enter the plan or the plan cache;
//! * a failing map must **abort** the query and propagate the error (no
//!   partial page);
//! * the blob behaviour matches `query()` (the `defer_blobs` flag).

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-map-style-{}-{}-{}",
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
fn the_mapped_page_is_the_unmapped_page() {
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
        .query_mapped(Query::new("c"), |_id, doc| match doc.get("n") {
            Some(Value::Int(n)) => *n,
            other => panic!("the n field must be an int: {other:?}"),
        })
        .expect("mapped");

    assert_eq!(mapped, plain, "the map must not change the page");

    // The map sees the id too.
    let ids: Vec<String> = db
        .query_mapped(Query::new("c"), |id, _doc| id.to_string())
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
fn the_map_runs_after_the_limit_and_offset_cut() {
    let (d, db) = open("cut");

    let mut calls = 0usize;
    let rows = db
        .query_mapped(Query::new("c").limit(3).offset(2), |_id, _doc| {
            calls += 1;
            ()
        })
        .expect("mapped");
    assert_eq!(rows.len(), 3, "the page is three rows");
    assert_eq!(calls, 3, "the map must run exactly once per page row");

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
/// partial page**.
#[test]
fn a_failing_map_aborts_the_query() {
    let (d, db) = open("fail");

    let err = db
        .query_try_mapped(Query::new("c"), |id, _doc| {
            if id == "r03" {
                Err(hakodb::error::HakoError::QueryError("boom".into()))
            } else {
                Ok(0i64)
            }
        })
        .expect_err("the map's error must abort the query");
    assert!(err.to_string().contains("boom"), "the error must propagate: {err}");

    // The engine is still healthy after the aborted query.
    let rows = db.query(Query::new("c")).expect("query after the abort");
    assert_eq!(rows.len(), 10, "the engine keeps working");

    let _ = std::fs::remove_dir_all(&d);
}

/// The projected map sees only the projected fields - the same selective
/// decode the FFI/SDK path uses.
#[test]
fn the_projected_map_sees_only_the_projected_fields() {
    let (d, db) = open("projected");

    let fields = vec!["n".to_string()];
    let rows = db
        .query_mapped_projected(Query::new("c"), &fields, |_id, values| {
            // Only the projected field is there.
            assert_eq!(values.len(), 1, "only the projected fields: {values:?}");
            assert_eq!(values[0].0, "n");
            match &values[0].1 {
                Value::Int(n) => *n,
                other => panic!("the n field must be an int: {other:?}"),
            }
        })
        .expect("mapped");
    assert_eq!(rows.len(), 10);

    // The same rows and order as the projected query itself.
    let plain: Vec<String> = db
        .query_projected(Query::new("c"), &fields)
        .expect("projected")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let mapped: Vec<String> = rows.into_iter().map(|(id, _)| id).collect();
    assert_eq!(mapped, plain);

    let _ = std::fs::remove_dir_all(&d);
}

/// The map is not part of the query: a mapped query does not change the
/// plan (or the result) of an unmapped one.
#[test]
fn the_map_does_not_enter_the_plan() {
    let (d, db) = open("plan");

    let before: Vec<String> = db
        .query(Query::new("c"))
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();

    let _mapped: Vec<(String, ())> = db
        .query_mapped(Query::new("c"), |_id, _doc| ())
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

/// The cursor, range and offset lanes are the same `Query`: the map works
/// on all of them, with the same page.
#[test]
fn the_map_covers_the_cursor_range_and_offset_lanes() {
    let (d, db) = open("lanes");

    // A range filter.
    let q = || {
        Query::new("c").where_filter("n", Operator::Gte, Value::Int(5))
    };
    let plain: Vec<String> = db
        .query(q())
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let mapped: Vec<String> = db
        .query_mapped(q(), |id, _doc| id.to_string())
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
        .query_mapped(Query::new("c").offset(7), |id, _doc| id.to_string())
        .expect("mapped")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(mapped, plain);
    assert_eq!(plain.len(), 3, "the offset page is three rows");

    // A cursor page (keyset): resume after a value. The cursor bound needs
    // the order to be index-satisfied, so the order-by field is indexed.
    db.create_index("c", "n").expect("index");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));
    let plain: Vec<String> = db
        .query(Query::new("c").order_by("n", true).start_after(vec![Value::Int(4)]))
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let mapped: Vec<String> = db
        .query_mapped(
            Query::new("c").order_by("n", true).start_after(vec![Value::Int(4)]),
            |id, _doc| id.to_string(),
        )
        .expect("mapped")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(mapped, plain);
    assert_eq!(plain.len(), 5, "the cursor page is five rows");

    let _ = std::fs::remove_dir_all(&d);
}

/// The blob behaviour matches `query()`: with `defer_blobs` the map sees the
/// placeholder, without it the inflated bytes.
#[test]
fn the_map_sees_the_same_blob_shape_as_query() {
    let d = dir("blobs");
    let cfg = HakoConfig {
        durability_mode: DurabilityMode::Manual,
        // The payload must be offloaded to a blob for the placeholder shape
        // to exist at all.
        value_blob_threshold_bytes: 1024,
        ..Default::default()
    };
    let db = Hako::open(&d, cfg).expect("open");
    let mut doc = HakoDoc::default();
    doc.insert("n", Value::Int(1));
    doc.insert("payload", Value::String("x".repeat(4096)));
    db.put("c", "blob", &doc).expect("put");
    db.flush().expect("flush blobs");
    let _ = db.await_quiescent(std::time::Duration::from_secs(2));

    // Inflated: the map sees the bytes.
    let len = db
        .query_mapped(Query::new("c"), |_id, doc| match doc.get("payload") {
            Some(Value::String(s)) => s.len(),
            other => panic!("the payload must be inflated: {other:?}"),
        })
        .expect("mapped");
    assert_eq!(len[0].1, 4096, "the map sees the inflated payload");

    // Deferred: the map sees the placeholder - exactly like `query()`.
    let shape = db
        .query_mapped(Query::new("c").defer_blobs(true), |_id, doc| {
            matches!(doc.get("payload"), Some(Value::BlobLink { .. }))
        })
        .expect("mapped");
    assert!(shape[0].1, "the map sees the blob placeholder");

    let _ = std::fs::remove_dir_all(&d);
}

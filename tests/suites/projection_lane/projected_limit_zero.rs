//! #413: a projected query with `limit = 0` must return no rows.
//!
//! The decoded and raw lanes have an explicit early return for a zero limit;
//! the projected lane pushed the first winner before it checked the limit, so
//! it answered with one row where the caller asked for none. The projected
//! path is the SDK/FFI path, so the same query returned different results
//! depending on the entry point.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-limit0-{}-{}-{}",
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

fn open(path: &std::path::Path) -> Hako {
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(path, cfg).expect("open");
    let mut batch = Vec::new();
    for i in 0..300usize {
        let mut doc = HakoDoc::default();
        doc.insert("key", Value::String(format!("{:010}", i)));
        doc.insert("name", Value::String(format!("name-{}", i % 5)));
        doc.insert("score", Value::Int(i as i64));
        batch.push(BatchMutation::Put {
            collection: "records".into(),
            doc_id: format!("r{i:04}"),
            doc,
        });
    }
    db.write_batch(batch).expect("seed");
    while !db.is_indexes_ready() {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));
    db
}

/// The residual arm: an unindexed filter + a projection.
#[test]
fn a_zero_limit_returns_no_rows_on_the_residual_arm() {
    let d = dir("residual");
    let db = open(&d);
    let q = Query::new("records")
        .where_filter("name", Operator::Eq, Value::String("name-2".into()))
        .limit(0);
    let rows = db.query_projected(q, &["key".to_string()]).expect("projected");
    assert!(rows.is_empty(), "limit = 0 returned {} row(s)", rows.len());
    let _ = std::fs::remove_dir_all(&d);
}

/// The same query through the decoded path (the reference contract).
#[test]
fn a_zero_limit_matches_the_decoded_path() {
    let d = dir("decoded");
    let db = open(&d);
    let q = Query::new("records")
        .where_filter("name", Operator::Eq, Value::String("name-2".into()))
        .limit(0);
    let decoded = db.query(q.clone()).expect("decoded");
    let projected = db.query_projected(q, &["key".to_string()]).expect("projected");
    assert!(decoded.is_empty(), "the decoded lane returned {} row(s)", decoded.len());
    assert_eq!(
        projected.len(),
        decoded.len(),
        "the projected lane must agree with the decoded lane on limit = 0"
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// The index-satisfied arm (the projected lane's other path).
#[test]
fn a_zero_limit_returns_no_rows_on_the_index_satisfied_arm() {
    let d = dir("indexed");
    let db = open(&d);
    db.create_index("records", "name").expect("index");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    let q = Query::new("records")
        .where_filter("name", Operator::Eq, Value::String("name-2".into()))
        .limit(0);
    let rows = db.query_projected(q, &["key".to_string()]).expect("projected");
    assert!(rows.is_empty(), "limit = 0 returned {} row(s)", rows.len());
    let _ = std::fs::remove_dir_all(&d);
}

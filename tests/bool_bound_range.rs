//! #569: a range filter with a **Bool bound** must answer the sweep's
//! rows.
//!
//! The index's key order groups by the TYPE TAG
//! (`src/index/index_key.rs`: `Bool < Int < Float < String`) and the Bool
//! group is the FIRST one, so a Bool bound's range starts there and
//! sweeps every later group. The semantic compare
//! (`src/query/filter.rs`) bridges a Bool to an Int (as 0/1) and
//! **rejects** a String against a Bool bound (the String-vs-Bool arm
//! fails the bool bridge), so the index's range answers the wrong rows.
//!
//! The indexed answer must equal the sweep's answer - the same rows in
//! the same order - for every Bool-bound shape, and a field that holds
//! only Bool keys must keep the index route.

use std::path::PathBuf;
use std::time::Duration;

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::query::filter::Operator;
use hakodb::query::plan::ScanType;
use hakodb::query::query::{AggregateOp, Query};

fn cfg() -> HakoConfig {
    HakoConfig {
        durability_mode: DurabilityMode::Manual,
        ..Default::default()
    }
}

fn open(tag: &str) -> (PathBuf, Hako) {
    let dir = std::env::temp_dir().join(format!(
        "hako-569-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let db = Hako::open(&dir, cfg()).expect("open");
    (dir, db)
}

/// The mixed field: two Bools, four Ints and a String.
fn seed(db: &Hako) {
    let rows: [(&str, Value); 7] = [
        ("b0", Value::Bool(false)),
        ("b1", Value::Bool(true)),
        ("i0", Value::Int(0)),
        ("i1", Value::Int(1)),
        ("i3", Value::Int(3)),
        ("i10", Value::Int(10)),
        ("s4", Value::String("4".into())),
    ];
    for (id, score) in rows {
        let mut d = HakoDoc::default();
        d.insert("score", score);
        db.put("recs", id, &d).expect("put");
    }
}

fn indexed(tag: &str) -> (PathBuf, Hako) {
    let (dir, db) = open(tag);
    seed(&db);
    db.create_index("recs", "score").expect("index");
    assert!(
        db.await_quiescent(Duration::from_secs(60)),
        "the engine never went quiescent"
    );
    (dir, db)
}

fn scan(tag: &str) -> (PathBuf, Hako) {
    let (dir, db) = open(tag);
    seed(&db);
    (dir, db)
}

/// The rows, IN THE ANSWER'S ORDER (the order is part of the contract).
fn rows(db: &Hako, q: Query) -> Vec<String> {
    db.query(q)
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

fn range_q(op: Operator, value: Value) -> Query {
    Query::new("recs")
        .where_filter("score", op, value)
        .order_by("score", true)
}

/// The truth (the sweep) and the indexed answer must agree, row for row
/// and in the same order.
#[test]
fn the_bool_bound_range_matches_the_sweep() {
    let (ds, scan_db) = scan("scan");
    let (di, idx_db) = indexed("idx");

    let shapes: [(Operator, Value, &[&str]); 4] = [
        // The Bool group is first: the range sweeps the Int and String
        // groups, while the compare keeps only the Int rows above the
        // bridge value.
        (Operator::Gt, Value::Bool(true), &["i3", "i10"]),
        (Operator::Gte, Value::Bool(false), &["b0", "b1", "i0", "i1", "i3", "i10"]),
        // The other direction: the range stops inside the Bool group, so
        // the Int rows the bridge accepts are lost.
        (Operator::Lt, Value::Bool(true), &["b0", "i0"]),
        (
            Operator::Between,
            Value::Array(vec![Value::Bool(false), Value::Bool(true)]),
            &["b0", "b1", "i0", "i1"],
        ),
    ];

    for (op, value, expected) in shapes {
        let truth = rows(&scan_db, range_q(op, value.clone()));
        assert_eq!(truth, expected, "the sweep's truth for {:?}", (op, value));
        let got = rows(&idx_db, range_q(op, value.clone()));
        assert_eq!(
            got, truth,
            "the indexed answer must match the sweep for {:?}",
            (op, value)
        );
        // The aggregation lane shares the range gate: the count must be
        // the sweep's count.
        let count = |db: &Hako, op: Operator, value: Value| {
            db.execute_aggregation(range_q(op, value).aggregate(AggregateOp::Count))
                .expect("aggregate")
                .get("count")
                .copied()
                .unwrap_or(-1.0)
        };
        assert_eq!(
            count(&idx_db, op, value.clone()),
            count(&scan_db, op, value.clone()),
            "the indexed count must match the sweep's for {:?}",
            (op, value)
        );
    }

    let _ = std::fs::remove_dir_all(&ds);
    let _ = std::fs::remove_dir_all(&di);
}

/// The clean shape keeps the index route: a field that holds only Bool
/// keys serves the range from the index (the Bool group is exact).
#[test]
fn the_bool_only_field_keeps_the_index_route() {
    let (dc, clean_db) = open("clean");
    for (id, score) in [("b0", Value::Bool(false)), ("b1", Value::Bool(true))] {
        let mut d = HakoDoc::default();
        d.insert("score", score);
        clean_db.put("recs", id, &d).expect("put");
    }
    clean_db.create_index("recs", "score").expect("index");
    assert!(
        clean_db.await_quiescent(Duration::from_secs(60)),
        "the engine never went quiescent"
    );

    let q = range_q(Operator::Gt, Value::Bool(false));
    assert!(
        matches!(
            clean_db.explain(q.clone()).expect("explain").scan,
            ScanType::SecondaryIndexRange { .. }
        ),
        "a Bool-only field must keep the index route"
    );
    assert_eq!(rows(&clean_db, q), vec!["b1"]);

    let (dm, mixed_db) = indexed("mixed-plan");
    assert!(
        matches!(
            mixed_db
                .explain(range_q(Operator::Gt, Value::Bool(true)))
                .expect("explain")
                .scan,
            ScanType::FullCollection
        ),
        "a field with Int/String rows must fall back to the verified sweep"
    );

    let _ = std::fs::remove_dir_all(&dc);
    let _ = std::fs::remove_dir_all(&dm);
}

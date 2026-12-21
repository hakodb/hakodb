//! #560: a numeric range over a field that holds BOTH `Int` and `Float`
//! keys must answer the sweep's rows, in the sweep's order.
//!
//! The index's key order groups by the TYPE TAG
//! (`src/index/index_key.rs`: `Bool < Int < Float < String`), while
//! `compare_values` compares `Int` and `Float` NUMERICALLY
//! (`src/query/filter.rs`: the numeric arms) and `Value::cmp` sorts the
//! two numeric types together. A field that holds both numeric types
//! therefore has an index whose order - and whose range bounds - disagree
//! with the semantic truth: a range claim over such a field answers the
//! wrong rows (the bounds are tag-scoped), and the ORDER BY the walk
//! serves is the tag order, not the numeric one.
//!
//! The indexed answer must equal the sweep's answer - the same rows in the
//! same order - for every numeric bound shape.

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
        "hako-560-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let db = Hako::open(&dir, cfg()).expect("open");
    (dir, db)
}

/// The mixed field: two Ints and two Floats.
fn seed(db: &Hako) {
    let rows: [(&str, Value); 4] = [
        ("i10", Value::Int(10)),
        ("f05", Value::Float(0.5)),
        ("f12", Value::Float(12.5)),
        ("i20", Value::Int(20)),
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
fn the_numeric_range_over_a_mixed_field_matches_the_sweep() {
    let (ds, scan_db) = scan("scan");
    let (di, idx_db) = indexed("idx");

    let shapes: [(Operator, Value, &[&str]); 5] = [
        (
            Operator::Gt,
            Value::Int(5),
            &["i10", "f12", "i20"],
        ),
        (
            Operator::Lt,
            Value::Int(15),
            &["f05", "i10", "f12"],
        ),
        (
            Operator::Gt,
            Value::Float(5.5),
            &["i10", "f12", "i20"],
        ),
        (
            Operator::Lt,
            Value::Float(15.5),
            &["f05", "i10", "f12"],
        ),
        (
            Operator::Between,
            Value::Array(vec![Value::Int(5), Value::Int(15)]),
            &["i10", "f12"],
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

/// The ORDER BY alone: the walk's tagged key order (the Int keys before
/// the Float keys) is not the numeric order.
#[test]
fn the_order_by_over_a_mixed_field_matches_the_sweep() {
    let (ds, scan_db) = scan("scan-order");
    let (di, idx_db) = indexed("idx-order");

    let q = || Query::new("recs").order_by("score", true);
    let truth = rows(&scan_db, q());
    assert_eq!(
        truth,
        vec!["f05", "i10", "f12", "i20"],
        "the sweep's truth: the numeric order"
    );
    let got = rows(&idx_db, q());
    assert_eq!(
        got, truth,
        "the indexed ORDER BY must be the numeric order, not the tag order"
    );

    let _ = std::fs::remove_dir_all(&ds);
    let _ = std::fs::remove_dir_all(&di);
}

/// The clean shape keeps the index route: an index that holds ONE numeric
/// type still serves the range, and only the mixed field falls back to
/// the sweep.
#[test]
fn the_clean_numeric_field_keeps_the_index_route() {
    let (dc, clean_db) = open("clean");
    for (id, score) in [("i10", 10i64), ("i20", 20), ("i30", 30)] {
        let mut d = HakoDoc::default();
        d.insert("score", Value::Int(score));
        clean_db.put("recs", id, &d).expect("put");
    }
    clean_db.create_index("recs", "score").expect("index");
    assert!(
        clean_db.await_quiescent(Duration::from_secs(60)),
        "the engine never went quiescent"
    );

    let q = range_q(Operator::Gt, Value::Int(5));
    assert!(
        matches!(
            clean_db.explain(q.clone()).expect("explain").scan,
            ScanType::SecondaryIndexRange { .. }
        ),
        "an Int-only field must keep the index route"
    );
    assert_eq!(rows(&clean_db, q), vec!["i10", "i20", "i30"]);

    let (dm, mixed_db) = indexed("mixed-plan");
    assert!(
        matches!(
            mixed_db
                .explain(range_q(Operator::Gt, Value::Int(5)))
                .expect("explain")
                .scan,
            ScanType::FullCollection
        ),
        "a mixed field must fall back to the verified sweep"
    );

    let _ = std::fs::remove_dir_all(&dc);
    let _ = std::fs::remove_dir_all(&dm);
}

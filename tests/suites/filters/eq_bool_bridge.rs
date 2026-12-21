//! #573: an `Eq` filter with a **Bool** value must not lose the
//! `Int(0)`/`Int(1)` rows the bool bridge accepts.
//!
//! The semantic compare (`compare_values`, `src/query/filter.rs`) reads a
//! Bool as 0/1 against an Int, so a stored `Int(1)` matches an
//! `Eq Bool(true)` filter. The exact-key route probes the filter's **own**
//! key - the Bool key - and the alternatives union (`numeric_alternatives`)
//! enumerates no numeric spelling for a Bool candidate, so the Int rows
//! vanish from the answer.
//!
//! The indexed answer must equal the sweep's answer - the same rows in the
//! same order - for every Bool-candidate shape, and a field that holds no
//! `Int(0)`/`Int(1)` key must keep the index route.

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
        "hako-573-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let db = Hako::open(&dir, cfg()).expect("open");
    (dir, db)
}

/// The mixed field: two Bools and the Int spellings of them (plus an Int
/// outside the bridge's window).
fn seed(db: &Hako) {
    let rows: [(&str, Value); 5] = [
        ("b0", Value::Bool(false)),
        ("b1", Value::Bool(true)),
        ("i0", Value::Int(0)),
        ("i1", Value::Int(1)),
        ("i5", Value::Int(5)),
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

fn eq_q(value: Value) -> Query {
    Query::new("recs")
        .where_filter("score", Operator::Eq, value)
        .order_by("score", true)
}

fn in_q(values: Vec<Value>) -> Query {
    Query::new("recs")
        .where_filter("score", Operator::In, Value::Array(values))
        .order_by("score", true)
}

/// The truth (the sweep) and the indexed answer must agree, row for row
/// and in the same order.
#[test]
fn the_bool_candidate_matches_the_sweep() {
    let (ds, scan_db) = scan("scan");
    let (di, idx_db) = indexed("idx");

    let shapes: [(Vec<Value>, &[&str]); 3] = [
        // The bridge: Bool(true) reads as 1, so the Int(1) row matches.
        (vec![Value::Bool(true)], &["b1", "i1"]),
        (vec![Value::Bool(false)], &["b0", "i0"]),
        (
            vec![Value::Bool(false), Value::Bool(true)],
            &["b0", "b1", "i0", "i1"],
        ),
    ];

    for (values, expected) in shapes {
        let q = if values.len() == 1 {
            eq_q(values[0].clone())
        } else {
            in_q(values.clone())
        };
        let truth = rows(&scan_db, q.clone());
        assert_eq!(truth, expected, "the sweep's truth for {:?}", values);
        let got = rows(&idx_db, q.clone());
        assert_eq!(
            got, truth,
            "the indexed answer must match the sweep for {:?}",
            values
        );
        // The aggregation lane shares the Eq claim: the count must be the
        // sweep's count.
        if values.len() == 1 {
            let count = |db: &Hako, value: Value| {
                db.execute_aggregation(eq_q(value).aggregate(AggregateOp::Count))
                    .expect("aggregate")
                    .get("count")
                    .copied()
                    .unwrap_or(-1.0)
            };
            assert_eq!(
                count(&idx_db, values[0].clone()),
                count(&scan_db, values[0].clone()),
                "the indexed count must match the sweep's for {:?}",
                values
            );
        }
    }

    let _ = std::fs::remove_dir_all(&ds);
    let _ = std::fs::remove_dir_all(&di);
}

/// The clean shape keeps the index route: a field that holds no Int(0) or
/// Int(1) key (here: only Bool keys) serves the candidate from the index.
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

    let q = eq_q(Value::Bool(true));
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
                .explain(eq_q(Value::Bool(true)))
                .expect("explain")
                .scan,
            ScanType::FullCollection
        ),
        "a field with Int(0)/Int(1) rows must fall back to the verified sweep"
    );

    let _ = std::fs::remove_dir_all(&dc);
    let _ = std::fs::remove_dir_all(&dm);
}

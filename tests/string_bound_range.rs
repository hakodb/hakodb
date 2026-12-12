//! #562: a range filter with a **String bound** on a field that holds
//! numeric keys must answer the sweep's rows.
//!
//! The index's key order groups by the type tag
//! (`src/index/index_key.rs`: `Bool < Int < Float < String`), while the
//! semantic compare bridges the numeric-string bound to the numeric rows
//! and the bool-like bound to the Bool rows (`src/query/filter.rs`). The
//! index's range is built in the **String** tag's group, so it cannot see
//! those rows: the answer is short (or empty).
//!
//! The indexed answer must equal the sweep's answer - the same rows in the
//! same order - for every String-bound shape.

use std::path::PathBuf;
use std::time::Duration;

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;

fn cfg() -> HakoConfig {
    HakoConfig {
        durability_mode: DurabilityMode::Manual,
        ..Default::default()
    }
}

fn open(tag: &str) -> (PathBuf, Hako) {
    let dir = std::env::temp_dir().join(format!(
        "hako-562-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let db = Hako::open(&dir, cfg()).expect("open");
    (dir, db)
}

/// The mixed field: an Int, a Bool and a numeric String. (No Float: the
/// Int/Float mix is #560's class, and its guard already sends that field
/// to the sweep.)
fn seed(db: &Hako) {
    let rows: [(&str, Value); 3] = [
        ("i10", Value::Int(10)),
        ("b1", Value::Bool(true)),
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

#[test]
fn the_string_bound_range_matches_the_sweep() {
    let (ds, scan_db) = scan("scan");
    let (di, idx_db) = indexed("idx");

    let shapes: [(Operator, Value, &[&str]); 3] = [
        // A numeric String bound bridges to the numeric rows.
        (Operator::Gt, Value::String("5".into()), &["i10"]),
        (
            Operator::Between,
            Value::Array(vec![Value::String("2".into()), Value::String("20".into())]),
            &["i10"],
        ),
        // A bool-like String bound bridges to the Bool rows.
        (Operator::Gte, Value::String("true".into()), &["b1"]),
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
    }

    let _ = std::fs::remove_dir_all(&ds);
    let _ = std::fs::remove_dir_all(&di);
}

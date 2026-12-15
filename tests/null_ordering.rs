//! #613 (#406 §2.8): the **NULL semantics** of the ordering operators -
//! `Gt` / `Gte` / `Lt` / `Lte` against `Value::Null`.
//!
//! The round is **documentation only** - it does not change the
//! comparator. The tests here **pin** the rule the documentation states,
//! so a later change to the comparator cannot drift away from the docs
//! silently:
//!
//! * a comparison against `Value::Null` falls through to the **type-weight**
//!   comparison, and `Null` carries the **lowest** weight - so
//!   `gt: null` matches every present, non-`Null` value, `gte: null`
//!   matches every present value (`Null` included), `lt: null` matches
//!   **nothing** and `lte: null` matches **only** the `Null` values;
//! * a **missing** field rejects every comparison (the unified-match
//!   rule);
//! * the **index** path answers the same rows as the sweep (the
//!   documented rule is the answer, whichever route serves it).

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;
use std::path::PathBuf;

fn dir(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-nullord-{}-{}-{}",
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
    Hako::open(
        path,
        HakoConfig {
            durability_mode: DurabilityMode::Manual,
            ..Default::default()
        },
    )
    .expect("open")
}

/// One row per type weight (plus a row with the field missing).
fn seed(db: &Hako) {
    let push = |id: &str, v: Value| {
        let mut doc = HakoDoc::default();
        doc.insert("v", v);
        db.put_owned("recs", id, doc).expect(id);
    };
    push("d01_null", Value::Null);
    push("d02_bool", Value::Bool(true));
    push("d03_int", Value::Int(1));
    push("d04_float", Value::Float(1.5));
    push("d05_timestamp", Value::Timestamp(7));
    push("d06_string", Value::String("a".into()));
    push(
        "d07_binary",
        Value::Binary(vec![1, 2, 3]),
    );
    push(
        "d08_reference",
        Value::Reference {
            collection: "recs".into(),
            doc_id: "d03_int".into(),
        },
    );
    push(
        "d09_array",
        Value::Array(vec![Value::Int(1)]),
    );
    push(
        "d10_map",
        Value::Map(vec![("k".into(), Value::Int(1))]),
    );
    // d11 has no `v` at all - a missing field.
    db.put_owned("recs", "d11_missing", HakoDoc::default())
        .expect("d11");
}

fn ids(db: &Hako, op: Operator) -> Vec<String> {
    let mut out: Vec<String> = db
        .query(Query::new("recs").where_filter("v", op, Value::Null))
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    out.sort();
    out
}

/// The documented rule, on the sweep.
#[test]
fn the_ordering_operators_compare_null_by_type_weight() {
    let d = dir("sweep");
    let db = open(&d);
    seed(&db);
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    // `Null` is the lowest weight: every other type is greater.
    assert_eq!(
        ids(&db, Operator::Gt),
        vec![
            "d02_bool",
            "d03_int",
            "d04_float",
            "d05_timestamp",
            "d06_string",
            "d07_binary",
            "d08_reference",
            "d09_array",
            "d10_map"
        ],
        "`gt: null` matches every present, non-Null value"
    );
    // `gte` adds the Null row itself.
    assert_eq!(
        ids(&db, Operator::Gte),
        vec![
            "d01_null",
            "d02_bool",
            "d03_int",
            "d04_float",
            "d05_timestamp",
            "d06_string",
            "d07_binary",
            "d08_reference",
            "d09_array",
            "d10_map"
        ],
        "`gte: null` matches every present value, Null included"
    );
    // Nothing is below the lowest weight.
    assert!(
        ids(&db, Operator::Lt).is_empty(),
        "`lt: null` matches nothing"
    );
    // Only the Null row itself is at (not below) the lowest weight.
    assert_eq!(
        ids(&db, Operator::Lte),
        vec!["d01_null"],
        "`lte: null` matches only the Null values"
    );
}

/// The documented rule is the answer whichever route serves it: the
/// index path must answer the same rows as the sweep.
#[test]
fn the_index_path_answers_the_same_rows() {
    let d = dir("index");
    let db = open(&d);
    seed(&db);
    db.create_index("recs", "v").expect("index");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    assert_eq!(
        ids(&db, Operator::Gt),
        vec![
            "d02_bool",
            "d03_int",
            "d04_float",
            "d05_timestamp",
            "d06_string",
            "d07_binary",
            "d08_reference",
            "d09_array",
            "d10_map"
        ],
        "`gt: null` answers the same rows with an index"
    );
    assert_eq!(
        ids(&db, Operator::Gte),
        vec![
            "d01_null",
            "d02_bool",
            "d03_int",
            "d04_float",
            "d05_timestamp",
            "d06_string",
            "d07_binary",
            "d08_reference",
            "d09_array",
            "d10_map"
        ],
        "`gte: null` answers the same rows with an index"
    );
    assert!(
        ids(&db, Operator::Lt).is_empty(),
        "`lt: null` answers the same rows with an index"
    );
    assert_eq!(
        ids(&db, Operator::Lte),
        vec!["d01_null"],
        "`lte: null` answers the same rows with an index"
    );
}

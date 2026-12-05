//! Regression (issue #424): an **array-valued filter** must not hit a
//! stale cached plan.
//!
//! The plan cache hashed a filter's `Array` value by its **discriminant
//! only**, so `In [1]` and `In [3]` hashed the same: the second query got
//! the first query's plan - with the first query's filter values - and
//! returned the wrong rows.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-pcarr-{}-{}-{}",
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

fn seed(db: &Hako) {
    for i in 0..5i64 {
        let mut doc = HakoDoc::default();
        doc.insert("score", Value::Int(i));
        db.put("records", &format!("r{i}"), &doc).expect("seed");
    }
}

fn ids(db: &Hako, op: Operator, values: Vec<Value>) -> Vec<String> {
    let q = Query::new("records").where_filter("score", op, Value::Array(values));
    let mut out: Vec<String> = db
        .query(q)
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    out.sort();
    out
}

/// Two `In` filters with different values, back to back (inside the
/// cache's TTL): the second one must not reuse the first one's plan.
#[test]
fn two_in_filters_do_not_share_a_plan() {
    let d = dir("in");
    let db = open(&d);
    seed(&db);
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    assert_eq!(ids(&db, Operator::In, vec![Value::Int(1)]), vec!["r1"]);
    assert_eq!(
        ids(&db, Operator::In, vec![Value::Int(3)]),
        vec!["r3"],
        "the second In must not answer with the first one's rows"
    );
    // A third one, back to the first value: the plan may be reused then
    // (the same shape and the same values), but the rows must be right.
    assert_eq!(ids(&db, Operator::In, vec![Value::Int(1)]), vec!["r1"]);
    // A wider filter, too.
    assert_eq!(
        ids(&db, Operator::In, vec![Value::Int(0), Value::Int(4)]),
        vec!["r0", "r4"]
    );

    let _ = std::fs::remove_dir_all(&d);
}

/// The same for `NotIn`.
#[test]
fn two_not_in_filters_do_not_share_a_plan() {
    let d = dir("notin");
    let db = open(&d);
    seed(&db);
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    assert_eq!(
        ids(&db, Operator::NotIn, vec![Value::Int(1)]),
        vec!["r0", "r2", "r3", "r4"]
    );
    assert_eq!(
        ids(&db, Operator::NotIn, vec![Value::Int(3)]),
        vec!["r0", "r1", "r2", "r4"],
        "the second NotIn must not answer with the first one's rows"
    );

    let _ = std::fs::remove_dir_all(&d);
}

/// The same with a **secondary index**: the index plan carries the
/// filter's values (the exact keys), so a stale plan answers with the
/// wrong collection's rows.
#[test]
fn two_in_filters_on_an_indexed_field_do_not_share_a_plan() {
    let d = dir("indexed");
    let db = open(&d);
    seed(&db);
    db.create_index("records", "score").expect("index");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    assert_eq!(ids(&db, Operator::In, vec![Value::Int(1)]), vec!["r1"]);
    assert_eq!(
        ids(&db, Operator::In, vec![Value::Int(3)]),
        vec!["r3"],
        "the second In must not answer with the first one's rows"
    );

    let _ = std::fs::remove_dir_all(&d);
}

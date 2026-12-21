//! #523: the plan-cache key must hash the **contents** of a Binary or Map
//! filter value.
//!
//! A Binary was hashed by its length and a Map by its discriminant only,
//! so two different values produced the SAME key: the second query ran the
//! first query's plan and answered the first query's rows.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;
use std::sync::Arc;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-plan-binary-map-{}-{}-{}",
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

/// One collection with a Binary field and a Map field.
fn open(tag: &str) -> Hako {
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(dir(tag), cfg).expect("open");

    // Two Binary values of the SAME LENGTH - the old hash keyed on the
    // length, so they collided.
    let mut d1 = HakoDoc::default();
    d1.insert("token", Value::Binary(b"abc".to_vec()));
    d1.insert("meta", Value::Map(vec![(Arc::from("a"), Value::Int(1))]));
    db.put("recs", "d1", &d1).expect("put d1");

    let mut d2 = HakoDoc::default();
    d2.insert("token", Value::Binary(b"xyz".to_vec()));
    d2.insert("meta", Value::Map(vec![(Arc::from("b"), Value::Int(2))]));
    db.put("recs", "d2", &d2).expect("put d2");

    // A Map with TWO entries - the order-sensitive case.
    let mut d3 = HakoDoc::default();
    d3.insert("meta", Value::Map(vec![
        (Arc::from("a"), Value::Int(1)),
        (Arc::from("b"), Value::Int(2)),
    ]));
    db.put("recs", "d3", &d3).expect("put d3");

    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));
    db
}

fn ids(db: &Hako, q: &Query) -> Vec<String> {
    let mut out: Vec<String> = db
        .query(q.clone())
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    out.sort();
    out
}

/// Two Binary values of the same length: the second query must not answer
/// the first query's rows.
#[test]
fn two_binary_values_do_not_share_a_plan() {
    let db = open("binary");
    let q1 = Query::new("recs").where_filter("token", Operator::Eq, Value::Binary(b"abc".to_vec()));
    let q2 = Query::new("recs").where_filter("token", Operator::Eq, Value::Binary(b"xyz".to_vec()));

    assert_eq!(ids(&db, &q1), vec!["d1".to_string()]);
    assert_eq!(ids(&db, &q2), vec!["d2".to_string()]);
}

/// Two Map values: the second query must not answer the first query's rows.
#[test]
fn two_map_values_do_not_share_a_plan() {
    let db = open("map");
    let q1 = Query::new("recs").where_filter(
        "meta",
        Operator::Eq,
        Value::Map(vec![(Arc::from("a"), Value::Int(1))]),
    );
    let q2 = Query::new("recs").where_filter(
        "meta",
        Operator::Eq,
        Value::Map(vec![(Arc::from("b"), Value::Int(2))]),
    );

    assert_eq!(ids(&db, &q1), vec!["d1".to_string()]);
    assert_eq!(ids(&db, &q2), vec!["d2".to_string()]);
}

/// The same value still hits the cached plan (the key did not change for
/// the unchanged shapes - the cursor/offset pages rely on it).
#[test]
fn the_same_binary_value_still_hits_the_cached_plan() {
    let db = open("same");
    let q = Query::new("recs").where_filter("token", Operator::Eq, Value::Binary(b"abc".to_vec()));
    assert_eq!(ids(&db, &q), vec!["d1".to_string()]);
    assert_eq!(ids(&db, &q), vec!["d1".to_string()]);
}

/// Two Maps with the same entries in a **different order** are different
/// values: the engine's Map equality is order-sensitive (`Value`'s `eq`,
/// its ordering and the codec all walk the entries in order), so they must
/// not share a plan - the second query must not be answered with the first
/// query's filter.
#[test]
fn two_map_values_with_the_same_entries_in_a_different_order_do_not_share_a_plan() {
    let db = open("map-order");
    let q1 = Query::new("recs").where_filter(
        "meta",
        Operator::Eq,
        Value::Map(vec![
            (Arc::from("a"), Value::Int(1)),
            (Arc::from("b"), Value::Int(2)),
        ]),
    );
    let q2 = Query::new("recs").where_filter(
        "meta",
        Operator::Eq,
        Value::Map(vec![
            (Arc::from("b"), Value::Int(2)),
            (Arc::from("a"), Value::Int(1)),
        ]),
    );

    assert_eq!(ids(&db, &q1), vec!["d3".to_string()]);
    assert_eq!(ids(&db, &q2), Vec::<String>::new());
}

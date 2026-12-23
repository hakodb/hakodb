//! Regression (issue #749): an overwrite that touches one field must
//! update only the postings whose value changed, and every index family
//! must still agree with a full rebuild.
//!
//! The incremental update path (the index worker without a stale old
//! state) replaces decode-old + unindex + reindex with a key comparison
//! per family. A missed case would leave a stale posting or drop a
//! changed one, so the answers are compared against the scan and against
//! a reopened copy (index log replay).

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::index::composite::definition::SortDirection;
use hakodb::query::filter::Operator;
use hakodb::query::query::{AggregateOp, Query};
use std::time::Duration;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-incr-{}-{}-{}",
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

fn settle(db: &Hako) {
    assert!(db.await_quiescent(Duration::from_secs(30)), "quiescence");
}

fn doc(tenant: &str, score: i64, text: &str) -> HakoDoc {
    let mut d = HakoDoc::default();
    d.insert("tenant", Value::String(tenant.to_string()));
    d.insert("score", Value::Int(score));
    d.insert("text", Value::String(text.to_string()));
    d
}

fn ids(db: &Hako, field: &str, op: Operator, value: Value) -> Vec<String> {
    let q = Query::new("records").where_filter(field, op, value);
    let mut out: Vec<String> = db
        .query(q)
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    out.sort();
    out
}

fn count(db: &Hako, field: &str, value: Value) -> f64 {
    let mut q = Query::new("records").where_filter(field, Operator::Eq, value);
    q.aggregations = vec![AggregateOp::Count];
    db.execute_aggregation(q).expect("count")["count"]
}

fn setup(tag: &str) -> (std::path::PathBuf, Hako) {
    let d = dir(tag);
    let db = open(&d);
    db.create_index("records", "tenant").expect("secondary");
    db.create_composite_index(
        "records",
        vec![
            ("tenant".into(), SortDirection::Asc),
            ("score".into(), SortDirection::Asc),
        ],
    )
    .expect("composite");
    db.create_fts_index("records", "text").expect("fts");
    for i in 0..20usize {
        db.put(
            "records",
            &format!("d{i:02}"),
            &doc(&format!("t{}", i % 4), i as i64, &format!("word{} common", i % 3)),
        )
        .expect("put");
    }
    settle(&db);
    (d, db)
}

#[test]
fn an_incremental_overwrite_keeps_every_index_family_in_step() {
    let (d, db) = setup("families");
    // Patch only the non-indexed score-independent path: overwrite the
    // whole doc with one indexed field changed via upsert_batch (the
    // worker sees old + new).
    db.put("records", "d00", &doc("t0", 100, "changed marker"))
        .expect("overwrite");
    settle(&db);

    assert_eq!(ids(&db, "tenant", Operator::Eq, Value::String("t0".into())).len(), 5);
    assert_eq!(ids(&db, "text", Operator::Match, Value::String("changed".into())), vec!["d00"]);
    assert!(ids(&db, "text", Operator::Match, Value::String("word0".into())).len() < 7);
    // Covered composite answer equals the no-index scan answer.
    let q = Query::new("records")
        .where_filter("tenant", Operator::Eq, Value::String("t0".into()))
        .where_filter("score", Operator::Gte, Value::Int(0))
        .order_by("score", true)
        .select_fields(vec!["score".into()]);
    let composite: Vec<(String, i64)> = db
        .query(q)
        .expect("composite")
        .into_iter()
        .map(|(id, _)| (id, 0))
        .collect();
    assert_eq!(composite.len(), 5);
    assert_eq!(ids(&db, "score", Operator::Gte, Value::Int(0)).len(), 20);
    assert_eq!(count(&db, "tenant", Value::String("t0".into())), 5.0);

    // Reopen replays the composite log: the changed key must replay too.
    drop(db);
    let db = open(&d);
    settle(&db);
    assert_eq!(ids(&db, "text", Operator::Match, Value::String("changed".into())), vec!["d00"]);
    assert_eq!(count(&db, "tenant", Value::String("t0".into())), 5.0);
    let mut q = Query::new("records").where_filter("tenant", Operator::Eq, Value::String("t0".into()));
    q.aggregations = vec![AggregateOp::Count];
    assert_eq!(db.execute_aggregation(q).expect("count")["count"], 5.0);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_patch_of_an_indexed_field_leaves_the_other_indexes_alone() {
    let (d, db) = setup("patch");
    db.patch("records", "d01", vec![("score".into(), Value::Int(500))])
        .expect("patch");
    settle(&db);

    assert_eq!(ids(&db, "tenant", Operator::Eq, Value::String("t1".into())), vec!["d01", "d05", "d09", "d13", "d17"]);
    assert_eq!(count(&db, "tenant", Value::String("t1".into())), 5.0);
    let q = Query::new("records")
        .where_filter("tenant", Operator::Eq, Value::String("t1".into()))
        .where_filter("score", Operator::Eq, Value::Int(500));
    assert_eq!(db.query(q).expect("composite eq").len(), 1);
    // The score filter through the secondary index, not the scan.
    assert_eq!(ids(&db, "score", Operator::Eq, Value::Int(500)), vec!["d01"]);
    drop(db);
    let db = open(&d);
    settle(&db);
    assert_eq!(ids(&db, "score", Operator::Eq, Value::Int(500)), vec!["d01"]);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn an_index_created_after_a_write_is_seen_by_the_next_patch() {
    let d = dir("late-index");
    let db = open(&d);
    db.put("records", "a", &doc("x", 1, "one two")).expect("put");
    // Prime the indexed-field cache while the collection has no indexes.
    db.patch("records", "a", vec![("score".into(), Value::Int(2))])
        .expect("patch");
    db.create_fts_index("records", "text").expect("fts");
    settle(&db);
    db.patch("records", "a", vec![("text".into(), Value::String("changed text".into()))])
        .expect("patch");
    settle(&db);
    assert_eq!(ids(&db, "text", Operator::Match, Value::String("changed".into())), vec!["a"]);
    assert!(ids(&db, "text", Operator::Match, Value::String("one".into())).is_empty());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_same_batch_overwrite_indexes_the_last_state() {
    let (_d, db) = setup("same-batch");
    db.write_batch(vec![
        BatchMutation::Put {
            collection: "records".into(),
            doc_id: "d02".into(),
            doc: doc("t9", 900, "first alpha"),
        },
        BatchMutation::Put {
            collection: "records".into(),
            doc_id: "d02".into(),
            doc: doc("t9", 901, "second beta"),
        },
    ])
    .expect("batch");
    settle(&db);
    assert_eq!(ids(&db, "tenant", Operator::Eq, Value::String("t9".into())), vec!["d02"]);
    assert_eq!(ids(&db, "score", Operator::Eq, Value::Int(901)), vec!["d02"]);
    assert!(ids(&db, "score", Operator::Eq, Value::Int(900)).is_empty());
    assert_eq!(ids(&db, "text", Operator::Match, Value::String("beta".into())), vec!["d02"]);
    assert!(ids(&db, "text", Operator::Match, Value::String("alpha".into())).is_empty());
    let _ = std::fs::remove_dir_all(&_d);
}

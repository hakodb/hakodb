//! Regression (issue #441): the delete path must not leave the secondary
//! posting of the **virtual fields** ("id"/"_time") behind.
//!
//! `IndexManager::remove_document` looked the value up with
//! `doc.get(field_name)`, but the virtual fields are not doc fields: the
//! insert path resolves them from the key and the metadata. So a deleted
//! doc kept its posting, and the **index-only aggregation** (which counts
//! the posting list without reading the documents) counted it.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::query::filter::Operator;
use hakodb::query::query::{AggregateOp, Query};
use std::time::Duration;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-del-posting-{}-{}-{}",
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

fn doc_with(name: &str) -> HakoDoc {
    let mut doc = HakoDoc::default();
    doc.insert("name", Value::String(name.to_string()));
    doc
}

fn count(db: &Hako, field: &str, value: Value) -> f64 {
    let mut q = Query::new("records").where_filter(field, Operator::Eq, value);
    q.aggregations = vec![AggregateOp::Count];
    db.execute_aggregation(q).expect("count")["count"]
}

fn ids(db: &Hako, field: &str, value: Value) -> Vec<String> {
    let q = Query::new("records").where_filter(field, Operator::Eq, value);
    let mut out: Vec<String> = db
        .query(q)
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    out.sort();
    out
}

/// The virtual field "_time": the delete path must drop the posting the
/// insert path created (the index-only count trusted the posting list).
#[test]
fn a_deleted_doc_leaves_no_time_posting() {
    let d = dir("time");
    let db = open(&d);
    // The index first: the live write path then indexes the virtual field
    // (the backfill of a virtual field is a separate gap - #445).
    db.create_index("records", "_time").expect("index");
    db.put("records", "r2", &doc_with("mango")).expect("put");
    settle(&db);

    // The doc's logical time (the insert path indexed it from the
    // metadata, not from a doc field).
    let time = db.get("records", "r2").expect("get").expect("live")._time;
    assert_eq!(
        count(&db, "_time", Value::Int(time)),
        1.0,
        "the posting must be there before the delete"
    );

    db.delete("records", "r2").expect("delete");
    settle(&db);

    assert_eq!(
        count(&db, "_time", Value::Int(time)),
        0.0,
        "the deleted doc must not be counted under its _time"
    );
    assert!(
        ids(&db, "_time", Value::Int(time)).is_empty(),
        "the row path must not see the deleted doc either"
    );
}

/// The virtual field "id": the posting lives under the doc's own key.
#[test]
fn a_deleted_doc_leaves_no_id_posting() {
    let d = dir("id");
    let db = open(&d);
    db.create_index("records", "id").expect("index");
    db.put("records", "r2", &doc_with("mango")).expect("put");
    settle(&db);

    assert_eq!(
        count(&db, "id", Value::String("r2".into())),
        1.0,
        "the posting must be there before the delete"
    );

    db.delete("records", "r2").expect("delete");
    settle(&db);

    assert_eq!(
        count(&db, "id", Value::String("r2".into())),
        0.0,
        "the deleted doc must not be counted under its id"
    );
}

/// The ordinary fields keep working (the removal mirrors the insertion on
/// every field, virtual or not).
#[test]
fn a_deleted_doc_leaves_no_field_posting() {
    let d = dir("field");
    let db = open(&d);
    db.create_index("records", "name").expect("index");
    db.put("records", "r2", &doc_with("mango")).expect("put");
    settle(&db);

    assert_eq!(
        count(&db, "name", Value::String("mango".into())),
        1.0,
        "the posting must be there before the delete"
    );

    db.delete("records", "r2").expect("delete");
    settle(&db);

    assert_eq!(
        count(&db, "name", Value::String("mango".into())),
        0.0,
        "the deleted doc must not be counted under its field"
    );
}

/// A secondary index on a **virtual field**, created AFTER the docs, must
/// still find them (#446): the create-time backfill filtered the documents
/// with `doc.get(field)`, but the virtual fields are not doc fields - they
/// resolve from the key and the metadata. The filter dropped every
/// document, so the index came up empty (the live write path had it right
/// for the docs written after the index).
#[test]
fn a_virtual_field_index_created_after_the_docs_finds_them() {
    let d = dir("virtual-backfill");
    let db = open(&d);
    db.put("records", "r2", &doc_with("mango")).expect("put");
    settle(&db);
    let time = db.get("records", "r2").expect("get").expect("live")._time;

    // The indexes come AFTER the docs: the backfill must carry them.
    db.create_index("records", "id").expect("index");
    db.create_index("records", "_time").expect("index");
    settle(&db);

    assert_eq!(
        count(&db, "id", Value::String("r2".into())),
        1.0,
        "the backfill must index the doc under its id"
    );
    assert_eq!(
        count(&db, "_time", Value::Int(time)),
        1.0,
        "the backfill must index the doc under its _time"
    );
    assert_eq!(
        ids(&db, "id", Value::String("r2".into())),
        vec!["r2".to_string()],
        "the row path must find the doc too"
    );
    assert_eq!(
        ids(&db, "_time", Value::Int(time)),
        vec!["r2".to_string()],
        "the row path must find the doc under its _time too"
    );
}

/// A reopened database must not resurrect the posting either (the RAM
/// index snapshot carries the in-memory postings).
#[test]
fn a_reopen_does_not_bring_the_deleted_posting_back() {
    let d = dir("reopen");
    {
        let db = open(&d);
        db.create_index("records", "id").expect("index");
        db.put("records", "r2", &doc_with("mango")).expect("put");
        settle(&db);
        db.delete("records", "r2").expect("delete");
        settle(&db);
    } // the drop writes the RAM index snapshot

    let db = open(&d);
    settle(&db);

    assert_eq!(
        count(&db, "id", Value::String("r2".into())),
        0.0,
        "the deleted doc must not come back with the snapshot"
    );
}

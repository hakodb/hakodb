//! Regression (issue #442): a patch to an FTS-indexed field must
//! re-index the document.
//!
//! The write path has two patch shapes: the fast path (the patched fields
//! are not indexed -> the doc is patched in place, no re-index) and the
//! slow path (an indexed field is patched -> the doc is merged and
//! re-indexed). The "is this field indexed?" set missed the **FTS**
//! fields, so a patch to an FTS field took the fast path: the inverted
//! index kept the OLD text and the FTS query still matched the doc that
//! no longer carries the word.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;
use std::time::Duration;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-patch-fts-{}-{}-{}",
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

fn doc_with(text: &str) -> HakoDoc {
    let mut doc = HakoDoc::default();
    doc.insert("text", Value::String(text.to_string()));
    doc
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

/// The patch must move the document in the inverted index: the old text
/// stops matching, the new text matches.
#[test]
fn a_patched_fts_field_is_reindexed() {
    let d = dir("reindex");
    let db = open(&d);
    db.create_fts_index("records", "text").expect("fts");
    db.put("records", "r2", &doc_with("mango apple")).expect("put");
    settle(&db);

    assert_eq!(
        ids(&db, "text", Operator::Match, Value::String("mango".into())),
        vec!["r2"],
        "the text must match before the patch"
    );

    db.patch(
        "records",
        "r2",
        vec![("text".into(), Value::String("banana".into()))],
    )
    .expect("patch");
    settle(&db);

    assert!(
        ids(&db, "text", Operator::Match, Value::String("mango".into())).is_empty(),
        "the old text must not match after the patch"
    );
    assert_eq!(
        ids(&db, "text", Operator::Match, Value::String("banana".into())),
        vec!["r2"],
        "the new text must match after the patch"
    );
}

/// The prefix lane shares the posting list: the old prefix must go too.
#[test]
fn a_patched_fts_field_leaves_no_old_prefix() {
    let d = dir("prefix");
    let db = open(&d);
    db.create_fts_index("records", "text").expect("fts");
    db.put("records", "r2", &doc_with("indomie goreng")).expect("put");
    settle(&db);

    db.patch(
        "records",
        "r2",
        vec![("text".into(), Value::String("soto ayam".into()))],
    )
    .expect("patch");
    settle(&db);

    assert!(
        ids(
            &db,
            "text",
            Operator::MatchPrefix,
            Value::String("indo".into())
        )
        .is_empty(),
        "the old prefix must not match after the patch"
    );
    assert_eq!(
        ids(
            &db,
            "text",
            Operator::MatchPrefix,
            Value::String("soto".into())
        ),
        vec!["r2"],
        "the new prefix must match after the patch"
    );
}

/// A patch to a field that is NOT indexed keeps the cheap in-place path
/// (the doc stays, the FTS does not change).
#[test]
fn a_patched_plain_field_does_not_touch_the_fts() {
    let d = dir("plain");
    let db = open(&d);
    db.create_fts_index("records", "text").expect("fts");
    let mut doc = HakoDoc::default();
    doc.insert("text", Value::String("mango".into()));
    doc.insert("note", Value::String("first".into()));
    db.put("records", "r2", &doc).expect("put");
    settle(&db);

    db.patch(
        "records",
        "r2",
        vec![("note".into(), Value::String("second".into()))],
    )
    .expect("patch");
    settle(&db);

    assert_eq!(
        ids(&db, "text", Operator::Match, Value::String("mango".into())),
        vec!["r2"],
        "the FTS must still match the untouched text"
    );
    let q = Query::new("records").where_eq("note", Value::String("second".into()));
    let rows = db.query(q).expect("query");
    assert_eq!(rows.len(), 1, "the patched field must be there");
}

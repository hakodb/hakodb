//! The index-only id collection must not answer an **unindexed** field
//! (#584).
//!
//! `patch_where` / `delete_where` collect the matching ids from the
//! secondary indexes when the filter is an `Eq`/`In` shape. When the
//! filtered field has **no** secondary index, the lookup answers `None`
//! (not an empty posting list), so the scan path answers the shape.
//! The old code treated the missing index as an empty contribution: the
//! union stayed empty and the call answered `0`, and the documents were
//! never touched.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;
use std::time::Duration;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!("hako-unindexed-eq-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    p
}

fn open(d: &std::path::Path) -> Hako {
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(d, cfg).expect("open");
    for (id, name) in [("b", "b"), ("c", "c"), ("d", "d")] {
        let mut doc = HakoDoc::default();
        doc.insert("name", Value::String(name.into()));
        db.put("t", id, &doc).expect("put");
    }
    assert!(db.await_quiescent(Duration::from_secs(30)));
    db
}

fn eq_name(name: &str) -> Query {
    Query::new("t").where_filter("name", Operator::Eq, Value::String(name.into()))
}

/// The regression: the delete on an **unindexed** field answers 0 and
/// touches nothing. It must delete the matching document.
#[test]
fn the_delete_where_on_an_unindexed_field_deletes_the_matching_document() {
    let d = dir("delete");
    let db = open(&d);
    let n = db.delete_where(eq_name("b")).expect("delete");
    assert_eq!(n, 1, "the matching document must be deleted");
    assert!(db.get("t", "b").expect("get").is_none());
    assert!(db.get("t", "c").expect("get").is_some());
    let _ = std::fs::remove_dir_all(&d);
}

/// The same for the hard delete.
#[test]
fn the_hard_delete_on_an_unindexed_field_deletes_the_matching_document() {
    let d = dir("hard");
    let db = open(&d);
    let n = db.delete_where_hard(eq_name("b")).expect("hard delete");
    assert_eq!(n, 1, "the matching document must be deleted");
    assert!(db.get("t", "b").expect("get").is_none());
    assert!(db.get("t", "c").expect("get").is_some());
    let _ = std::fs::remove_dir_all(&d);
}

/// The same for the patch.
#[test]
fn the_patch_where_on_an_unindexed_field_patches_the_matching_document() {
    let d = dir("patch");
    let db = open(&d);
    let n = db
        .patch_where(eq_name("b"), vec![("name".into(), Value::String("patched".into()))])
        .expect("patch");
    assert_eq!(n, 1, "the matching document must be patched");
    let doc = db.get("t", "b").expect("get").expect("the document");
    assert_eq!(doc.get("name"), Some(&Value::String("patched".into())));
    let other = db.get("t", "c").expect("get").expect("the document");
    assert_eq!(other.get("name"), Some(&Value::String("c".into())));
    let _ = std::fs::remove_dir_all(&d);
}

/// The `In` shape on an unindexed field answers too.
#[test]
fn the_in_shape_on_an_unindexed_field_answers() {
    let d = dir("in");
    let db = open(&d);
    let query = Query::new("t").where_filter(
        "name",
        Operator::In,
        Value::Array(vec![Value::String("b".into()), Value::String("d".into())]),
    );
    let n = db.delete_where(query).expect("delete");
    assert_eq!(n, 2, "the matching documents must be deleted");
    assert!(db.get("t", "b").expect("get").is_none());
    assert!(db.get("t", "d").expect("get").is_none());
    assert!(db.get("t", "c").expect("get").is_some());
    let _ = std::fs::remove_dir_all(&d);
}

/// The **indexed** path is unchanged: the same delete answers the same
/// count from the index.
#[test]
fn the_indexed_path_still_answers_from_the_index() {
    let d = dir("indexed");
    let db = open(&d);
    db.create_index("t", "name").expect("index");
    assert!(db.await_quiescent(Duration::from_secs(30)));
    let n = db.delete_where(eq_name("b")).expect("delete");
    assert_eq!(n, 1, "the indexed path answers the same count");
    assert!(db.get("t", "b").expect("get").is_none());
    assert!(db.get("t", "c").expect("get").is_some());
    let _ = std::fs::remove_dir_all(&d);
}

/// #701: the index's keys are **type-tagged** (an `Int(42)` and a
/// `Float(42.0)` are different keys), but the compare joins the numeric
/// types - so a bound that spells the number differently must still find
/// the document. The lane that probes only the bound's own key answers a
/// **partial** match set, and its "no match" is a wrong answer: the
/// mutation silently does not happen.
#[test]
fn the_cross_type_numeric_bound_finds_the_document() {
    let d = dir("cross-type");
    let db = open(&d);
    db.create_index("t", "serial").expect("index");
    let mut doc = HakoDoc::default();
    doc.insert("serial", Value::Int(42));
    db.put("t", "b", &doc).expect("put");
    assert!(db.await_quiescent(Duration::from_secs(30)));

    // The patch: the float spelling of the stored int.
    let n = db
        .patch_where(
            Query::new("t").where_filter("serial", Operator::Eq, Value::Float(42.0)),
            vec![("name".into(), Value::String("patched".into()))],
        )
        .expect("patch");
    assert_eq!(n, 1, "the matching document must be patched");
    let doc = db.get("t", "b").expect("get").expect("the document");
    assert_eq!(doc.get("name"), Some(&Value::String("patched".into())));

    // The delete: the same bound, the other lane.
    let n = db
        .delete_where(Query::new("t").where_filter("serial", Operator::Eq, Value::Float(42.0)))
        .expect("delete");
    assert_eq!(n, 1, "the matching document must be deleted");
    assert!(db.get("t", "b").expect("get").is_none());
    let _ = std::fs::remove_dir_all(&d);
}

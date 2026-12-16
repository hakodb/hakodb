//! The full-path nested document family (#637).
//!
//! The canonical nested collection name carries **every** segment
//! (`{parent}/{doc_id}/{subcollection}`), so two parents can never collide:
//! the legacy derivation (`{doc_id}/{subcollection}`, the parent ignored)
//! cannot happen through this family.

use hakodb::config::HakoConfig;
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::error::ErrorKind;
use hakodb::query::query::Query;

fn tmp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("nested-family-{}-{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn doc(code: &str) -> HakoDoc {
    let mut d = HakoDoc::default();
    d.insert("code", Value::String(code.into()));
    d
}

/// The name is the full path, and the segments are validated.
#[test]
fn the_name_is_the_full_path_and_the_segments_are_validated() {
    assert_eq!(
        Hako::nested_collection("posts", "abc", "revisions").unwrap(),
        "posts/abc/revisions"
    );
    // An empty segment is refused.
    for (parent, doc_id, sub) in [("", "abc", "revisions"), ("posts", "", "revisions"), ("posts", "abc", "")] {
        let err = Hako::nested_collection(parent, doc_id, sub).unwrap_err();
        assert!(
            matches!(err.kind(), ErrorKind::Generic),
            "the empty segment must be refused: {err:?}"
        );
    }
    // A segment carrying `/` is refused - the name cannot escape its shape.
    for (parent, doc_id, sub) in [
        ("post/s", "abc", "revisions"),
        ("posts", "a/b", "revisions"),
        ("posts", "abc", "rev/isions"),
    ] {
        let err = Hako::nested_collection(parent, doc_id, sub).unwrap_err();
        assert!(
            matches!(err.kind(), ErrorKind::Generic),
            "the slash segment must be refused: {err:?}"
        );
    }
}

/// The isolation: two parents' nested collections hold their own
/// documents (the legacy derivation's collision cannot happen).
#[test]
fn the_two_parents_nested_collections_are_isolated() {
    let dir = tmp_dir("isolation");
    let db = Hako::open(&dir, HakoConfig::default()).unwrap();
    db.put_nested_document("posts", "abc", "revisions", "r1", &doc("P")).unwrap();
    db.put_nested_document("comments", "abc", "revisions", "r1", &doc("C")).unwrap();

    let post = db
        .get_nested_document("posts", "abc", "revisions", "r1")
        .unwrap()
        .expect("the post's revision");
    let comment = db
        .get_nested_document("comments", "abc", "revisions", "r1")
        .unwrap()
        .expect("the comment's revision");
    assert_eq!(post.get("code"), Some(&Value::String("P".into())));
    assert_eq!(comment.get("code"), Some(&Value::String("C".into())));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The round trip: write through the helper, read it back through the
/// helper **and** through the plain query on the full-path name.
#[test]
fn the_round_trip_answers_through_the_helper_and_the_query() {
    let dir = tmp_dir("round-trip");
    let db = Hako::open(&dir, HakoConfig::default()).unwrap();
    db.put_nested_document("posts", "abc", "revisions", "r1", &doc("X1")).unwrap();
    db.put_nested_document("posts", "abc", "revisions", "r2", &doc("X2")).unwrap();

    let got = db
        .get_nested_document("posts", "abc", "revisions", "r1")
        .unwrap()
        .expect("the document");
    assert_eq!(got.get("code"), Some(&Value::String("X1".into())));

    let mut ids: Vec<String> = db
        .query(Query::new("posts/abc/revisions"))
        .unwrap()
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    ids.sort();
    assert_eq!(ids, vec!["r1".to_string(), "r2".to_string()]);

    // The query entry point: the engine's own query, over the nested
    // collection.
    let mut ids: Vec<String> = db
        .query_nested(
            "posts",
            "abc",
            "revisions",
            Query::new("ignored").where_eq("code", Value::String("X2".into())),
        )
        .unwrap()
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    ids.sort();
    assert_eq!(ids, vec!["r2".to_string()]);

    // The delete: the soft delete, exactly like `delete`.
    db.delete_nested_document("posts", "abc", "revisions", "r1").unwrap();
    assert!(db
        .get_nested_document("posts", "abc", "revisions", "r1")
        .unwrap()
        .is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A missing document answers `None`, exactly like `get`.
#[test]
fn a_missing_document_answers_none() {
    let dir = tmp_dir("missing");
    let db = Hako::open(&dir, HakoConfig::default()).unwrap();
    assert!(db
        .get_nested_document("posts", "abc", "revisions", "nope")
        .unwrap()
        .is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

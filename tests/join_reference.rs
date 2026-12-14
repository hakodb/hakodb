//! #605 (study #409 stage 3): the **reference join** - the outer row's
//! reference field joined with the document it points at.
//!
//! The contract:
//! * the outer row's field holds a `Value::Reference { collection,
//!   doc_id }`; the inner row is the referenced document;
//! * a reference to **another collection** is not a match (the inner side
//!   of a join is a named collection);
//! * a **deleted target** is not a match (the reference is the outer
//!   row's current value - there is no stale edge here);
//! * a value that is not a reference is not a match;
//! * the **LIMIT/OFFSET count the joined rows**, not the outer rows;
//! * the inner fields can be narrowed.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::query::join::Join;
use hakodb::query::query::Query;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-join-ref-{}-{}-{}",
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

/// Three authors and three books: `b1` and `b2` point at `a1`, `b3` at
/// `a2`. `b4` points at a **deleted** author, `b5` at an author in
/// **another collection**, `b6` holds no reference at all.
fn open(tag: &str) -> (std::path::PathBuf, Hako) {
    let d = dir(tag);
    let cfg = HakoConfig {
        durability_mode: DurabilityMode::Manual,
        ..Default::default()
    };
    let db = Hako::open(&d, cfg).expect("open");
    for (id, name) in [("a1", "Ada"), ("a2", "Bob"), ("a3", "Cy")] {
        let mut doc = HakoDoc::default();
        doc.insert("name", Value::String(name.into()));
        db.put("authors", id, &doc).expect("author");
    }
    let mut other = HakoDoc::default();
    other.insert("name", Value::String("Dee".into()));
    db.put("editors", "e1", &other).expect("editor");

    for (id, target) in [
        ("b1", Some(("authors", "a1"))),
        ("b2", Some(("authors", "a1"))),
        ("b3", Some(("authors", "a2"))),
        ("b4", Some(("authors", "gone"))),
        ("b5", Some(("editors", "e1"))),
        ("b6", None),
    ] {
        let mut doc = HakoDoc::default();
        doc.insert("title", Value::String(format!("book {id}")));
        if let Some((collection, doc_id)) = target {
            doc.insert(
                "author_ref",
                Value::Reference {
                    collection: collection.into(),
                    doc_id: doc_id.into(),
                },
            );
        }
        db.put("books", id, &doc).expect("book");
    }
    (d, db)
}

/// The reference join answers the matched pairs; the unmatched outer rows
/// contribute nothing.
#[test]
fn the_reference_join_returns_the_matched_pairs() {
    let (d, db) = open("matched");

    let rows = db
        .join_references(
            Query::new("books"),
            Join::by_reference("authors", "author_ref"),
        )
        .expect("join");
    assert_eq!(rows.len(), 3, "b1, b2 -> a1 and b3 -> a2: {rows:?}");
    // The joined rows follow the OUTER query's order (the engine's scan
    // order, not the insertion order).
    let outer_ids: Vec<String> = db
        .query(Query::new("books"))
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let expected: Vec<String> = outer_ids
        .into_iter()
        .filter(|id| ["b1", "b2", "b3"].contains(&id.as_str()))
        .collect();
    assert_eq!(
        rows.iter().map(|r| r.outer_id.clone()).collect::<Vec<_>>(),
        expected,
        "the outer rows keep their order"
    );
    let mut inner_ids: Vec<&str> = rows.iter().map(|r| r.inner_id.as_str()).collect();
    inner_ids.sort_unstable();
    assert_eq!(inner_ids, vec!["a1", "a1", "a2"]);
    assert_eq!(
        rows[0].inner.get("name"),
        Some(&Value::String("Ada".into())),
        "the inner row is the referenced document"
    );

    let _ = std::fs::remove_dir_all(&d);
}

/// A reference to **another collection** is not a match: the inner side of
/// a join is a named collection.
#[test]
fn a_reference_to_another_collection_is_not_a_match() {
    let (d, db) = open("other-collection");

    let rows = db
        .join_references(
            Query::new("books"),
            Join::by_reference("authors", "author_ref"),
        )
        .expect("join");
    assert!(
        rows.iter().all(|r| r.outer_id != "b5"),
        "the editor reference must not join the authors: {rows:?}"
    );

    // The same row joins its own collection.
    let rows = db
        .join_references(
            Query::new("books"),
            Join::by_reference("editors", "author_ref"),
        )
        .expect("join");
    assert_eq!(rows.len(), 1, "only the editor reference: {rows:?}");
    assert_eq!(rows[0].outer_id, "b5");

    let _ = std::fs::remove_dir_all(&d);
}

/// A **deleted target** is not a match.
#[test]
fn a_deleted_target_is_not_a_match() {
    let (d, db) = open("deleted");

    db.delete("authors", "a1").expect("delete");
    let rows = db
        .join_references(
            Query::new("books"),
            Join::by_reference("authors", "author_ref"),
        )
        .expect("join");
    assert_eq!(rows.len(), 1, "only the live target: {rows:?}");
    assert_eq!(rows[0].outer_id, "b3");

    let _ = std::fs::remove_dir_all(&d);
}

/// A value that is not a reference is not a match.
#[test]
fn a_value_that_is_not_a_reference_is_not_a_match() {
    let (d, db) = open("not-a-reference");

    let mut doc = HakoDoc::default();
    doc.insert("author_ref", Value::String("a1".into()));
    db.put("books", "b7", &doc).expect("book");

    let rows = db
        .join_references(
            Query::new("books"),
            Join::by_reference("authors", "author_ref"),
        )
        .expect("join");
    assert!(
        rows.iter().all(|r| r.outer_id != "b7"),
        "a plain string is not a reference: {rows:?}"
    );

    let _ = std::fs::remove_dir_all(&d);
}

/// The LIMIT/OFFSET count the **joined** rows, not the outer rows.
#[test]
fn the_reference_join_limit_and_offset_cut_the_joined_rows() {
    let (d, db) = open("limit");

    let page = db
        .join_references(
            Query::new("books").limit(2),
            Join::by_reference("authors", "author_ref"),
        )
        .expect("join");
    assert_eq!(page.len(), 2, "the limit cuts the joined rows: {page:?}");

    let offset = db
        .join_references(
            Query::new("books").offset(1).limit(1),
            Join::by_reference("authors", "author_ref"),
        )
        .expect("join");
    assert_eq!(offset.len(), 1, "the offset eats a joined row");
    let all = db
        .join_references(
            Query::new("books"),
            Join::by_reference("authors", "author_ref"),
        )
        .expect("join");
    assert_eq!(
        offset[0].outer_id, all[1].outer_id,
        "the offset page is the second joined row"
    );

    let _ = std::fs::remove_dir_all(&d);
}

/// The inner fields can be narrowed: the joined row keeps only the fields
/// the caller asked for.
#[test]
fn the_reference_join_narrows_the_inner_fields() {
    let (d, db) = open("fields");

    let mut doc = HakoDoc::default();
    doc.insert("name", Value::String("Ada".into()));
    doc.insert("secret", Value::String("hidden".into()));
    db.put("authors", "a1", &doc).expect("author");

    let rows = db
        .join_references(
            Query::new("books"),
            Join::by_reference("authors", "author_ref").with_fields(&["name"]),
        )
        .expect("join");
    assert!(!rows.is_empty());
    let first = &rows[0].inner;
    assert!(first.get("name").is_some(), "the asked-for field is there");
    assert!(first.get("secret").is_none(), "the other field is dropped");

    let _ = std::fs::remove_dir_all(&d);
}

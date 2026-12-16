//! The collection listing: the **leaf** collection names (#635).
//!
//! A collection can live under a nested path (`u1/orders`, the shape
//! `put_subdocument` derives), so the listing walks the collection tree
//! and reports the full path of every collection directory. An internal
//! path segment (`u1`) is not a collection and must not be reported.

use hakodb::config::HakoConfig;
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;

fn tmp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("list-collections-{}-{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn doc() -> HakoDoc {
    let mut d = HakoDoc::default();
    d.insert("item", Value::String("x".into()));
    d
}

/// The regression: the old code answered `u1` (the top-level directory
/// name); the listing answers the leaf name `u1/orders`.
#[test]
fn the_listing_reports_the_nested_collection_under_its_full_path() {
    let dir = tmp_dir("nested");
    let db = Hako::open(&dir, HakoConfig::default()).unwrap();
    db.put_subdocument("users", "u1", "orders", "o1", &doc()).unwrap();
    db.put("posts", "p1", &doc()).unwrap();

    let listed = db.list_collections().unwrap();
    assert_eq!(
        listed,
        vec!["posts".to_string(), "u1/orders".to_string()],
        "the nested collection must be listed under its full path"
    );
}

/// The internal path segment (`u1`) must never be reported - not before
/// a restart, and not after one (an older listing opened `u1` as a
/// collection, which leaves an empty storage directory behind).
#[test]
fn the_listing_never_reports_an_internal_path_segment() {
    let dir = tmp_dir("restart");
    {
        let db = Hako::open(&dir, HakoConfig::default()).unwrap();
        db.put_subdocument("users", "u1", "orders", "o1", &doc()).unwrap();
        assert_eq!(
            db.list_collections().unwrap(),
            vec!["u1/orders".to_string()],
            "the internal segment must not be listed"
        );
    }
    {
        let db = Hako::open(&dir, HakoConfig::default()).unwrap();
        assert_eq!(
            db.list_collections().unwrap(),
            vec!["u1/orders".to_string()],
            "the internal segment must not be listed after a restart either"
        );
    }
}

/// A real collection that has a nested collection under it stays
/// visible: `posts` is a collection, `posts/abc/revisions` is another
/// one - two names, not one.
#[test]
fn a_collection_with_a_nested_collection_keeps_both_names() {
    let dir = tmp_dir("mixed");
    let db = Hako::open(&dir, HakoConfig::default()).unwrap();
    db.put("posts", "p1", &doc()).unwrap();
    db.put("posts/abc/revisions", "r1", &doc()).unwrap();
    db.put("a/b/c", "x1", &doc()).unwrap();

    let listed = db.list_collections().unwrap();
    assert_eq!(
        listed,
        vec![
            "a/b/c".to_string(),
            "posts".to_string(),
            "posts/abc/revisions".to_string(),
        ],
        "the listing must be sorted and free of duplicates"
    );
    // The names are the engine's own collection names: the nested
    // collection is readable under the listed name.
    assert!(db.get("posts/abc/revisions", "r1").unwrap().is_some());
    assert!(db.get("a/b/c", "x1").unwrap().is_some());
}

/// The internal directories stay excluded (`_`-prefixed, `snapshots`).
#[test]
fn the_listing_excludes_the_internal_directories() {
    let dir = tmp_dir("internal");
    let db = Hako::open(&dir, HakoConfig::default()).unwrap();
    db.put("posts", "p1", &doc()).unwrap();
    // The engine's own internal directories are there already
    // (`_indices`, `__hako_softdel`); add the other excluded shapes.
    std::fs::create_dir_all(dir.join("_hidden")).unwrap();
    std::fs::create_dir_all(dir.join("snapshots")).unwrap();

    let listed = db.list_collections().unwrap();
    assert_eq!(listed, vec!["posts".to_string()]);
}

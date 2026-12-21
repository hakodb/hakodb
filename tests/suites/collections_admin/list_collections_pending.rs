//! The collection listing: a collection whose documents are **pending**
//! (#655).
//!
//! The listing decides "does this directory hold data of its own?" by the
//! storage files' sizes - but a write that is still in the write queue has
//! not reached the files yet, so the files are empty. A directory that
//! holds a nested collection and no (flushed) data of its own is a path
//! segment, so the listing hid the collection.
//!
//! The engine knows the documents: the open shard's RAM index holds them.
//! So the listing reports the collection - deterministically, without
//! waiting for the group commit.

use hakodb::config::HakoConfig;
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;

fn tmp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("list-pending-{}-{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn doc() -> HakoDoc {
    let mut d = HakoDoc::default();
    d.insert("item", Value::String("x".into()));
    d
}

/// The regression: the collection's write is still pending (the files are
/// empty), so the listing hid it - the answer depended on the flush
/// timing.
#[test]
fn the_listing_reports_a_collection_whose_write_is_pending() {
    let dir = tmp_dir("pending");
    let db = Hako::open(&dir, HakoConfig::default()).unwrap();
    db.put("posts", "p1", &doc()).unwrap();
    db.put("posts/abc/revisions", "r1", &doc()).unwrap();

    // The files are still empty - the group commit has not flushed yet.
    // (The assertion is the point: the listing must not depend on it.)
    let listed = db.list_collections().unwrap();
    assert_eq!(
        listed,
        vec![
            "posts".to_string(),
            "posts/abc/revisions".to_string(),
        ],
        "the pending collection must be listed"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The empty artifact stays hidden: the recovery opens the intermediate
/// `u1` as a collection, and that shard holds no documents.
#[test]
fn the_listing_still_hides_the_empty_artifact() {
    let dir = tmp_dir("artifact");
    {
        let db = Hako::open(&dir, HakoConfig::default()).unwrap();
        db.put_subdocument("users", "u1", "orders", "o1", &doc()).unwrap();
    }
    {
        // The restart opens `u1` as a collection (the empty artifact).
        let db = Hako::open(&dir, HakoConfig::default()).unwrap();
        assert_eq!(
            db.list_collections().unwrap(),
            vec!["u1/orders".to_string()],
            "the empty artifact must not be listed"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

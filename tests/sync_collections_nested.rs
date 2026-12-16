//! The sync enumeration: the nested collection is enumerated under its
//! **full path** (#644).
//!
//! The enumeration every sync protocol uses (`cloud_sync`, `socket_sync`,
//! `net_sync`) reads the root directory one level deep, so a nested
//! collection (`u1/orders`, the shape `put_subdocument` derives) was never
//! enumerated: its documents never left the device. The enumeration
//! reports the leaf collection names - the full paths - so the sync plane
//! sees every collection the engine holds.

use hakodb::config::HakoConfig;
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;

fn tmp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("sync-collections-{}-{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn doc() -> HakoDoc {
    let mut d = HakoDoc::default();
    d.insert("item", Value::String("x".into()));
    d
}

/// The regression: the old enumeration reported `u1` (the directory) and
/// never `u1/orders` (the collection) - so the nested documents never
/// synced.
#[test]
fn the_sync_enumeration_reports_the_nested_collection_under_its_full_path() {
    let dir = tmp_dir("nested");
    let db = Hako::open(&dir, HakoConfig::default()).unwrap();
    db.put_subdocument("users", "u1", "orders", "o1", &doc()).unwrap();
    db.put("posts", "p1", &doc()).unwrap();

    let sync = db.sync_collections().unwrap();
    assert!(
        sync.contains(&"u1/orders".to_string()),
        "the nested collection must sync under its full path: {sync:?}"
    );
    assert!(
        !sync.contains(&"u1".to_string()),
        "the internal path segment is not a collection: {sync:?}"
    );
    assert!(sync.contains(&"posts".to_string()), "the sync: {sync:?}");

    // The enumerated name is the engine's own collection name - the
    // nested documents are reachable under it.
    assert!(db.get("u1/orders", "o1").unwrap().is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The sync keeps its own policy: the `_`-hidden internal collections sync
/// too (the listing hides them) and `snapshots` does not.
#[test]
fn the_sync_enumeration_keeps_the_hidden_internal_collections() {
    let dir = tmp_dir("hidden");
    let db = Hako::open(&dir, HakoConfig::default()).unwrap();
    db.put("posts", "p1", &doc()).unwrap();
    std::fs::create_dir_all(dir.join("snapshots")).unwrap();

    let sync = db.sync_collections().unwrap();
    assert!(
        sync.contains(&"__hako_softdel".to_string()),
        "the hidden internal collections sync too: {sync:?}"
    );
    assert!(
        !sync.contains(&"snapshots".to_string()),
        "the snapshot store never syncs: {sync:?}"
    );
    // The listing hides them - the sync does not.
    assert!(!db.list_collections().unwrap().contains(&"__hako_softdel".to_string()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The withheld plane applies to the path: a withheld ancestor withholds
/// its nested collections too (the parent's data does not leave the
/// device).
#[test]
fn the_withheld_ancestor_withholds_the_nested_collection() {
    let dir = tmp_dir("withheld");
    let mut cfg = HakoConfig::default();
    cfg.sync_excluded = vec!["u1".to_string()];
    let db = Hako::open(&dir, cfg).unwrap();
    db.put_subdocument("users", "u1", "orders", "o1", &doc()).unwrap();
    db.put("posts", "p1", &doc()).unwrap();

    let sync = db.sync_collections().unwrap();
    assert!(
        !sync.contains(&"u1/orders".to_string()),
        "the withheld ancestor withholds the nested collection: {sync:?}"
    );
    assert!(sync.contains(&"posts".to_string()), "the sync: {sync:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A collection with a nested collection under it keeps both names - the
/// parent's data syncs too.
#[test]
fn a_collection_with_a_nested_collection_keeps_both_names() {
    let dir = tmp_dir("mixed");
    let db = Hako::open(&dir, HakoConfig::default()).unwrap();
    db.put("posts", "p1", &doc()).unwrap();
    db.put("posts/abc/revisions", "r1", &doc()).unwrap();

    let sync = db.sync_collections().unwrap();
    assert!(sync.contains(&"posts".to_string()), "the sync: {sync:?}");
    assert!(
        sync.contains(&"posts/abc/revisions".to_string()),
        "the nested collection must sync too: {sync:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

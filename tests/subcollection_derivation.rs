//! The legacy subcollection derivation, pinned (#636).
//!
//! `Hako::put_subdocument` derives the collection
//! `{document_id}/{subcollection}` and **ignores** the parent collection,
//! so two parents with the same document id share one collection.
//!
//! The behavior is pinned here, so a future change to the derivation is
//! then a deliberate, visible decision. The forward path is the
//! full-path family (#637 - `Hako::nested_collection` and its helpers).

use hakodb::config::HakoConfig;
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;

fn tmp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("subcollection-derivation-{}-{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn doc(code: &str) -> HakoDoc {
    let mut d = HakoDoc::default();
    d.insert("code", Value::String(code.into()));
    d
}

/// The derivation is `{document_id}/{subcollection}` - the parent
/// collection is ignored, so the derived name is the caller's only way
/// back to the document.
#[test]
fn the_derivation_ignores_the_parent_collection() {
    let dir = tmp_dir("derivation");
    let db = Hako::open(&dir, HakoConfig::default()).unwrap();
    let returned = db
        .put_subdocument("users", "u1", "orders", "o1", &doc("X1"))
        .unwrap();

    assert_eq!(returned, "o1", "the return value is the stored document id");
    // The derived name is `{document_id}/{subcollection}` - the parent
    // collection ("users") is not part of it.
    let got = db
        .get("u1/orders", "o1")
        .unwrap()
        .expect("the document, under the derived name");
    assert_eq!(got.get("code"), Some(&Value::String("X1".into())));
    // The parent's own name is NOT the collection.
    assert!(db.get("users", "o1").unwrap().is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The collision: the same document id under two parent collections
/// lands in the **same** derived collection - the second write is
/// visible through the first parent's name.
#[test]
fn the_two_parents_share_the_derived_collection() {
    let dir = tmp_dir("collision");
    let db = Hako::open(&dir, HakoConfig::default()).unwrap();
    db.put_subdocument("users", "u1", "orders", "o1", &doc("USERS"))
        .unwrap();
    db.put_subdocument("carts", "u1", "orders", "o2", &doc("CARTS"))
        .unwrap();

    // Both writes are in `u1/orders` - the carts' write is visible
    // through the users' derived name.
    let mut ids: Vec<String> = db
        .query(hakodb::query::query::Query::new("u1/orders"))
        .unwrap()
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    ids.sort();
    assert_eq!(
        ids,
        vec!["o1".to_string(), "o2".to_string()],
        "the two parents share the derived collection"
    );

    let first = db.get("u1/orders", "o1").unwrap().expect("the first");
    let second = db.get("u1/orders", "o2").unwrap().expect("the second");
    assert_eq!(first.get("code"), Some(&Value::String("USERS".into())));
    assert_eq!(second.get("code"), Some(&Value::String("CARTS".into())));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The forward path: the full-path family does not collide - the parent
/// is part of the name (#637).
#[test]
fn the_full_path_family_does_not_collide() {
    let dir = tmp_dir("forward");
    let db = Hako::open(&dir, HakoConfig::default()).unwrap();
    db.put_nested_document("users", "u1", "orders", "o1", &doc("USERS"))
        .unwrap();
    db.put_nested_document("carts", "u1", "orders", "o1", &doc("CARTS"))
        .unwrap();

    let users = db
        .get_nested_document("users", "u1", "orders", "o1")
        .unwrap()
        .expect("the users' document");
    let carts = db
        .get_nested_document("carts", "u1", "orders", "o1")
        .unwrap()
        .expect("the carts' document");
    assert_eq!(users.get("code"), Some(&Value::String("USERS".into())));
    assert_eq!(carts.get("code"), Some(&Value::String("CARTS".into())));
    let _ = std::fs::remove_dir_all(&dir);
}

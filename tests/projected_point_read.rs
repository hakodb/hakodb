//! #630: the engine's projected point read (`Hako::get_projected`) answers
//! the same values as the full read, decodes only the requested fields, and
//! keeps `get`'s contract for the blob-backed and the deleted rows.

use std::sync::Arc;

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{AccessOp, Hako, SecurityRule};

fn temp_dir(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "hako-projected-read-{tag}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn open(dir: &std::path::Path, blob_threshold: usize) -> Hako {
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    cfg.value_blob_threshold_bytes = blob_threshold;
    Hako::open(dir, cfg).expect("open")
}

fn map(entries: Vec<(&str, Value)>) -> Value {
    Value::Map(
        entries
            .into_iter()
            .map(|(name, value)| (Arc::from(name), value))
            .collect(),
    )
}

/// The value of a projected field, by name.
fn field(fields: &[(String, Value)], name: &str) -> Option<Value> {
    fields
        .iter()
        .find(|(field, _)| field == name)
        .map(|(_, value)| value.clone())
}

fn fixture(tag: &str) -> (Hako, std::path::PathBuf) {
    let dir = temp_dir(tag);
    // A 64-byte threshold: a 200-byte binary is stored as a blob link.
    let db = open(&dir, 64);
    let mut doc = HakoDoc::default();
    doc.insert("name", Value::String("alice".into()));
    doc.insert("age", Value::Int(30));
    doc.insert("profile", map(vec![("city", Value::String("paris".into()))]));
    db.put_owned("users", "u1", doc).expect("put");
    let mut blob = HakoDoc::default();
    blob.insert("name", Value::String("bob".into()));
    // The blob store is type-erased raw bytes: the inflation restores a
    // String iff the bytes are valid UTF-8, else a Binary (the engine's
    // documented contract).
    blob.insert("payload", Value::Binary(vec![0xFFu8; 200]));
    blob.insert("text", Value::String("y".repeat(200)));
    db.put_owned("users", "u2", blob).expect("put");
    (db, dir)
}

#[test]
fn the_projected_read_answers_the_same_values_as_the_full_read() {
    let (db, dir) = fixture("values");
    let fields = vec!["name".to_string(), "age".to_string()];
    let projected = db
        .get_projected("users", "u1", &fields)
        .expect("get_projected")
        .expect("the document");
    let doc = db.get("users", "u1").expect("get").expect("the document");
    assert_eq!(field(&projected, "name"), doc.get("name").cloned());
    assert_eq!(field(&projected, "age"), doc.get("age").cloned());
    // The unprojected field is not in the row.
    assert_eq!(field(&projected, "profile"), None);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_dotted_path_is_pruned_to_the_wanted_sub_path() {
    let (db, dir) = fixture("dotted");
    let fields = vec!["profile.city".to_string()];
    let projected = db
        .get_projected("users", "u1", &fields)
        .expect("get_projected")
        .expect("the document");
    let profile = field(&projected, "profile").expect("the profile");
    match profile {
        Value::Map(entries) => {
            assert_eq!(entries.len(), 1, "only the wanted sub-path");
            assert_eq!(entries[0].0.as_ref(), "city");
            assert_eq!(entries[0].1, Value::String("paris".into()));
        }
        other => panic!("the profile must be a map, got {other:?}"),
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_empty_projection_answers_the_whole_document() {
    let (db, dir) = fixture("whole");
    let projected = db
        .get_projected("users", "u1", &[])
        .expect("get_projected")
        .expect("the document");
    let doc = db.get("users", "u1").expect("get").expect("the document");
    assert_eq!(projected.len(), doc.fields.len());
    assert_eq!(field(&projected, "name"), doc.get("name").cloned());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_blob_backed_row_keeps_gets_contract() {
    let (db, dir) = fixture("blob");
    let doc = db.get("users", "u2").expect("get").expect("the document");
    // `get` resolves the blob: the bytes come back, not a link.
    assert_eq!(
        doc.get("payload"),
        Some(&Value::Binary(vec![0xFFu8; 200]))
    );
    assert_eq!(
        doc.get("text"),
        Some(&Value::String("y".repeat(200)))
    );
    let projected = db
        .get_projected("users", "u2", &["payload".to_string()])
        .expect("get_projected")
        .expect("the document");
    assert_eq!(
        field(&projected, "payload"),
        Some(Value::Binary(vec![0xFFu8; 200]))
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_missing_and_the_deleted_document_answer_none() {
    let (db, dir) = fixture("none");
    assert_eq!(
        db.get_projected("users", "nope", &["name".to_string()])
            .expect("get_projected"),
        None
    );
    db.delete("users", "u1").expect("delete");
    assert_eq!(
        db.get_projected("users", "u1", &["name".to_string()])
            .expect("get_projected"),
        None
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_never_written_collection_answers_none_without_materializing_it() {
    let (db, dir) = fixture("no-materialize");
    assert_eq!(
        db.get_projected("ghost", "u1", &["name".to_string()])
            .expect("get_projected"),
        None
    );
    assert!(
        !dir.join("ghost").exists(),
        "the read path must not register a collection"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_projected_read_respects_the_admission_gate() {
    let (db, dir) = fixture("denied");
    db.set_security_rules(vec![SecurityRule {
        collection_prefix: "users".into(),
        op: AccessOp::Get,
        allow: false,
    }]);
    // The gate is the same one `get` obeys.
    assert!(db.get("users", "u1").is_err());
    assert!(db
        .get_projected("users", "u1", &["name".to_string()])
        .is_err());
    std::fs::remove_dir_all(&dir).ok();
}

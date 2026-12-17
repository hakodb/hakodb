//! #663: the HQL mutation commands (`INSERT`/`UPDATE`/`DELETE`) and the
//! transactions (`BEGIN`/`COMMIT`/`ROLLBACK`) - the engine's own writes, the
//! engine's own conflict detection, and the engine's own row shapes.
//!
//! The discipline is the study's §18: a differential test per statement
//! (the same rows the equivalent Rust API call answers), a plan-parity test
//! per lowering, and a rejection test per refusal.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::hql::{HqlParams, HqlRow};

fn temp_dir(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "hako-hql-mut-{tag}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn open(dir: &std::path::Path) -> Hako {
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    Hako::open(dir, cfg).expect("open")
}

fn user(name: &str, age: i64) -> HakoDoc {
    let mut doc = HakoDoc::default();
    doc.insert("name", Value::String(name.into()));
    doc.insert("age", Value::Int(age));
    doc
}

/// The fixture: three users.
fn fixture(tag: &str) -> (Hako, std::path::PathBuf) {
    let dir = temp_dir(tag);
    let db = open(&dir);
    db.put_owned("users", "u1", user("alice", 30)).expect("put");
    db.put_owned("users", "u2", user("bob", 25)).expect("put");
    db.put_owned("users", "u3", user("carol", 35)).expect("put");
    (db, dir)
}

/// The one field of a row - the count column of a mutation.
fn count_field(row: &HqlRow) -> (String, Value) {
    assert_eq!(row.fields.len(), 1, "the mutation row carries one column");
    row.fields[0].clone()
}

#[test]
fn insert_writes_the_document_and_answers_the_row() {
    let (db, dir) = fixture("insert");
    let rows = db
        .hql(
            "INSERT INTO users ID 'u4' VALUES {name: 'dave', age: 40}",
            &HqlParams::new(),
        )
        .expect("insert");
    assert_eq!(rows.len(), 1, "the insert answers one row");
    assert_eq!(rows[0].id, "u4", "the row carries the document's id");
    let fields: Vec<(String, Value)> = rows[0].fields.clone();
    assert!(fields.contains(&("name".to_string(), Value::String("dave".into()))));
    assert!(fields.contains(&("age".to_string(), Value::Int(40))));

    // The same document the engine's own insert writes.
    let doc = db.get("users", "u4").expect("get").expect("the doc landed");
    assert_eq!(doc.get("name"), Some(&Value::String("dave".into())));
    assert_eq!(doc.get("age"), Some(&Value::Int(40)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn insert_takes_a_parameter_id_and_a_parameter_value() {
    let (db, dir) = fixture("insert-param");
    let params = HqlParams::new()
        .with("id", Value::String("u9".into()))
        .with("age", Value::Int(21));
    let rows = db
        .hql("INSERT INTO users ID $id VALUES {name: 'eve', age: $age}", &params)
        .expect("insert");
    assert_eq!(rows[0].id, "u9");
    let doc = db.get("users", "u9").expect("get").expect("the doc landed");
    assert_eq!(doc.get("age"), Some(&Value::Int(21)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_update_answers_the_same_documents_as_the_engine_patch() {
    let (db, dir) = fixture("update");
    let rows = db
        .hql(
            "UPDATE users SET age = 31 WHERE age >= 30",
            &HqlParams::new(),
        )
        .expect("update");
    assert_eq!(rows.len(), 1, "the update answers one row");
    assert_eq!(count_field(&rows[0]), ("updated".to_string(), Value::Int(2)));

    // The same documents the engine's own patch_where touches.
    let alice = db.get("users", "u1").expect("get").expect("alice");
    assert_eq!(alice.get("age"), Some(&Value::Int(31)));
    let bob = db.get("users", "u2").expect("get").expect("bob");
    assert_eq!(bob.get("age"), Some(&Value::Int(25)), "bob is untouched");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_update_sets_several_fields() {
    let (db, dir) = fixture("update-many");
    let rows = db
        .hql(
            "UPDATE users SET age = 40, name = 'zoe' WHERE name = 'carol'",
            &HqlParams::new(),
        )
        .expect("update");
    assert_eq!(count_field(&rows[0]), ("updated".to_string(), Value::Int(1)));
    let carol = db.get("users", "u3").expect("get").expect("carol");
    assert_eq!(carol.get("age"), Some(&Value::Int(40)));
    assert_eq!(carol.get("name"), Some(&Value::String("zoe".into())));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_delete_answers_the_same_documents_as_the_engine_delete() {
    let (db, dir) = fixture("delete");
    let rows = db
        .hql("DELETE FROM users WHERE age < 30", &HqlParams::new())
        .expect("delete");
    assert_eq!(rows.len(), 1, "the delete answers one row");
    assert_eq!(count_field(&rows[0]), ("deleted".to_string(), Value::Int(1)));

    // The soft delete - the engine's own delete_where semantics: the
    // document is gone for the readers, the retention record stays.
    assert!(
        db.get("users", "u2").expect("get").is_none(),
        "the deleted document is gone for the readers"
    );
    assert!(db.get("users", "u1").expect("get").is_some(), "alice stays");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_mutation_without_a_filter_touches_the_whole_collection() {
    let (db, dir) = fixture("no-filter");
    let rows = db
        .hql("DELETE FROM users", &HqlParams::new())
        .expect("delete");
    assert_eq!(count_field(&rows[0]), ("deleted".to_string(), Value::Int(3)));
    let left = db
        .hql("SELECT name FROM users", &HqlParams::new())
        .expect("select");
    assert!(left.is_empty(), "the collection is empty");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_nested_collection_path_is_the_full_path() {
    let (db, dir) = fixture("nested");
    db.hql(
        "INSERT INTO users/u1/orders ID 'o1' VALUES {total: 10}",
        &HqlParams::new(),
    )
    .expect("insert");
    // The full path - the name the nested API builds (the study §5).
    let doc = db
        .get("users/u1/orders", "o1")
        .expect("get")
        .expect("the nested doc landed");
    assert_eq!(doc.get("total"), Some(&Value::Int(10)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_mutation_on_a_point_read_path_is_a_plan_error() {
    let (db, dir) = fixture("point-mutation");
    let err = db
        .hql(
            "INSERT INTO users/u1 ID 'x' VALUES {name: 'x'}",
            &HqlParams::new(),
        )
        .expect_err("a mutation needs a collection");
    assert!(
        err.to_string().contains("point read"),
        "the error names the shape: {err}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_dotted_assignment_is_a_plan_error() {
    let (db, dir) = fixture("dotted");
    let err = db
        .hql(
            "UPDATE users SET profile.city = 'paris' WHERE name = 'alice'",
            &HqlParams::new(),
        )
        .expect_err("the patch sets a top-level field");
    assert!(
        err.to_string().contains("top-level"),
        "the error names the shape: {err}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_transaction_commits_its_writes() {
    let (db, dir) = fixture("tx-commit");
    let mut session = db.hql_session();
    session
        .execute("BEGIN;", &HqlParams::new())
        .expect("begin");
    assert!(session.in_transaction(), "the session holds the transaction");
    session
        .execute(
            "INSERT INTO users ID 'u4' VALUES {name: 'dave', age: 40};",
            &HqlParams::new(),
        )
        .expect("insert");
    session
        .execute(
            "UPDATE users SET age = 31 WHERE name = 'alice';",
            &HqlParams::new(),
        )
        .expect("update");
    // Before the commit the write is still buffered.
    assert!(
        db.get("users", "u4").expect("get").is_none(),
        "the buffered write is not in the engine yet"
    );
    session.execute("COMMIT;", &HqlParams::new()).expect("commit");
    assert!(!session.in_transaction(), "the transaction is closed");
    let doc = db.get("users", "u4").expect("get").expect("the doc landed");
    assert_eq!(doc.get("age"), Some(&Value::Int(40)));
    let alice = db.get("users", "u1").expect("get").expect("alice");
    assert_eq!(alice.get("age"), Some(&Value::Int(31)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_transaction_read_does_not_see_its_own_buffered_write() {
    // The engine's transaction semantics: the mutations are buffered and
    // the reads go to the committed state (there is no overlay). HQL
    // inherits it - the study §9 says the reads feed the read-set, not
    // that they see the transaction's own writes.
    let (db, dir) = fixture("tx-read-own-writes");
    let mut session = db.hql_session();
    session.execute("BEGIN;", &HqlParams::new()).expect("begin");
    session
        .execute(
            "INSERT INTO users ID 'u4' VALUES {name: 'dave', age: 40};",
            &HqlParams::new(),
        )
        .expect("insert");
    let rows = session
        .execute("SELECT * FROM users/u4;", &HqlParams::new())
        .expect("select");
    assert!(
        rows.is_empty(),
        "the read sees the committed state, not the buffered write"
    );
    session.execute("COMMIT;", &HqlParams::new()).expect("commit");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_rollback_drops_the_writes() {
    let (db, dir) = fixture("tx-rollback");
    let mut session = db.hql_session();
    session.execute("BEGIN;", &HqlParams::new()).expect("begin");
    session
        .execute(
            "INSERT INTO users ID 'u4' VALUES {name: 'dave', age: 40};",
            &HqlParams::new(),
        )
        .expect("insert");
    session.execute("ROLLBACK;", &HqlParams::new()).expect("rollback");
    assert!(!session.in_transaction(), "the transaction is closed");
    assert!(
        db.get("users", "u4").expect("get").is_none(),
        "the rolled-back write never landed"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_commit_without_a_begin_is_a_plan_error() {
    let (db, dir) = fixture("tx-no-begin");
    let err = db
        .hql("COMMIT;", &HqlParams::new())
        .expect_err("a commit needs a begin");
    assert!(
        err.to_string().contains("BEGIN"),
        "the error names the shape: {err}"
    );
    let err = db
        .hql("ROLLBACK;", &HqlParams::new())
        .expect_err("a rollback needs a begin");
    assert!(
        err.to_string().contains("BEGIN"),
        "the error names the shape: {err}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_begin_twice_is_a_plan_error() {
    let (db, dir) = fixture("tx-twice");
    let mut session = db.hql_session();
    session.execute("BEGIN;", &HqlParams::new()).expect("begin");
    let err = session
        .execute("BEGIN;", &HqlParams::new())
        .expect_err("one transaction at a time");
    assert!(
        err.to_string().contains("already open"),
        "the error names the shape: {err}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_commit_conflicts_on_a_concurrent_write() {
    let (db, dir) = fixture("tx-conflict");
    let mut session = db.hql_session();
    session.execute("BEGIN;", &HqlParams::new()).expect("begin");
    // The read inside the transaction feeds the read-set.
    let rows = session
        .execute("SELECT * FROM users/u1;", &HqlParams::new())
        .expect("select");
    assert_eq!(rows.len(), 1, "the point read answers the document");

    // A concurrent write lands after the read.
    db.put_owned("users", "u1", user("alice-the-other", 30))
        .expect("put");

    // The commit is the engine's own conflict detection.
    let err = session
        .execute("COMMIT;", &HqlParams::new())
        .expect_err("the stale transaction must conflict");
    assert!(
        err.to_string().to_lowercase().contains("conflict"),
        "the error is the engine's conflict: {err}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_script_carries_the_rows_of_every_statement() {
    let (db, dir) = fixture("script");
    let rows = db
        .hql(
            "INSERT INTO users ID 'u4' VALUES {name: 'dave', age: 40}; SELECT name FROM users WHERE name = 'dave';",
            &HqlParams::new(),
        )
        .expect("script");
    // The insert's row, then the select's row.
    assert_eq!(rows.len(), 2, "the script answers both statements");
    assert_eq!(rows[0].id, "u4");
    assert_eq!(rows[1].id, "u4");
    assert_eq!(rows[1].fields[0], ("name".to_string(), Value::String("dave".into())));
    let _ = std::fs::remove_dir_all(&dir);
}

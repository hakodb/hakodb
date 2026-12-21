//! #630: the HQL point read (`SELECT ... FROM collection/id`) answers the
//! same row as the engine's point read, pushes the projection down, and
//! refuses - loudly - the shapes a point read cannot answer.

use std::sync::Arc;

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::hql::{lower, parse, HqlError, HqlParams, HqlRow, Lowered};

fn temp_dir(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "hako-hql-point-{tag}-{}",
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

fn map(entries: Vec<(&str, Value)>) -> Value {
    Value::Map(
        entries
            .into_iter()
            .map(|(name, value)| (Arc::from(name), value))
            .collect(),
    )
}

/// The fixture: two users, one of them without a profile.
fn fixture(tag: &str) -> (Hako, std::path::PathBuf) {
    let dir = temp_dir(tag);
    let db = open(&dir);
    let mut alice = HakoDoc::default();
    alice.insert("name", Value::String("alice".into()));
    alice.insert("age", Value::Int(30));
    alice.insert("city", Value::String("paris".into()));
    alice.insert("profile", map(vec![("city", Value::String("paris".into()))]));
    db.put_owned("users", "u1", alice).expect("put");
    let mut bob = HakoDoc::default();
    bob.insert("name", Value::String("bob".into()));
    bob.insert("age", Value::Int(25));
    db.put_owned("users", "u2", bob).expect("put");
    (db, dir)
}

/// The lowered statement of a one-statement script.
fn lower_one(script: &str, params: &HqlParams) -> Lowered {
    let statements = parse(script).expect("parse");
    assert_eq!(statements.len(), 1, "the script must hold one statement");
    lower(&statements[0], params).expect("lower")
}

/// The column of a row, by name.
fn column(row: &HqlRow, name: &str) -> Option<Value> {
    row.fields
        .iter()
        .find(|(field, _)| field == name)
        .map(|(_, value)| value.clone())
}

/// The error of a script - the parse, the plan or the runtime one.
fn error_of(db: &Hako, script: &str, params: &HqlParams) -> HqlError {
    db.hql(script, params).expect_err("the script must fail")
}

// ---------------------------------------------------------------- the read

#[test]
fn the_point_read_answers_the_document() {
    let (db, dir) = fixture("whole");
    let hql = db
        .hql("SELECT * FROM users/u1", &HqlParams::new())
        .expect("hql");
    assert_eq!(hql.len(), 1);
    assert_eq!(hql[0].id, "u1");
    // The same row the engine's point read answers.
    let doc = db.get("users", "u1").expect("get").expect("the document");
    let expected: Vec<(String, Value)> = doc
        .fields
        .iter()
        .map(|(name, value)| (name.to_string(), value.clone()))
        .collect();
    assert_eq!(hql[0].fields, expected);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_projected_point_read_pushes_the_fields_down() {
    let (db, dir) = fixture("pushdown");
    let script = "SELECT name, age FROM users/u1";
    let lowered = lower_one(script, &HqlParams::new());
    assert_eq!(
        lowered.query.projection,
        vec!["name".to_string(), "age".to_string()]
    );
    let hql = db.hql(script, &HqlParams::new()).expect("hql");
    assert_eq!(hql.len(), 1);
    assert_eq!(column(&hql[0], "name"), Some(Value::String("alice".into())));
    assert_eq!(column(&hql[0], "age"), Some(Value::Int(30)));
    // The engine's projected point read answers the same values.
    let projected = db
        .get_projected("users", "u1", &["name".to_string(), "age".to_string()])
        .expect("get_projected")
        .expect("the document");
    let mut names: Vec<&str> = projected.iter().map(|(name, _)| name.as_str()).collect();
    names.sort();
    assert_eq!(names, vec!["age", "name"]);
    let mut values: Vec<&Value> = projected.iter().map(|(_, value)| value).collect();
    values.sort_by_key(|value| value.to_json().to_string());
    assert!(values.contains(&&Value::String("alice".into())));
    assert!(values.contains(&&Value::Int(30)));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_expressions_run_over_the_point_read_row() {
    let (db, dir) = fixture("expressions");
    let hql = db
        .hql(
            "SELECT name, age * 2 AS doubleAge, upper(name) AS shout FROM users/u1",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(hql.len(), 1);
    assert_eq!(column(&hql[0], "doubleAge"), Some(Value::Int(60)));
    assert_eq!(
        column(&hql[0], "shout"),
        Some(Value::String("ALICE".into()))
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_dotted_path_is_projected() {
    let (db, dir) = fixture("dotted");
    let hql = db
        .hql(
            "SELECT profile.city AS city FROM users/u1",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(hql.len(), 1);
    assert_eq!(
        column(&hql[0], "city"),
        Some(Value::String("paris".into()))
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_missing_document_answers_no_rows() {
    let (db, dir) = fixture("missing");
    let hql = db
        .hql("SELECT * FROM users/nope", &HqlParams::new())
        .expect("hql");
    assert!(hql.is_empty(), "the rows: {hql:?}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_soft_deleted_document_answers_no_rows() {
    let (db, dir) = fixture("deleted");
    db.delete("users", "u1").expect("delete");
    let hql = db
        .hql("SELECT * FROM users/u1", &HqlParams::new())
        .expect("hql");
    assert!(hql.is_empty(), "the rows: {hql:?}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_limit_and_the_offset_apply_to_the_one_row() {
    let (db, dir) = fixture("limit");
    let none = db
        .hql("SELECT * FROM users/u1 LIMIT 0", &HqlParams::new())
        .expect("hql");
    assert!(none.is_empty(), "the rows: {none:?}");
    let skipped = db
        .hql("SELECT * FROM users/u1 OFFSET 1", &HqlParams::new())
        .expect("hql");
    assert!(skipped.is_empty(), "the rows: {skipped:?}");
    let one = db
        .hql("SELECT * FROM users/u1 LIMIT 1", &HqlParams::new())
        .expect("hql");
    assert_eq!(one.len(), 1);
    std::fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------- the refusals

#[test]
fn the_three_segment_path_is_the_nested_collection_path() {
    // The 3+-segment spelling is the **nested collection path** (#638),
    // not a point read with a suffix - so it is not a parse error. The
    // full behavior is in `hql_nested_path.rs`; here the spelling is
    // accepted and addresses the collection of that name (which this
    // fixture does not hold).
    let (db, dir) = fixture("three-segments");
    let rows = db
        .hql("SELECT * FROM users/u1/orders", &HqlParams::new())
        .expect("the statement must be accepted");
    assert!(rows.is_empty(), "the rows: {rows:?}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_where_on_a_point_read_is_a_plan_error() {
    let (db, dir) = fixture("where");
    let error = error_of(
        &db,
        "SELECT * FROM users/u1 WHERE age > 20",
        &HqlParams::new(),
    );
    assert!(matches!(error, HqlError::Plan { .. }), "{error:?}");
    assert!(
        error.to_string().contains("a point read cannot carry a `WHERE`"),
        "{error}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_order_by_on_a_point_read_is_a_plan_error() {
    let (db, dir) = fixture("order");
    let error = error_of(
        &db,
        "SELECT * FROM users/u1 ORDER BY age",
        &HqlParams::new(),
    );
    assert!(matches!(error, HqlError::Plan { .. }), "{error:?}");
    assert!(
        error.to_string().contains("a point read cannot carry an `ORDER BY`"),
        "{error}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_cursor_on_a_point_read_is_a_plan_error() {
    let (db, dir) = fixture("cursor");
    let error = error_of(
        &db,
        "SELECT * FROM users/u1 CURSOR AT (30)",
        &HqlParams::new(),
    );
    assert!(matches!(error, HqlError::Plan { .. }), "{error:?}");
    assert!(
        error.to_string().contains("a point read cannot carry a cursor"),
        "{error}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

// #710: the narrow point-read shape takes the fast path (no parse, no
// lowering) - the rows are the same the engine's projected read answers,
// a write between two reads is visible, and the column order is the
// SELECT's.
#[test]
fn the_narrow_point_read_matches_the_engine_projected_read() {
    let (db, dir) = fixture("fastpath");
    let rows = db
        .hql("SELECT name, age FROM users/u1", &HqlParams::new())
        .expect("hql");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, "u1");
    assert_eq!(
        rows[0].fields,
        vec![
            ("name".to_string(), Value::String("alice".into())),
            ("age".to_string(), Value::Int(30)),
        ],
        "the SELECT's column order, the values the engine answers"
    );
    // A missing column is absent (the same rule the full path applies).
    let rows = db
        .hql("SELECT name, nope FROM users/u1", &HqlParams::new())
        .expect("hql");
    assert_eq!(rows[0].fields, vec![("name".to_string(), Value::String("alice".into()))]);
    // A write between two reads is visible (no stale cache).
    let mut updated = HakoDoc::default();
    updated.insert("name", Value::String("alice2".into()));
    updated.insert("age", Value::Int(31));
    db.put_owned("users", "u1", updated).expect("put");
    let rows = db
        .hql("SELECT name, age FROM users/u1", &HqlParams::new())
        .expect("hql");
    assert_eq!(column(&rows[0], "name"), Some(Value::String("alice2".into())));
    assert_eq!(column(&rows[0], "age"), Some(Value::Int(31)));
    // Inside a transaction the read still goes through tx.get (the read-set).
    let mut session = db.hql_session();
    session.execute("BEGIN", &HqlParams::new()).expect("begin");
    let rows = session
        .execute("SELECT * FROM users/u1", &HqlParams::new())
        .expect("read");
    assert_eq!(rows.len(), 1);
    session.execute("COMMIT", &HqlParams::new()).expect("commit");
    std::fs::remove_dir_all(&dir).ok();
}

// #710: a repeated parameterised script hits the parse cache and still
// binds the parameters fresh on every call.
#[test]
fn the_repeated_script_binds_each_parameters() {
    let (db, dir) = fixture("cacheparams");
    let script = "SELECT name FROM users WHERE age >= $min";
    let rows = db
        .hql(script, &HqlParams::new().with("min", Value::Int(18)))
        .expect("first");
    assert_eq!(rows.len(), 2, "both users are 18+");
    let rows = db
        .hql(script, &HqlParams::new().with("min", Value::Int(28)))
        .expect("second");
    assert_eq!(rows.len(), 1, "only alice is 28+");
    assert_eq!(column(&rows[0], "name"), Some(Value::String("alice".into())));
    std::fs::remove_dir_all(&dir).ok();
}

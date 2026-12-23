//! #754: the HQL schema DDL - `SET SCHEMA`, `CLEAR SCHEMA`, `SHOW SCHEMA` -
//! is the engine's optional schema (`Hako::set_schema`/`clear_schema`/
//! `schema`), with the same validation, defaults and failure modes.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::engine::Hako;
use hakodb::hql::{lower, parse, HqlError, HqlParams, HqlRow};
use hakodb::schema::FieldKind;

fn open(tag: &str) -> (Hako, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "hako-hql-schema-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let db = Hako::open(
        &dir,
        HakoConfig {
            durability_mode: DurabilityMode::Manual,
            ..Default::default()
        },
    )
    .expect("open");
    (db, dir)
}

fn col<'a>(row: &'a HqlRow, name: &str) -> Option<&'a hakodb::document::value::Value> {
    row.fields.iter().find(|(n, _)| n == name).map(|(_, v)| v)
}

fn plan_error(db: &Hako, script: &str, needle: &str) {
    match db.hql(script, &HqlParams::new()) {
        Err(HqlError::Plan { message }) => assert!(message.contains(needle), "{message}"),
        other => panic!("expected a plan error, got {other:?}"),
    }
}

fn parse_error(script: &str, needle: &str) {
    match parse(script) {
        Err(HqlError::Parse { message, .. }) => assert!(message.contains(needle), "{message}"),
        other => panic!("expected a parse error, got {other:?}"),
    }
}

#[test]
fn set_schema_round_trips_through_show_schema() {
    use hakodb::document::value::Value;
    let (db, dir) = open("roundtrip");
    let rows = db
        .hql(
            "SET SCHEMA users FIELDS { name: string REQUIRED, age: int DEFAULT 0, email: string, profile: map }",
            &HqlParams::new(),
        )
        .expect("set");
    assert_eq!(rows.len(), 1);
    assert_eq!(col(&rows[0], "collection"), Some(&Value::String("users".into())));
    assert_eq!(col(&rows[0], "fields"), Some(&Value::Int(4)));

    // The engine's own view is the declaration.
    let engine = db.schema("users").expect("schema set");
    assert_eq!(engine.fields.len(), 4);
    assert_eq!(engine.fields[0].name, "name");
    assert_eq!(engine.fields[0].kind, FieldKind::String);
    assert!(engine.fields[0].required);
    assert_eq!(engine.fields[1].default, Some(Value::Int(0)));

    // SHOW: one row per declared field; absent default = absent column.
    let shown = db.hql("SHOW SCHEMA users", &HqlParams::new()).expect("show");
    assert_eq!(shown.len(), 4);
    assert_eq!(col(&shown[0], "field"), Some(&Value::String("name".into())));
    assert_eq!(col(&shown[0], "kind"), Some(&Value::String("string".into())));
    assert_eq!(col(&shown[0], "required"), Some(&Value::Bool(true)));
    assert_eq!(col(&shown[0], "default"), None);
    assert_eq!(col(&shown[1], "default"), Some(&Value::Int(0)));
    assert_eq!(col(&shown[2], "required"), Some(&Value::Bool(false)));

    // A default bound through a parameter is a constant too.
    let params = HqlParams::new().with("d", Value::Int(7));
    db.hql(
        "SET SCHEMA users FIELDS { age: int DEFAULT $d }",
        &params,
    )
    .expect("set with param default");
    let shown = db.hql("SHOW SCHEMA users", &HqlParams::new()).expect("show");
    assert_eq!(col(&shown[0], "default"), Some(&Value::Int(7)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_hql_schema_enforces_writes_like_the_builder() {
    let (db, dir) = open("enforce");
    db.hql(
        "SET SCHEMA users FIELDS { name: string REQUIRED, age: int DEFAULT 0 }",
        &HqlParams::new(),
    )
    .expect("set");
    // The default fills a missing field, the required one is enforced.
    db.hql(
        "INSERT INTO users ID 'u1' VALUES {name: 'alice'}",
        &HqlParams::new(),
    )
    .expect("insert");
    let doc = db.get("users", "u1").expect("get").expect("present");
    assert_eq!(doc.get("age"), Some(&hakodb::document::value::Value::Int(0)));

    // A violating write fails with the engine's SchemaViolation.
    match db.hql("INSERT INTO users ID 'u2' VALUES {age: 5}", &HqlParams::new()) {
        Err(HqlError::Runtime { message, .. }) => {
            assert!(message.contains("SchemaViolation") || message.contains("name"), "{message}")
        }
        other => panic!("expected a runtime error, got {other:?}"),
    }
    // A wrong type fails too.
    match db.hql(
        "INSERT INTO users ID 'u3' VALUES {name: 'bob', age: 'old'}",
        &HqlParams::new(),
    ) {
        Err(HqlError::Runtime { message, .. }) => assert!(message.contains("age"), "{message}"),
        other => panic!("expected a runtime error, got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn clear_schema_returns_to_schemaless() {
    let (db, dir) = open("clear");
    db.hql("SET SCHEMA users FIELDS { name: string REQUIRED }", &HqlParams::new())
        .expect("set");
    assert!(db.schema("users").is_some());
    let rows = db.hql("CLEAR SCHEMA users", &HqlParams::new()).expect("clear");
    assert_eq!(rows.len(), 1);
    assert_eq!(col(&rows[0], "fields"), Some(&hakodb::document::value::Value::Int(0)));
    assert!(db.schema("users").is_none());
    assert!(db.hql("SHOW SCHEMA users", &HqlParams::new()).expect("show").is_empty());
    // A write that violated the old schema now succeeds.
    db.hql("INSERT INTO users ID 'u1' VALUES {age: 5}", &HqlParams::new())
        .expect("insert after clear");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn show_schema_is_empty_when_schemaless() {
    let (db, dir) = open("none");
    assert!(db.hql("SHOW SCHEMA users", &HqlParams::new()).expect("show").is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_schema_ddl_refusals() {
    // Parse errors at parse time.
    parse_error("SET SCHEMA users FIELDS {}", "at least one field");
    parse_error(
        "SET SCHEMA users FIELDS { name: text }",
        "unknown field kind",
    );
    parse_error(
        "SET SCHEMA users FIELDS { name: string, name: string }",
        "duplicate schema field",
    );
    parse_error(
        "SET SCHEMA users FIELDS { profile.name: string }",
        "top-level name",
    );
    // A default contradicting the kind is refused at lowering.
    let stmts = parse("SET SCHEMA users FIELDS { age: int DEFAULT 'no' }").expect("parse");
    match lower(&stmts[0], &HqlParams::new()) {
        Err(HqlError::Plan { message }) => assert!(message.contains("default"), "{message}"),
        other => panic!("expected a plan error, got {other:?}"),
    }
    // A point read is not a collection.
    parse_error("SHOW SCHEMA users/u1", "point read");
    let (db, dir) = open("refuse");
    // DDL inside BATCH is refused.
    plan_error(
        &db,
        "BATCH; SET SCHEMA users FIELDS { name: string }; END",
        "write statements only",
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_schema_ddl_is_immediate_inside_a_transaction() {
    let (db, dir) = open("tx");
    let mut session = db.hql_session();
    session
        .execute("BEGIN", &HqlParams::new())
        .expect("begin");
    session
        .execute("SET SCHEMA users FIELDS { name: string REQUIRED }", &HqlParams::new())
        .expect("set inside tx");
    // The DDL applied immediately (not buffered).
    assert!(db.schema("users").is_some());
    session.execute("ROLLBACK", &HqlParams::new()).expect("rollback");
    assert!(db.schema("users").is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

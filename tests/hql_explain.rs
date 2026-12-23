//! #757: the HQL `EXPLAIN` statement - the engine's own plan report for a
//! read statement, never executed.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::hql::{HqlError, HqlParams, HqlRow};
use hakodb::query::query::{AggregateOp, Query};

fn open(tag: &str) -> (Hako, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "hako-hql-explain-{tag}-{}-{}",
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
    for i in 0..200i64 {
        let mut doc = HakoDoc::default();
        doc.insert("age", Value::Int(i * 2));
        doc.insert("dept", Value::String(format!("d{}", i % 2)));
        db.put("users", &format!("u{i:03}"), &doc).expect("put");
    }
    (db, dir)
}

fn col<'a>(row: &'a HqlRow, name: &str) -> Option<&'a Value> {
    row.fields.iter().find(|(n, _)| n == name).map(|(_, v)| v)
}

fn text(row: &HqlRow, name: &str) -> String {
    match col(row, name) {
        Some(Value::String(s)) => s.clone(),
        other => panic!("`{name}`: {other:?}"),
    }
}

#[test]
fn explain_select_matches_the_builders_explain_report() {
    let (db, dir) = open("select");
    db.create_index("users", "age").expect("index");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    let rows = db
        .hql(
            "EXPLAIN SELECT * FROM users WHERE age = 10",
            &HqlParams::new(),
        )
        .expect("explain");
    assert_eq!(rows.len(), 1);
    let builder = db
        .explain_report(Query::new("users").where_filter("age", hakodb::query::filter::Operator::Eq, Value::Int(10)))
        .expect("builder explain");
    assert_eq!(text(&rows[0], "collection"), builder.collection);
    assert_eq!(text(&rows[0], "scan"), builder.scan);
    match col(&rows[0], "index") {
        Some(Value::String(s)) => assert_eq!(Some(s.clone()), builder.index),
        Some(Value::Null) => assert!(builder.index.is_none(), "builder index: {:?}", builder.index),
        other => panic!("index: {other:?}"),
    }
    assert_eq!(
        col(&rows[0], "collection_rows"),
        Some(&Value::Int(builder.collection_rows as i64))
    );
    assert_eq!(
        col(&rows[0], "filters_satisfied_by_index"),
        Some(&Value::Bool(builder.filters_satisfied_by_index))
    );
    // The Display report carries the same scan line.
    assert!(text(&rows[0], "report").contains(&builder.scan));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn explain_answers_the_grouped_and_traverse_and_point_read_forms() {
    let (db, dir) = open("forms");
    // Grouped / aggregate: the explain carries its plan (the same query the
    // aggregate path plans).
    let rows = db
        .hql(
            "EXPLAIN SELECT dept, COUNT(*) FROM users GROUP BY dept",
            &HqlParams::new(),
        )
        .expect("explain aggregate");
    assert_eq!(rows.len(), 1);
    let plan = db
        .explain(
            Query::new("users")
                .aggregate(AggregateOp::Count)
                .group_by("dept"),
        )
        .expect("builder aggregate plan");
    assert_eq!(text(&rows[0], "scan"), plan.scan.describe());
    // A point read explains as a point read.
    let rows = db
        .hql("EXPLAIN SELECT * FROM users/u001", &HqlParams::new())
        .expect("explain point read");
    assert_eq!(text(&rows[0], "scan"), "point-read");
    assert_eq!(text(&rows[0], "doc_id"), "u001");
    // TRAVERSE explains through the planner.
    let rows = db
        .hql("EXPLAIN TRAVERSE FROM users/u001 DEPTH 2", &HqlParams::new())
        .expect("explain traverse");
    assert_eq!(rows.len(), 1);
    assert_eq!(text(&rows[0], "collection"), "users");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn explain_reflects_the_hint() {
    let (db, dir) = open("hint");
    db.create_index("users", "age").expect("index");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));
    let rows = db
        .hql(
            "EXPLAIN SELECT * FROM users WHERE age = 10 REQUIRE INDEX age",
            &HqlParams::new(),
        )
        .expect("explain hint");
    assert_eq!(text(&rows[0], "index_hint"), "age");
    assert_eq!(col(&rows[0], "index_hint_honored"), Some(&Value::Bool(true)));
    let builder = db
        .explain_report(
            Query::new("users")
                .where_filter("age", hakodb::query::filter::Operator::Eq, Value::Int(10))
                .require_index("age"),
        )
        .expect("builder");
    assert_eq!(text(&rows[0], "scan"), builder.scan);
    // A REQUIRE hint the index cannot serve shows as not honored in the
    // plan (EXPLAIN reports the plan; the failure is the query execution).
    let rows = db
        .hql(
            "EXPLAIN SELECT * FROM users WHERE age = 10 REQUIRE INDEX missing",
            &HqlParams::new(),
        )
        .expect("explain missing hint");
    assert_eq!(text(&rows[0], "index_hint"), "missing");
    assert_eq!(col(&rows[0], "index_hint_honored"), Some(&Value::Bool(false)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn explain_refuses_writes_and_never_executes_them() {
    let (db, dir) = open("writes");
    for script in [
        "EXPLAIN INSERT INTO users ID 'x1' VALUES {age: 1}",
        "EXPLAIN UPDATE users SET age = 99",
        "EXPLAIN DELETE FROM users",
        "EXPLAIN UPSERT INTO users ID 'x2' CONFLICT age VALUES {age: 1}",
        "EXPLAIN BATCH; INSERT INTO users ID 'x3' VALUES {age: 1}; END",
        "EXPLAIN BEGIN",
        "EXPLAIN CREATE INDEX users.age",
    ] {
        match db.hql(script, &HqlParams::new()) {
            Err(HqlError::Parse { .. }) | Err(HqlError::Plan { .. }) => {}
            other => panic!("{script}: expected a refusal, got {other:?}"),
        }
    }
    // No write landed.
    assert!(db.get("users", "x1").expect("get").is_none());
    assert!(db.get("users", "x2").expect("get").is_none());
    assert!(db.get("users", "x3").expect("get").is_none());
    for i in 0..200i64 {
        let doc = db.get("users", &format!("u{i:03}")).expect("get").expect("present");
        assert_eq!(doc.get("age"), Some(&Value::Int(i * 2)), "u{i:03} changed");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn explain_is_refused_inside_a_transaction() {
    let (db, dir) = open("tx");
    let mut session = db.hql_session();
    session.execute("BEGIN", &HqlParams::new()).expect("begin");
    match session.execute("EXPLAIN SELECT * FROM users", &HqlParams::new()) {
        Err(HqlError::Plan { message }) => assert!(message.contains("transaction"), "{message}"),
        other => panic!("expected a plan error, got {other:?}"),
    }
    session.execute("ROLLBACK", &HqlParams::new()).expect("rollback");
    let _ = std::fs::remove_dir_all(&dir);
}

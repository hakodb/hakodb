//! #693: the HQL **`SELECT DISTINCT`** command - one row per distinct value
//! of the selected fields.
//!
//! The de-dup is the **engine's** capability (#675): the HQL command names
//! the keys (the selected fields - the SQL rule) and the engine answers the
//! same rows its own query answers. The discipline is the study's §18: a
//! differential test per statement shape, a plan-parity test per lowering,
//! and a rejection test per refusal.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::hql::{lower, parse, Command, HqlError, HqlParams, HqlRow, Lowered};
use hakodb::query::query::Query;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "hako-hql-distinct-{tag}-{}",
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

fn doc(fields: Vec<(&str, Value)>) -> HakoDoc {
    let mut doc = HakoDoc::default();
    for (name, value) in fields {
        doc.insert(name, value);
    }
    doc
}

/// The fixture: five users - two in `eng`, two in `sales`, one without a
/// department - and a field named `distinct` on the last one (the keyword
/// is only the flag when a projection follows it).
fn fixture(tag: &str) -> (Hako, std::path::PathBuf) {
    let dir = temp_dir(tag);
    let db = open(&dir);
    let rows: Vec<(&str, Option<&str>, &str, i64)> = vec![
        ("u1", Some("eng"), "alice", 1),
        ("u2", Some("eng"), "bob", 2),
        ("u3", Some("sales"), "carol", 1),
        ("u4", Some("sales"), "dave", 2),
        ("u5", None, "erin", 1),
    ];
    for (id, dept, name, level) in rows {
        let mut fields = vec![("name", Value::String(name.into())), ("level", Value::Int(level))];
        if let Some(dept) = dept {
            fields.push(("dept", Value::String(dept.into())));
        }
        if id == "u5" {
            fields.push(("distinct", Value::String("kept".into())));
        }
        db.put_owned("users", id, doc(fields)).expect("put");
    }
    (db, dir)
}

/// The lowered statement of a one-statement script.
fn lower_one(script: &str, params: &HqlParams) -> Lowered {
    let statements = parse(script).expect("parse");
    assert_eq!(statements.len(), 1, "the script must hold one statement");
    lower(&statements[0], params).expect("lower")
}

/// The column with the given name.
fn column<'a>(row: &'a HqlRow, name: &str) -> &'a Value {
    row.fields
        .iter()
        .find(|(column, _)| column == name)
        .map(|(_, value)| value)
        .unwrap_or_else(|| panic!("the column `{name}`"))
}

/// The script must fail with a **plan** error carrying the needle.
fn assert_plan_error(db: &Hako, script: &str, needle: &str) {
    match db.hql(script, &HqlParams::new()) {
        Err(HqlError::Plan { message }) => {
            assert!(message.contains(needle), "the message: {message}");
        }
        other => panic!("expected a plan error, got {other:?}"),
    }
}

/// The HQL rows' ids.
fn ids(rows: &[HqlRow]) -> Vec<String> {
    rows.iter().map(|row| row.id.clone()).collect()
}

// ------------------------------------------------------------- the command

/// The **differential**: the HQL command and the engine's own query answer
/// the same rows - the same values, the same count, the same order.
#[test]
fn the_hql_distinct_answers_the_engine_query() {
    let (db, _dir) = fixture("differential");
    let rows = db
        .hql("SELECT DISTINCT dept FROM users", &HqlParams::new())
        .expect("hql");
    let engine = db
        .query(Query::new("users").select("dept").distinct("dept"))
        .expect("query");
    assert_eq!(rows.len(), engine.len(), "the same count");
    let engine_ids: Vec<String> = engine.iter().map(|(id, _)| id.clone()).collect();
    assert_eq!(ids(&rows), engine_ids, "the same rows, in the same order");
    for (row, (_, doc)) in rows.iter().zip(engine.iter()) {
        let hql = row.fields.iter().find(|(name, _)| name == "dept");
        let engine_value = doc.get("dept");
        match (hql, engine_value) {
            (Some((_, Value::String(value))), Some(Value::String(other))) => {
                assert_eq!(value, other, "the same value");
            }
            (None, None) => {}
            (hql, engine_value) => {
                panic!("the same value: the HQL {hql:?} vs the engine {engine_value:?}")
            }
        }
    }
}

/// One distinct field: one row per value - the missing field is one group
/// of its own (the SQL rule).
#[test]
fn the_hql_distinct_keeps_one_row_per_value() {
    let (db, _dir) = fixture("one-field");
    let rows = db
        .hql("SELECT DISTINCT dept FROM users", &HqlParams::new())
        .expect("hql");
    assert_eq!(rows.len(), 3, "eng, sales and the missing one");
    let mut values: Vec<String> = rows
        .iter()
        .map(|row| match row.fields.iter().find(|(name, _)| name == "dept") {
            Some((_, Value::String(value))) => value.clone(),
            None => "<null>".to_string(),
            Some((_, other)) => panic!("the department is a string: {other:?}"),
        })
        .collect();
    values.sort();
    assert_eq!(
        values,
        vec!["<null>".to_string(), "eng".to_string(), "sales".to_string()]
    );
    // The row without a department is one row - and it carries **no**
    // column (the HQL's rule: a missing field is an absent column).
    let without = rows
        .iter()
        .find(|row| !row.fields.iter().any(|(name, _)| name == "dept"))
        .expect("the row without a department");
    assert_eq!(without.id, "u5");
}

/// Several distinct fields key the de-dup together (the SQL rule: the
/// distinct applies to the whole projected row).
#[test]
fn the_hql_distinct_keys_the_whole_row() {
    let (db, _dir) = fixture("several");
    let rows = db
        .hql("SELECT DISTINCT dept, name FROM users", &HqlParams::new())
        .expect("hql");
    assert_eq!(rows.len(), 5, "every (dept, name) pair is its own key");
}

/// The `WHERE` filters before the de-dup (the engine's rule).
#[test]
fn the_hql_distinct_carries_the_where() {
    let (db, _dir) = fixture("where");
    let rows = db
        .hql("SELECT DISTINCT dept FROM users WHERE level = 1", &HqlParams::new())
        .expect("hql");
    assert_eq!(rows.len(), 3, "eng, sales and the missing one (u5 is level 1)");
}

/// The `ORDER BY` ranks the distinct rows (the engine's rule).
#[test]
fn the_hql_distinct_carries_the_order_by() {
    let (db, _dir) = fixture("order");
    let rows = db
        .hql("SELECT DISTINCT level FROM users ORDER BY level", &HqlParams::new())
        .expect("hql");
    let levels: Vec<Value> = rows.iter().map(|row| column(row, "level").clone()).collect();
    assert_eq!(
        levels,
        vec![Value::Int(1), Value::Int(2)],
        "the distinct rows, ranked"
    );
}

/// The `LIMIT`/`OFFSET` count the **distinct** rows (the SQL rule - the
/// engine cuts the page after the de-dup).
#[test]
fn the_hql_distinct_page_counts_the_distinct_rows() {
    let (db, _dir) = fixture("page");
    let all = db
        .hql("SELECT DISTINCT level FROM users ORDER BY level", &HqlParams::new())
        .expect("hql");
    let limited = db
        .hql(
            "SELECT DISTINCT level FROM users ORDER BY level LIMIT 1",
            &HqlParams::new(),
        )
        .expect("hql");
    let offset = db
        .hql(
            "SELECT DISTINCT level FROM users ORDER BY level OFFSET 1",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(limited.len(), 1);
    assert_eq!(offset.len(), all.len() - 1, "the offset skips a distinct row");
    assert_eq!(column(&limited[0], "level"), &Value::Int(1));
    assert_eq!(column(&offset[0], "level"), &Value::Int(2));
}

/// The point-read form answers the one row (the de-dup is a no-op there).
#[test]
fn the_hql_distinct_answers_the_point_read() {
    let (db, _dir) = fixture("point-read");
    let rows = db
        .hql("SELECT DISTINCT dept FROM users/u1", &HqlParams::new())
        .expect("hql");
    assert_eq!(rows.len(), 1, "the point read answers one row");
    assert_eq!(rows[0].id, "u1");
    assert_eq!(column(&rows[0], "dept"), &Value::String("eng".into()));
}

/// The keyword is only the flag when a projection follows it: `SELECT
/// distinct FROM c` reads the **field** `distinct` (the same rule the
/// aggregate names follow).
#[test]
fn the_distinct_keyword_without_a_projection_reads_the_field() {
    let (db, _dir) = fixture("field-name");
    let rows = db
        .hql("SELECT distinct FROM users", &HqlParams::new())
        .expect("hql");
    assert_eq!(rows.len(), 5, "the plain projection");
    let carrying = rows
        .iter()
        .filter(|row| row.fields.iter().any(|(name, _)| name == "distinct"))
        .count();
    assert_eq!(carrying, 1, "only u5 carries the field");
}

// ---------------------------------------------------------- the plan parity

/// The lowered command carries the projection **and** the distinct fields -
/// the engine's de-dup needs both.
#[test]
fn the_lowered_distinct_carries_the_projection_and_the_keys() {
    let lowered = lower_one("SELECT DISTINCT dept FROM users", &HqlParams::new());
    assert!(matches!(lowered.command, Command::Query));
    assert_eq!(lowered.query.projection, vec!["dept".to_string()]);
    assert_eq!(lowered.query.distinct, vec!["dept".to_string()]);
    let several = lower_one("SELECT DISTINCT dept, name FROM users", &HqlParams::new());
    assert_eq!(
        several.query.distinct,
        vec!["dept".to_string(), "name".to_string()]
    );
    // A plain `SELECT` carries no distinct keys.
    let plain = lower_one("SELECT dept FROM users", &HqlParams::new());
    assert!(plain.query.distinct.is_empty());
}

// ------------------------------------------------------------ the refusals

/// `SELECT DISTINCT *` is refused: the engine de-duplicates on the
/// **selected fields**, and `*` names none.
#[test]
fn the_hql_refuses_a_distinct_star() {
    let (db, _dir) = fixture("refuse-star");
    assert_plan_error(&db, "SELECT DISTINCT * FROM users", "named columns");
}

/// A `DISTINCT` over an expression is refused: the engine's keys are
/// fields.
#[test]
fn the_hql_refuses_a_distinct_expression() {
    let (db, _dir) = fixture("refuse-expression");
    assert_plan_error(
        &db,
        "SELECT DISTINCT lower(name) AS l FROM users",
        "must be a field",
    );
}

/// A `DISTINCT` with an aggregate is refused: the aggregate answers a
/// value, not a row set.
#[test]
fn the_hql_refuses_a_distinct_with_an_aggregate() {
    let (db, _dir) = fixture("refuse-aggregate");
    assert_plan_error(
        &db,
        "SELECT DISTINCT dept, COUNT(*) FROM users",
        "aggregate",
    );
}

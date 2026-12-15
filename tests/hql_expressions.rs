//! #628: the HQL expression layer - the arithmetic, the function set and
//! `timestamp()` - computes the output columns over the projected rows, and
//! the filter's constant expressions lower to the engine's constants.
//!
//! The discipline is the study's §18: a differential test per statement
//! shape, a plan-parity test per lowering, and a rejection test per refusal.

use std::sync::Arc;

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::hql::{lower, parse, HqlError, HqlParams, HqlRow, Lowered};
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "hako-hql-expr-{tag}-{}",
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

/// The fixture: three users, one of them without a profile.
fn fixture(tag: &str) -> (Hako, std::path::PathBuf) {
    let dir = temp_dir(tag);
    let db = open(&dir);
    let mut alice = HakoDoc::default();
    alice.insert("name", Value::String("Alice".into()));
    alice.insert("age", Value::Int(30));
    alice.insert("city", Value::String("paris".into()));
    alice.insert("score", Value::Float(10.5));
    alice.insert("created_at", Value::Timestamp(1_767_225_600_000_000));
    alice.insert("profile", map(vec![("city", Value::String("paris".into()))]));
    db.put_owned("users", "u1", alice).expect("put");
    let mut bob = HakoDoc::default();
    bob.insert("name", Value::String("bob".into()));
    bob.insert("age", Value::Int(25));
    bob.insert("city", Value::String("rome".into()));
    bob.insert("score", Value::Float(20.0));
    bob.insert("created_at", Value::Timestamp(1_749_945_600_000_000));
    db.put_owned("users", "u2", bob).expect("put");
    let mut carol = HakoDoc::default();
    carol.insert("name", Value::String("carol".into()));
    carol.insert("age", Value::Int(35));
    carol.insert("city", Value::String("oslo".into()));
    carol.insert("score", Value::Int(5));
    carol.insert("created_at", Value::Timestamp(1_780_272_000_000_000));
    db.put_owned("users", "u3", carol).expect("put");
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

/// The ids of the rows, sorted - the engine's scan order is its own.
fn ids(rows: &[HqlRow]) -> Vec<String> {
    let mut ids: Vec<String> = rows.iter().map(|row| row.id.clone()).collect();
    ids.sort();
    ids
}

/// The row of an id.
fn row<'a>(rows: &'a [HqlRow], id: &str) -> &'a HqlRow {
    rows.iter().find(|row| row.id == id).expect("the row")
}

/// The error of a script - the parse, the plan or the runtime one.
fn error_of(db: &Hako, script: &str, params: &HqlParams) -> HqlError {
    db.hql(script, params).expect_err("the script must fail")
}

// ---------------------------------------------------------------- the arithmetic

#[test]
fn the_arithmetic_computes_the_output_column() {
    let (db, dir) = fixture("arith");
    let script = "SELECT name, age * 2 AS doubleAge FROM users";
    let hql = db.hql(script, &HqlParams::new()).expect("hql");
    assert_eq!(ids(&hql), vec!["u1", "u2", "u3"]);
    assert_eq!(column(row(&hql, "u1"), "doubleAge"), Some(Value::Int(60)));
    assert_eq!(column(row(&hql, "u2"), "doubleAge"), Some(Value::Int(50)));
    assert_eq!(column(row(&hql, "u3"), "doubleAge"), Some(Value::Int(70)));
    // The same rows the hand-written Rust query answers.
    let mut expected = Query::new("users");
    expected.projection = vec!["name".to_string(), "age".to_string()];
    let rust = db
        .query_projected(expected, &["name".to_string(), "age".to_string()])
        .expect("query");
    let mut rust_ids: Vec<String> = rust.iter().map(|(id, _)| id.clone()).collect();
    rust_ids.sort();
    assert_eq!(ids(&hql), rust_ids);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_projection_pushes_the_expression_paths_down() {
    let script = "SELECT concat(city, '-', name) AS tag, score * 2 AS double FROM users";
    let lowered = lower_one(script, &HqlParams::new());
    // The engine's projection carries the paths the expressions read - the
    // pushdown is preserved (the study §6).
    assert_eq!(
        lowered.query.projection,
        vec!["city".to_string(), "name".to_string(), "score".to_string()]
    );
    assert_eq!(lowered.projection.columns[0].name, "tag");
    assert_eq!(lowered.projection.columns[1].name, "double");
}

#[test]
fn the_int_division_is_a_float_and_the_precedence_holds() {
    let (db, dir) = fixture("div");
    let hql = db
        .hql(
            "SELECT age / 2 AS half, age + 2 * 3 AS weighted, (age + 2) * 3 AS grouped FROM users",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(column(row(&hql, "u1"), "half"), Some(Value::Float(15.0)));
    assert_eq!(
        column(row(&hql, "u1"), "weighted"),
        Some(Value::Int(36))
    );
    assert_eq!(
        column(row(&hql, "u1"), "grouped"),
        Some(Value::Int(96))
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_negative_literal_and_the_unary_minus_work() {
    let (db, dir) = fixture("neg");
    let hql = db
        .hql(
            "SELECT -age AS negated, 0 - age AS opposite FROM users",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(column(row(&hql, "u1"), "negated"), Some(Value::Int(-30)));
    assert_eq!(
        column(row(&hql, "u1"), "opposite"),
        Some(Value::Int(-30))
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_float_arithmetic_stays_a_float() {
    let (db, dir) = fixture("float");
    let hql = db
        .hql("SELECT score * 2 AS doubled FROM users", &HqlParams::new())
        .expect("hql");
    assert_eq!(column(row(&hql, "u1"), "doubled"), Some(Value::Float(21.0)));
    std::fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------- the functions

#[test]
fn the_function_set_computes_its_columns() {
    let (db, dir) = fixture("functions");
    let hql = db
        .hql(
            "SELECT lower(name) AS low, upper(name) AS high, length(name) AS len, \
             concat(city, '-', name) AS tag, abs(0 - age) AS distance, \
             round(score) AS rounded, floor(score) AS down, ceil(score) AS up \
             FROM users WHERE name = 'Alice'",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(hql.len(), 1);
    assert_eq!(column(&hql[0], "low"), Some(Value::String("alice".into())));
    assert_eq!(column(&hql[0], "high"), Some(Value::String("ALICE".into())));
    assert_eq!(column(&hql[0], "len"), Some(Value::Int(5)));
    assert_eq!(
        column(&hql[0], "tag"),
        Some(Value::String("paris-Alice".into()))
    );
    assert_eq!(column(&hql[0], "distance"), Some(Value::Int(30)));
    assert_eq!(column(&hql[0], "rounded"), Some(Value::Float(11.0)));
    assert_eq!(column(&hql[0], "down"), Some(Value::Float(10.0)));
    assert_eq!(column(&hql[0], "up"), Some(Value::Float(11.0)));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_timestamp_function_converts_the_iso_string() {
    let (db, dir) = fixture("timestamp");
    let script = "SELECT name FROM users WHERE created_at >= timestamp('2026-01-01T00:00:00Z')";
    let lowered = lower_one(script, &HqlParams::new());
    // The plan's filter value is the converted timestamp - the same type as
    // the stored value (the study §12.3).
    assert_eq!(lowered.query.filters.len(), 1);
    assert_eq!(
        lowered.query.filters[0].value,
        Value::Timestamp(1_767_225_600_000_000)
    );
    let hql = db.hql(script, &HqlParams::new()).expect("hql");
    assert_eq!(ids(&hql), vec!["u1", "u3"]);
    // The same rows the hand-written Rust query answers.
    let mut expected = Query::new("users")
        .where_filter("created_at", Operator::Gte, Value::Timestamp(1_767_225_600_000_000));
    expected.projection = vec!["name".to_string()];
    let rust = db.query(expected).expect("query");
    let mut rust_ids: Vec<String> = rust.iter().map(|(id, _)| id.clone()).collect();
    rust_ids.sort();
    assert_eq!(ids(&hql), rust_ids);
    std::fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------- the filters

#[test]
fn the_constant_expression_in_the_filter_is_evaluated_at_plan_time() {
    let (db, dir) = fixture("constant");
    let script = "SELECT name FROM users WHERE age >= 20 + 5";
    let lowered = lower_one(script, &HqlParams::new());
    assert_eq!(lowered.query.filters.len(), 1);
    assert_eq!(lowered.query.filters[0].value, Value::Int(25));
    let hql = db.hql(script, &HqlParams::new()).expect("hql");
    assert_eq!(ids(&hql), vec!["u1", "u2", "u3"]);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_constant_expression_with_a_parameter_is_evaluated_at_plan_time() {
    let (db, dir) = fixture("constant-param");
    let script = "SELECT name FROM users WHERE age >= $min + 5";
    let params = HqlParams::new().with("min", Value::Int(20));
    let lowered = lower_one(script, &params);
    assert_eq!(lowered.query.filters[0].value, Value::Int(25));
    let hql = db.hql(script, &params).expect("hql");
    assert_eq!(ids(&hql), vec!["u1", "u2", "u3"]);
    std::fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------- the absent

#[test]
fn the_absent_operand_makes_the_column_absent() {
    let (db, dir) = fixture("absent");
    let hql = db
        .hql(
            "SELECT name, profile.city AS city, upper(profile.city) AS shout FROM users",
            &HqlParams::new(),
        )
        .expect("hql");
    // u2 has no profile - the column is absent, not a NULL.
    let bob = hql.iter().find(|row| row.id == "u2").expect("bob");
    assert_eq!(column(bob, "city"), None);
    assert_eq!(column(bob, "shout"), None);
    let alice = hql.iter().find(|row| row.id == "u1").expect("alice");
    assert_eq!(column(alice, "city"), Some(Value::String("paris".into())));
    assert_eq!(
        column(alice, "shout"),
        Some(Value::String("PARIS".into()))
    );
    std::fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------- the refusals

#[test]
fn the_unknown_function_is_a_parse_error() {
    let (db, dir) = fixture("unknown-function");
    let error = error_of(&db, "SELECT foo(name) AS x FROM users", &HqlParams::new());
    assert!(matches!(error, HqlError::Parse { .. }), "{error:?}");
    assert!(error.to_string().contains("unknown function `foo`"), "{error}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_expression_needs_an_alias() {
    let (db, dir) = fixture("alias");
    let error = error_of(&db, "SELECT age * 2 FROM users", &HqlParams::new());
    assert!(matches!(error, HqlError::Parse { .. }), "{error:?}");
    assert!(
        error.to_string().contains("an expression needs an alias"),
        "{error}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_arity_is_checked_at_parse_time() {
    let (db, dir) = fixture("arity");
    let error = error_of(
        &db,
        "SELECT lower(name, city) AS x FROM users",
        &HqlParams::new(),
    );
    assert!(matches!(error, HqlError::Parse { .. }), "{error:?}");
    assert!(
        error.to_string().contains("needs exactly one argument"),
        "{error}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_arithmetic_on_the_left_side_is_a_parse_error() {
    let (db, dir) = fixture("left-side");
    let error = error_of(
        &db,
        "SELECT name FROM users WHERE age + 1 > 5",
        &HqlParams::new(),
    );
    assert!(matches!(error, HqlError::Parse { .. }), "{error:?}");
    assert!(
        error.to_string().contains("the left side of a comparison"),
        "{error}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_field_reference_in_a_filter_value_is_a_plan_error() {
    let (db, dir) = fixture("field-value");
    let error = error_of(
        &db,
        "SELECT name FROM users WHERE age >= score",
        &HqlParams::new(),
    );
    assert!(matches!(error, HqlError::Plan { .. }), "{error:?}");
    assert!(
        error.to_string().contains("a field path cannot be a value here"),
        "{error}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_unbound_parameter_is_a_plan_error() {
    let (db, dir) = fixture("unbound");
    let error = error_of(
        &db,
        "SELECT age + $missing AS x FROM users",
        &HqlParams::new(),
    );
    assert!(matches!(error, HqlError::Plan { .. }), "{error:?}");
    assert!(
        error.to_string().contains("parameter `$missing` was not bound"),
        "{error}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_constant_expression_that_cannot_be_evaluated_is_a_plan_error() {
    let (db, dir) = fixture("bad-constant");
    let error = error_of(
        &db,
        "SELECT name FROM users WHERE age >= 1 / 0",
        &HqlParams::new(),
    );
    assert!(matches!(error, HqlError::Plan { .. }), "{error:?}");
    assert!(
        error.to_string().contains("cannot divide by zero"),
        "{error}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_non_numeric_operand_is_a_runtime_error() {
    let (db, dir) = fixture("types");
    let error = error_of(&db, "SELECT name + 1 AS x FROM users", &HqlParams::new());
    assert!(matches!(error, HqlError::Runtime { .. }), "{error:?}");
    assert!(
        error.to_string().contains("cannot add `String` and `Int`"),
        "{error}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_stored_null_is_not_an_absent_field() {
    let (db, dir) = fixture("null");
    let mut doc = HakoDoc::default();
    doc.insert("name", Value::Null);
    db.put_owned("users", "u4", doc).expect("put");
    let error = error_of(
        &db,
        "SELECT name + 1 AS x FROM users WHERE name IS NULL",
        &HqlParams::new(),
    );
    assert!(matches!(error, HqlError::Runtime { .. }), "{error:?}");
    assert!(
        error.to_string().contains("cannot add `Null` and `Int`"),
        "{error}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_malformed_timestamp_is_a_runtime_error() {
    let (db, dir) = fixture("bad-timestamp");
    let error = error_of(
        &db,
        "SELECT timestamp('2026-01-01') AS x FROM users",
        &HqlParams::new(),
    );
    assert!(matches!(error, HqlError::Runtime { .. }), "{error:?}");
    assert!(
        error.to_string().contains("is not an ISO-8601 timestamp"),
        "{error}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

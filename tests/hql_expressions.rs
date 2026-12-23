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

// ------------------------------------------- #756 COALESCE / IFNULL / CASE

#[test]
fn coalesce_and_ifnull_default_absent_values() {
    let (db, dir) = fixture("coalesce");
    let mut dave = HakoDoc::default();
    dave.insert("name", Value::String("dave".into()));
    dave.insert("city", Value::Null);
    db.put_owned("users", "u4", dave).expect("put");
    let rows = db
        .hql(
            "SELECT name, COALESCE(profile.city, city, 'unknown') AS where, IFNULL(profile.city, 'none') AS ifn FROM users",
            &HqlParams::new(),
        )
        .expect("hql");
    let row = |id: &str| -> &HqlRow { rows.iter().find(|r| r.id == id).expect("row") };
    // u1 has a profile: the first present argument wins.
    assert_eq!(column(row("u1"), "where"), Some(Value::String("paris".into())));
    // u2 has no profile: `profile.city` is absent, `city` is present.
    assert_eq!(column(row("u2"), "where"), Some(Value::String("rome".into())));
    assert_eq!(column(row("u2"), "ifn"), Some(Value::String("none".into())));
    // u4 carries a stored NULL: it is a PRESENT value and is returned as-is.
    assert_eq!(column(row("u4"), "where"), Some(Value::Null));
    assert_eq!(column(row("u4"), "ifn"), Some(Value::String("none".into())));
    // All absent: the column is absent.
    let mut eve = HakoDoc::default();
    eve.insert("name", Value::String("eve".into()));
    db.put_owned("users", "u5", eve).expect("put");
    let rows = db
        .hql(
            "SELECT COALESCE(profile.city, missing.field) AS nothing, IFNULL(profile.city, missing.field) AS nothing2 FROM users",
            &HqlParams::new(),
        )
        .expect("hql");
    let eve = rows.iter().find(|r| r.id == "u5").expect("eve");
    assert_eq!(column(eve, "nothing"), None);
    assert_eq!(column(eve, "nothing2"), None);
    // The engine's projection carried every path the expressions read.
    let lowered = lower_one(
        "SELECT COALESCE(profile.city, city) AS where FROM users",
        &HqlParams::new(),
    );
    assert!(lowered.query.projection.contains(&"profile.city".to_string()));
    assert!(lowered.query.projection.contains(&"city".to_string()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn coalesce_and_ifnull_arity_is_a_parse_error() {
    let (db, dir) = fixture("coalesce-arity");
    assert!(matches!(
        error_of(&db, "SELECT COALESCE(age) AS x FROM users", &HqlParams::new()),
        HqlError::Parse { .. }
    ));
    assert!(matches!(
        error_of(&db, "SELECT IFNULL(age) AS x FROM users", &HqlParams::new()),
        HqlError::Parse { .. }
    ));
    assert!(matches!(
        error_of(&db, "SELECT IFNULL(age, 1, 2) AS x FROM users", &HqlParams::new()),
        HqlError::Parse { .. }
    ));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn case_when_shapes_the_projection_with_short_circuit() {
    let (db, dir) = fixture("case");
    let mut dave = HakoDoc::default();
    dave.insert("name", Value::String("dave".into()));
    dave.insert("city", Value::Null);
    db.put_owned("users", "u4", dave).expect("put");
    let rows = db
        .hql(
            "SELECT name, CASE WHEN age >= 30 THEN 'senior' WHEN age >= 25 THEN 'mid' ELSE 'other' END AS tier FROM users",
            &HqlParams::new(),
        )
        .expect("hql");
    let row = |id: &str| -> &HqlRow { rows.iter().find(|r| r.id == id).expect("row") };
    assert_eq!(column(row("u1"), "tier"), Some(Value::String("senior".into())));
    assert_eq!(column(row("u2"), "tier"), Some(Value::String("mid".into())));
    // u1 scores 10.5 (Float(Int?)): the first matching WHEN wins.
    // u3 is 35 -> senior; u4 lacks `age`: every condition is UNKNOWN/False,
    // so ELSE applies.
    assert_eq!(column(row("u4"), "tier"), Some(Value::String("other".into())));

    // No ELSE and no match -> absent column.
    let ancient_rows = db
        .hql(
            "SELECT name, CASE WHEN age >= 100 THEN 'old' END AS ancient FROM users",
            &HqlParams::new(),
        )
        .expect("hql");
    let ancient = ancient_rows.iter().find(|r| r.id == "u1").expect("u1");
    assert_eq!(column(ancient, "ancient"), None);

    // Short-circuit: the untaken branch holds a would-be runtime error
    // (1 / 0); the taken branch evaluates cleanly.
    let safe_rows = db
        .hql(
            "SELECT name, CASE WHEN name EXISTS THEN 'ok' ELSE 1 / 0 END AS safe FROM users",
            &HqlParams::new(),
        )
        .expect("hql");
    let safe = safe_rows.iter().find(|r| r.id == "u1").expect("u1");
    assert_eq!(column(safe, "safe"), Some(Value::String("ok".into())));

    // A stored NULL in the condition is a present value compared normally.
    let city_rows = db
        .hql(
            "SELECT name, CASE WHEN city IS NULL THEN 'null-city' WHEN city EXISTS THEN 'has' END AS has_city FROM users",
            &HqlParams::new(),
        )
        .expect("hql");
    let city_row = |id: &str| -> &HqlRow { city_rows.iter().find(|r| r.id == id).expect("city row") };
    assert_eq!(column(city_row("u4"), "has_city"), Some(Value::String("null-city".into())));
    assert_eq!(column(city_row("u1"), "has_city"), Some(Value::String("has".into())));

    // The lowered projection carries every path the CASE reads (cond + arms).
    let lowered = lower_one(
        "SELECT CASE WHEN age > 1 THEN city ELSE name END AS x FROM users",
        &HqlParams::new(),
    );
    for path in ["age", "city", "name"] {
        assert!(lowered.query.projection.contains(&path.to_string()), "{path}: {:?}", lowered.query.projection);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn case_is_refused_outside_projections() {
    let (db, dir) = fixture("case-refuse");
    // Inside a WHERE value: the filter values are constants.
    let error = error_of(
        &db,
        "SELECT name FROM users WHERE age = (CASE WHEN age > 1 THEN 1 ELSE 2 END)",
        &HqlParams::new(),
    );
    assert!(
        matches!(error, HqlError::Plan { .. }),
        "a CASE in a filter value must be a plan error: {error:?}"
    );
    // Inside a DISTINCT key.
    let error = error_of(
        &db,
        "SELECT DISTINCT CASE WHEN age > 1 THEN city ELSE name END AS x FROM users",
        &HqlParams::new(),
    );
    assert!(
        matches!(error, HqlError::Plan { .. }),
        "a CASE in a DISTINCT key must be a plan error: {error:?}"
    );
    // Inside an aggregate argument - the parser refuses it (the aggregate
    // argument must be a field path).
    let error = error_of(
        &db,
        "SELECT SUM(CASE WHEN age > 1 THEN 1 ELSE 0 END) FROM users",
        &HqlParams::new(),
    );
    assert!(matches!(error, HqlError::Parse { .. } | HqlError::Plan { .. }), "{error:?}");
    // A CASE without WHEN is a parse error.
    assert!(matches!(
        error_of(&db, "SELECT CASE age WHEN 1 THEN 'a' END AS x FROM users", &HqlParams::new()),
        HqlError::Parse { .. }
    ));
    let _ = std::fs::remove_dir_all(&dir);
}

//! #679: the HQL **aggregate commands** answer the **same rows** as the
//! equivalent Rust API call, lower to the **expected `Query`**, and refuse
//! every shape the engine cannot answer - loudly.
//!
//! The discipline is the study's §18: a differential test per statement
//! shape, a plan-parity test per lowering, and a rejection test per refusal.

use std::collections::HashMap;
use std::sync::Arc;

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::hql::{lower, parse, HqlError, HqlParams, HqlRow, Lowered};
use hakodb::query::filter::{Filter, Operator};
use hakodb::query::query::{AggregateOp, Query};

fn temp_dir(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "hako-hql-agg-{tag}-{}",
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

/// The fixture: four users, two departments, two with a top-level score.
///
/// Every user carries a **nested** `profile.score` - the engine's flat
/// aggregation reads a top-level field only (the engine's bug, #680), the
/// grouped path reads the nested one.
fn fixture(tag: &str) -> (Hako, std::path::PathBuf) {
    let dir = temp_dir(tag);
    let db = open(&dir);
    let users = [
        ("u1", "alice", 30_i64, "eng", Some(10_i64), 10_i64),
        ("u2", "bob", 25, "ops", Some(20), 20),
        ("u3", "carol", 35, "eng", None, 30),
        ("u4", "dave", 25, "ops", None, 40),
    ];
    for (id, name, age, dept, score, profile_score) in users {
        let mut doc = HakoDoc::default();
        doc.insert("name", Value::String(name.into()));
        doc.insert("age", Value::Int(age));
        doc.insert("dept", Value::String(dept.into()));
        if let Some(score) = score {
            doc.insert("score", Value::Int(score));
        }
        doc.insert(
            "profile",
            map(vec![("score", Value::Int(profile_score))]),
        );
        db.put_owned("users", id, doc).expect("put");
    }
    (db, dir)
}

/// The lowered statement of a one-statement script.
fn lower_one(script: &str, params: &HqlParams) -> Lowered {
    let statements = parse(script).expect("parse");
    assert_eq!(statements.len(), 1, "the script must hold one statement");
    lower(&statements[0], params).expect("lower")
}

/// The HQL aggregate-only row and the engine's map must carry the same
/// values.
///
/// The values are the engine's `f64`s, so every column is a `Float`.
fn assert_same_aggregate<'a>(
    hql: &[HqlRow],
    rust: impl Iterator<Item = (&'a String, &'a f64)>,
) {
    let values: HashMap<&str, f64> = rust.map(|(name, value)| (name.as_str(), *value)).collect();
    assert_eq!(hql.len(), 1, "the aggregate-only command answers one row");
    assert_eq!(hql[0].id, "", "the row is not a document");
    assert_eq!(
        hql[0].fields.len(),
        values.len(),
        "the row carries every aggregate the engine answered"
    );
    for (name, value) in &hql[0].fields {
        let Value::Float(number) = value else {
            panic!("the aggregate values are the engine's f64s: {name}");
        };
        assert_eq!(Some(*number), values.get(name.as_str()).copied(), "the value of `{name}`");
    }
}

/// The HQL grouped rows and the engine's groups must be the same rows - the
/// same values, in the same order.
fn assert_same_groups(hql: &[HqlRow], rust: &[hakodb::query::query::GroupRow]) {
    assert_eq!(hql.len(), rust.len(), "the row count");
    for (row, group) in hql.iter().zip(rust.iter()) {
        assert_eq!(row.id, "", "the row is not a document");
        // The group key columns, then the aggregate columns.
        assert_eq!(
            row.fields.len(),
            group.key.len() + group.values.len(),
            "the row's columns"
        );
        for (index, (field, value)) in group.key.iter().enumerate() {
            assert_eq!(
                row.fields[index],
                (field.clone(), value.clone()),
                "the group key column"
            );
        }
        for (index, column) in row.fields.iter().skip(group.key.len()).enumerate() {
            let Value::Float(number) = column.1 else {
                panic!("the aggregate values are the engine's f64s: {}", column.0);
            };
            let expected = group
                .values
                .get(&column.0)
                .copied()
                .unwrap_or_else(|| panic!("the engine answered `{}`", column.0));
            assert_eq!(number, expected, "the aggregate column `{}`", column.0);
            let _ = index;
        }
    }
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

/// The script must fail with a **parse** error carrying the needle.
fn assert_parse_error(db: &Hako, script: &str, needle: &str) {
    match db.hql(script, &HqlParams::new()) {
        Err(HqlError::Parse { message, .. }) => {
            assert!(message.contains(needle), "the message: {message}");
        }
        other => panic!("expected a parse error, got {other:?}"),
    }
}

// ------------------------------------------------------------- the commands

#[test]
fn the_aggregate_only_command_answers_the_engines_row() {
    let (db, dir) = fixture("only");
    let hql = db
        .hql("SELECT COUNT(*), SUM(age) FROM users", &HqlParams::new())
        .expect("hql");
    let mut query = Query::new("users");
    query.aggregations.push(AggregateOp::Count);
    query.aggregations.push(AggregateOp::Sum("age".to_string()));
    let rust = db.execute_aggregation(query).expect("aggregation");
    assert_same_aggregate(&hql, rust.iter());
    // The columns are in the SELECT's order, and the engine's keys name
    // them.
    assert_eq!(hql[0].fields[0].0, "count");
    assert_eq!(hql[0].fields[1].0, "sum_age");
    assert_eq!(hql[0].fields[0].1, Value::Float(4.0));
    assert_eq!(hql[0].fields[1].1, Value::Float(115.0));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn every_aggregate_answers_the_engines_value() {
    let (db, dir) = fixture("ops");
    let hql = db
        .hql(
            "SELECT COUNT(*), SUM(age), AVG(age), MIN(age), MAX(age) FROM users",
            &HqlParams::new(),
        )
        .expect("hql");
    let mut query = Query::new("users");
    query.aggregations.push(AggregateOp::Count);
    query.aggregations.push(AggregateOp::Sum("age".to_string()));
    query.aggregations.push(AggregateOp::Avg("age".to_string()));
    query.aggregations.push(AggregateOp::Min("age".to_string()));
    query.aggregations.push(AggregateOp::Max("age".to_string()));
    let rust = db.execute_aggregation(query).expect("aggregation");
    assert_same_aggregate(&hql, rust.iter());
    assert_eq!(hql[0].fields[2].1, Value::Float(28.75));
    assert_eq!(hql[0].fields[3].1, Value::Float(25.0));
    assert_eq!(hql[0].fields[4].1, Value::Float(35.0));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_where_filters_the_aggregate() {
    let (db, dir) = fixture("where");
    let hql = db
        .hql(
            "SELECT COUNT(*), SUM(age) FROM users WHERE age >= 25 AND dept = 'eng'",
            &HqlParams::new(),
        )
        .expect("hql");
    let mut query = Query::new("users");
    query.filters.push(Filter {
        field: "age".to_string(),
        op: Operator::Gte,
        value: Value::Int(25),
    });
    query.filters.push(Filter {
        field: "dept".to_string(),
        op: Operator::Eq,
        value: Value::String("eng".into()),
    });
    query.aggregations.push(AggregateOp::Count);
    query.aggregations.push(AggregateOp::Sum("age".to_string()));
    let rust = db.execute_aggregation(query).expect("aggregation");
    assert_same_aggregate(&hql, rust.iter());
    assert_eq!(hql[0].fields[0].1, Value::Float(2.0));
    assert_eq!(hql[0].fields[1].1, Value::Float(65.0));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_grouped_command_answers_the_engines_groups() {
    let (db, dir) = fixture("grouped");
    let hql = db
        .hql(
            "SELECT dept, COUNT(*) FROM users GROUP BY dept",
            &HqlParams::new(),
        )
        .expect("hql");
    let mut query = Query::new("users");
    query.group_by.push("dept".to_string());
    query.aggregations.push(AggregateOp::Count);
    let rust = db.execute_grouped_aggregation(query).expect("grouped");
    assert_same_groups(&hql, &rust);
    assert_eq!(hql.len(), 2);
    assert_eq!(hql[0].fields[0], ("dept".to_string(), Value::String("eng".into())));
    assert_eq!(hql[0].fields[1], ("count".to_string(), Value::Float(2.0)));
    assert_eq!(hql[1].fields[0], ("dept".to_string(), Value::String("ops".into())));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_grouped_command_reads_a_nested_aggregate_field() {
    let (db, dir) = fixture("nested");
    let hql = db
        .hql(
            "SELECT dept, SUM(profile.score) FROM users GROUP BY dept",
            &HqlParams::new(),
        )
        .expect("hql");
    let mut query = Query::new("users");
    query.group_by.push("dept".to_string());
    query.aggregations.push(AggregateOp::Sum("profile.score".to_string()));
    let rust = db.execute_grouped_aggregation(query).expect("grouped");
    assert_same_groups(&hql, &rust);
    // eng: 10 + 30, ops: 20 + 40.
    assert_eq!(hql[0].fields[1], ("sum_profile.score".to_string(), Value::Float(40.0)));
    assert_eq!(hql[1].fields[1], ("sum_profile.score".to_string(), Value::Float(60.0)));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_group_keys_may_be_several() {
    let (db, dir) = fixture("twokeys");
    let hql = db
        .hql(
            "SELECT dept, age, COUNT(*) FROM users GROUP BY dept, age",
            &HqlParams::new(),
        )
        .expect("hql");
    let mut query = Query::new("users");
    query.group_by.push("dept".to_string());
    query.group_by.push("age".to_string());
    query.aggregations.push(AggregateOp::Count);
    let rust = db.execute_grouped_aggregation(query).expect("grouped");
    assert_same_groups(&hql, &rust);
    // eng/30, eng/35, ops/25 - bob and dave share the last group.
    assert_eq!(hql.len(), 3);
    assert_eq!(hql[2].fields[2], ("count".to_string(), Value::Float(2.0)));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_alias_renames_the_aggregate_column() {
    let (db, dir) = fixture("alias");
    let hql = db
        .hql(
            "SELECT COUNT(*) AS n, SUM(age) AS total FROM users",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(hql[0].fields[0].0, "n");
    assert_eq!(hql[0].fields[1].0, "total");
    assert_eq!(hql[0].fields[0].1, Value::Float(4.0));
    assert_eq!(hql[0].fields[1].1, Value::Float(115.0));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_absent_aggregate_is_absent_from_the_row() {
    let (db, dir) = fixture("absent");
    // The filter matches no user, so the engine answers no value at all -
    // it leaves the `min_score` key absent, and the column is absent too.
    let hql = db
        .hql(
            "SELECT MIN(score) FROM users WHERE dept = 'missing'",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(hql.len(), 1);
    assert!(hql[0].fields.is_empty(), "the row carries no column");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_order_by_and_the_limit_apply_to_the_groups() {
    let (db, dir) = fixture("page");
    let hql = db
        .hql(
            "SELECT dept, COUNT(*) FROM users GROUP BY dept ORDER BY dept DESC LIMIT 1",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(hql.len(), 1);
    assert_eq!(hql[0].fields[0], ("dept".to_string(), Value::String("ops".into())));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_cursor_window_applies_to_the_groups() {
    let (db, dir) = fixture("cursor");
    let hql = db
        .hql(
            "SELECT dept, COUNT(*) FROM users GROUP BY dept ORDER BY dept CURSOR AFTER('eng')",
            &HqlParams::new(),
        )
        .expect("hql");
    // The groups after "eng": only "ops".
    assert_eq!(hql.len(), 1);
    assert_eq!(hql[0].fields[0], ("dept".to_string(), Value::String("ops".into())));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_order_by_must_name_a_group_field() {
    let (db, dir) = fixture("orderby");
    // The engine's rule - the ORDER BY names a GROUP BY field. The engine
    // refuses it, loudly (a runtime error).
    match db.hql(
        "SELECT dept, COUNT(*) FROM users GROUP BY dept ORDER BY age",
        &HqlParams::new(),
    ) {
        Err(HqlError::Runtime { message, .. }) => {
            assert!(
                message.contains("GROUP BY field"),
                "the message: {message}"
            );
        }
        other => panic!("expected a runtime error, got {other:?}"),
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_plan_carries_the_ops_and_the_group_fields() {
    let script = "SELECT dept, COUNT(*) FROM users WHERE age >= 25 GROUP BY dept";
    let lowered = lower_one(script, &HqlParams::new());
    let mut expected = Query::new("users");
    expected.filters.push(Filter {
        field: "age".to_string(),
        op: Operator::Gte,
        value: Value::Int(25),
    });
    expected.group_by.push("dept".to_string());
    expected.aggregations.push(AggregateOp::Count);
    assert_eq!(lowered.query.collection, expected.collection, "the collection");
    assert_eq!(lowered.query.filters, expected.filters, "the filters");
    assert_eq!(lowered.query.group_by, expected.group_by, "the GROUP BY fields");
    assert_eq!(
        lowered.query.aggregations, expected.aggregations,
        "the aggregations"
    );
    assert!(
        lowered.query.projection.is_empty(),
        "the aggregate command carries no projection - the engine reads the fields itself"
    );
}

// -------------------------------------------------------------- the refusals

#[test]
fn the_count_of_a_field_is_refused() {
    let (db, dir) = fixture("count-field");
    assert_parse_error(&db, "SELECT COUNT(age) FROM users", "COUNT(*)");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_aggregate_only_command_refuses_a_plain_column() {
    let (db, dir) = fixture("plain");
    assert_plan_error(
        &db,
        "SELECT name, COUNT(*) FROM users",
        "cannot carry a plain column",
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_aggregate_only_command_refuses_the_order_the_limit_and_the_cursor() {
    let (db, dir) = fixture("shape");
    assert_plan_error(&db, "SELECT COUNT(*) FROM users ORDER BY age", "ORDER BY");
    assert_plan_error(&db, "SELECT COUNT(*) FROM users LIMIT 1", "LIMIT");
    assert_plan_error(&db, "SELECT COUNT(*) FROM users OFFSET 1", "LIMIT");
    assert_plan_error(
        &db,
        "SELECT COUNT(*) FROM users CURSOR AT(1)",
        "cursor",
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_grouped_command_refuses_a_column_that_is_not_a_group_field() {
    let (db, dir) = fixture("notgroup");
    assert_plan_error(
        &db,
        "SELECT name, COUNT(*) FROM users GROUP BY dept",
        "is not a GROUP BY field",
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_group_by_without_an_aggregate_is_refused() {
    let (db, dir) = fixture("nogroup");
    assert_plan_error(
        &db,
        "SELECT dept FROM users GROUP BY dept",
        "a `GROUP BY` needs an aggregate",
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_point_read_refuses_an_aggregate() {
    let (db, dir) = fixture("point");
    assert_plan_error(
        &db,
        "SELECT COUNT(*) FROM users/u1",
        "a point read cannot carry an aggregate",
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_aggregate_only_command_answers_a_nested_field() {
    let (db, dir) = fixture("nested-field");
    // #681: the flat aggregation reads a nested field through `get_path`
    // like the grouped path: 10 + 20 + 30 + 40 = 100.
    let rows = db
        .hql("SELECT SUM(profile.score) FROM users", &HqlParams::new())
        .expect("nested sum");
    let row = &rows[0];
    let sum = row
        .fields
        .iter()
        .find(|(name, _)| name == "sum_profile.score")
        .map(|(_, value)| match value {
            Value::Float(f) => *f,
            other => panic!("the sum is a float: {other:?}"),
        });
    assert_eq!(sum, Some(100.0));
    // The grouped path agrees with the flat one.
    let grouped = db
        .hql(
            "SELECT dept, SUM(profile.score) FROM users GROUP BY dept",
            &HqlParams::new(),
        )
        .expect("grouped nested sum");
    assert_eq!(grouped.len(), 2);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn an_unknown_function_is_still_a_parse_error() {
    let (db, dir) = fixture("unknown");
    assert_parse_error(&db, "SELECT total(age) FROM users", "unknown function");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_field_named_like_an_aggregate_is_still_a_field() {
    let (db, dir) = fixture("fieldname");
    // `count` without a `(` is a field, not an aggregate.
    let hql = db
        .hql("SELECT count FROM users WHERE count = 1", &HqlParams::new())
        .expect("hql");
    assert_eq!(hql.len(), 0);
    std::fs::remove_dir_all(&dir).ok();
}

// ----------------------------------------------------- #753 COUNT(DISTINCT)

/// The HQL `COUNT(DISTINCT field)` is the engine's `CountDistinct`: flat,
/// grouped, filtered and aliased, and it composes with `COUNT(*)`.
#[test]
fn count_distinct_is_the_engines_distinct_count() {
    let (db, dir) = fixture("count-distinct");
    let hql = db
        .hql(
            "SELECT COUNT(*), COUNT(DISTINCT dept) AS depts FROM users",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(hql.len(), 1);
    assert_eq!(hql[0].fields[0], ("count".to_string(), Value::Float(4.0)));
    assert_eq!(hql[0].fields[1], ("depts".to_string(), Value::Float(2.0)));

    // The default result name is the engine's `count_distinct_<field>`.
    let plain = db
        .hql("SELECT COUNT(DISTINCT dept) FROM users", &HqlParams::new())
        .expect("hql");
    assert_eq!(plain[0].fields, vec![("count_distinct_dept".to_string(), Value::Float(2.0))]);

    // The differential: the builder engine's own `AggregateOp::CountDistinct`.
    let rust = db
        .execute_aggregation(
            Query::new("users").aggregate(AggregateOp::CountDistinct("dept".into())),
        )
        .expect("agg");
    assert_eq!(rust.get("count_distinct_dept"), Some(&2.0));

    // The filtered form.
    let filtered = db
        .hql(
            "SELECT COUNT(DISTINCT dept) FROM users WHERE age >= 30",
            &HqlParams::new(),
        )
        .expect("hql");
    // age >= 30: u1 and u3, both in `eng` -> one distinct dept.
    assert_eq!(filtered[0].fields[0].1, Value::Float(1.0));

    // The grouped form: one distinct count per group.
    let grouped = db
        .hql(
            "SELECT dept, COUNT(DISTINCT age) FROM users GROUP BY dept",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(grouped.len(), 2);
    // eng: u1 (30), u3 (35) -> 2 distinct ages; ops: u2 and u4 both 25 -> 1.
    let by_dept: HashMap<String, f64> = grouped
        .iter()
        .map(|row| {
            let dept = match &row.fields[0].1 {
                Value::String(s) => s.clone(),
                other => panic!("dept: {other:?}"),
            };
            let count = match &row.fields[1].1 {
                Value::Float(v) => *v,
                other => panic!("count: {other:?}"),
            };
            (dept, count)
        })
        .collect();
    assert_eq!(by_dept.get("eng"), Some(&2.0));
    assert_eq!(by_dept.get("ops"), Some(&1.0));

    // The lowering carries the op (the operator's shape).
    let lowered = lower_one(
        "SELECT COUNT(DISTINCT dept) FROM users",
        &HqlParams::new(),
    );
    assert_eq!(
        lowered.query.aggregations,
        vec![AggregateOp::CountDistinct("dept".to_string())]
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn count_distinct_refusals() {
    let (db, dir) = fixture("count-distinct-refuse");
    assert_parse_error(&db, "SELECT COUNT(DISTINCT) FROM users", "needs a field");
    assert_parse_error(&db, "SELECT COUNT(DISTINCT *) FROM users", "name the field");
    assert_parse_error(
        &db,
        "SELECT COUNT(DISTINCT COUNT(age)) FROM users",
        "nested aggregate",
    );
    std::fs::remove_dir_all(&dir).ok();
}

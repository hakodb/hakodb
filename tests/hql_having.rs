//! #683: the HQL **`HAVING`** clause filters the **groups**, and it answers
//! the **same rows** as the equivalent Rust call - the engine's grouped
//! aggregation plus the filter over its groups.
//!
//! The discipline is the study's §18: a differential test per statement
//! shape, a plan-parity test per lowering, and a rejection test per refusal.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::hql::{lower, parse, Command, HqlError, HqlParams, HqlRow, Lowered};
use hakodb::query::query::{AggregateOp, GroupRow, Query};

fn temp_dir(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "hako-hql-having-{tag}-{}",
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

/// The fixture: five users in three departments.
///
/// `eng` and `ops` carry two users each, `sales` carries one. Only `alice`
/// and `bob` carry a top-level `score` - so `MIN(score)` is **absent** over
/// the `sales` group (the engine leaves the key absent).
fn fixture(tag: &str) -> (Hako, std::path::PathBuf) {
    let dir = temp_dir(tag);
    let db = open(&dir);
    let users = [
        ("u1", "alice", 30_i64, "eng", Some(10_i64)),
        ("u2", "bob", 25, "ops", Some(20)),
        ("u3", "carol", 35, "eng", None),
        ("u4", "dave", 25, "ops", None),
        ("u5", "eve", 40, "sales", None),
    ];
    for (id, name, age, dept, score) in users {
        let mut doc = HakoDoc::default();
        doc.insert("name", Value::String(name.into()));
        doc.insert("age", Value::Int(age));
        doc.insert("dept", Value::String(dept.into()));
        if let Some(score) = score {
            doc.insert("score", Value::Int(score));
        }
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

/// The script must fail with a **plan** error carrying the needle.
fn assert_plan_error(db: &Hako, script: &str, needle: &str) {
    match db.hql(script, &HqlParams::new()) {
        Err(HqlError::Plan { message }) => {
            assert!(message.contains(needle), "the message: {message}");
        }
        other => panic!("expected a plan error, got {other:?}"),
    }
}

/// The HQL rows and the engine's groups (filtered by the same rule) must be
/// the same rows - the same values, in the same order.
fn assert_same_groups(hql: &[HqlRow], rust: &[GroupRow]) {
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
        for column in row.fields.iter().skip(group.key.len()) {
            let Value::Float(number) = column.1 else {
                panic!("the aggregate values are the engine's f64s: {}", column.0);
            };
            let expected = group
                .values
                .get(&column.0)
                .copied()
                .unwrap_or_else(|| panic!("the engine answered `{}`", column.0));
            assert_eq!(number, expected, "the aggregate column `{}`", column.0);
        }
    }
}

/// The engine's grouped call, filtered by a rule over the groups' values.
fn rust_groups(db: &Hako, keep: impl Fn(&GroupRow) -> bool) -> Vec<GroupRow> {
    let mut query = Query::new("users");
    query.aggregations.push(AggregateOp::Count);
    query.group_by.push("dept".to_string());
    let groups = db.execute_grouped_aggregation(query).expect("grouped");
    groups.into_iter().filter(|group| keep(group)).collect()
}

// ------------------------------------------------------------- the clause

#[test]
fn the_having_filters_the_groups() {
    let (db, dir) = fixture("filter");
    let hql = db
        .hql(
            "SELECT dept, COUNT(*) FROM users GROUP BY dept HAVING count > 1",
            &HqlParams::new(),
        )
        .expect("hql");
    // The `sales` group carries one user - it is filtered out.
    assert_eq!(hql.len(), 2);
    assert_eq!(
        hql[0].fields[0],
        ("dept".to_string(), Value::String("eng".into()))
    );
    assert_eq!(hql[0].fields[1], ("count".to_string(), Value::Float(2.0)));
    assert_eq!(
        hql[1].fields[0],
        ("dept".to_string(), Value::String("ops".into()))
    );
    // The differential: the engine's groups, filtered by the same rule.
    let rust = rust_groups(&db, |group| group.values["count"] > 1.0);
    assert_same_groups(&hql, &rust);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_having_names_the_group_key() {
    let (db, dir) = fixture("key");
    let hql = db
        .hql(
            "SELECT dept, COUNT(*) FROM users GROUP BY dept HAVING dept = 'sales'",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(hql.len(), 1);
    assert_eq!(
        hql[0].fields[0],
        ("dept".to_string(), Value::String("sales".into()))
    );
    assert_eq!(hql[0].fields[1], ("count".to_string(), Value::Float(1.0)));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_having_names_an_aggregate() {
    let (db, dir) = fixture("aggregate");
    let hql = db
        .hql(
            "SELECT dept, SUM(age) FROM users GROUP BY dept HAVING sum_age > 50",
            &HqlParams::new(),
        )
        .expect("hql");
    // `eng` sums to 65, `ops` to 50, `sales` to 40.
    assert_eq!(hql.len(), 1);
    assert_eq!(
        hql[0].fields[0],
        ("dept".to_string(), Value::String("eng".into()))
    );
    assert_eq!(hql[0].fields[1], ("sum_age".to_string(), Value::Float(65.0)));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_having_names_the_alias() {
    let (db, dir) = fixture("alias");
    let hql = db
        .hql(
            "SELECT dept, COUNT(*) AS n FROM users GROUP BY dept HAVING n > 1",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(hql.len(), 2);
    assert_eq!(hql[0].fields[1], ("n".to_string(), Value::Float(2.0)));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_having_takes_a_disjunction() {
    let (db, dir) = fixture("or");
    let hql = db
        .hql(
            "SELECT dept, COUNT(*) FROM users GROUP BY dept HAVING dept = 'eng' OR dept = 'sales'",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(hql.len(), 2);
    assert_eq!(
        hql[0].fields[0],
        ("dept".to_string(), Value::String("eng".into()))
    );
    assert_eq!(
        hql[1].fields[0],
        ("dept".to_string(), Value::String("sales".into()))
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_having_takes_a_parameter() {
    let (db, dir) = fixture("param");
    let params = HqlParams::new().with("min", Value::Int(1));
    let hql = db
        .hql(
            "SELECT dept, COUNT(*) FROM users GROUP BY dept HAVING count > $min",
            &params,
        )
        .expect("hql");
    assert_eq!(hql.len(), 2);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_where_filters_the_documents_before_the_groups() {
    let (db, dir) = fixture("where");
    // The `WHERE` runs over the documents (the engine's filter), the
    // `HAVING` over the groups.
    let hql = db
        .hql(
            "SELECT dept, COUNT(*) FROM users WHERE age > 26 GROUP BY dept HAVING count > 1",
            &HqlParams::new(),
        )
        .expect("hql");
    // `age > 26` leaves alice (eng), carol (eng) and eve (sales).
    assert_eq!(hql.len(), 1);
    assert_eq!(
        hql[0].fields[0],
        ("dept".to_string(), Value::String("eng".into()))
    );
    std::fs::remove_dir_all(&dir).ok();
}

// ------------------------------------------------------- the clause's order

#[test]
fn the_having_runs_before_the_limit() {
    let (db, dir) = fixture("limit");
    // The engine's grouped call would cut the first group (`eng`) before
    // the filter - the clause runs **before** the limit (SQL's order), so
    // the `sales` group survives and the limit takes it.
    let hql = db
        .hql(
            "SELECT dept, COUNT(*) FROM users GROUP BY dept HAVING dept = 'sales' ORDER BY dept LIMIT 1",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(hql.len(), 1);
    assert_eq!(
        hql[0].fields[0],
        ("dept".to_string(), Value::String("sales".into()))
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_having_runs_before_the_offset() {
    let (db, dir) = fixture("offset");
    let hql = db
        .hql(
            "SELECT dept, COUNT(*) FROM users GROUP BY dept HAVING dept = 'sales' ORDER BY dept OFFSET 1",
            &HqlParams::new(),
        )
        .expect("hql");
    // The filter leaves the `sales` group, the offset skips it.
    assert_eq!(hql.len(), 0);
    std::fs::remove_dir_all(&dir).ok();
}

// --------------------------------------------------- the three-valued logic

#[test]
fn an_absent_aggregate_is_unknown() {
    let (db, dir) = fixture("unknown");
    // The `sales` group carries no `score`, so the engine leaves the
    // `min_score` key absent - the column is absent from the row.
    let hql = db
        .hql(
            "SELECT dept, MIN(score) FROM users GROUP BY dept HAVING min_score > 1",
            &HqlParams::new(),
        )
        .expect("hql");
    // The absent column is UNKNOWN - the group does not satisfy the clause.
    assert_eq!(hql.len(), 2);
    assert_eq!(
        hql[0].fields[0],
        ("dept".to_string(), Value::String("eng".into()))
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_negation_over_an_absent_column_stays_unknown() {
    let (db, dir) = fixture("negation");
    let hql = db
        .hql(
            "SELECT dept, MIN(score) FROM users GROUP BY dept HAVING NOT (min_score > 1)",
            &HqlParams::new(),
        )
        .expect("hql");
    // `NOT UNKNOWN` is UNKNOWN - the `sales` group (no `score`) is **not**
    // kept, and the other two groups fail the predicate.
    assert_eq!(hql.len(), 0);
    std::fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------- the plan parity

#[test]
fn the_plan_carries_the_clause_and_keeps_the_limit_out_of_the_query() {
    let lowered = lower_one(
        "SELECT dept, COUNT(*) FROM users GROUP BY dept HAVING count > 1 ORDER BY dept LIMIT 2 OFFSET 1",
        &HqlParams::new(),
    );
    // The engine's query: the ops and the group fields ride in it, and the
    // limit/offset stay **out** - the engine would cut the groups before
    // the filter.
    assert_eq!(lowered.query.aggregations, vec![AggregateOp::Count]);
    assert_eq!(lowered.query.group_by, vec!["dept".to_string()]);
    assert_eq!(lowered.query.limit, None);
    assert_eq!(lowered.query.offset, None);
    assert_eq!(lowered.query.order_by.len(), 1);
    let Command::Aggregate(plan) = &lowered.command else {
        panic!("the aggregate command");
    };
    assert_eq!(plan.group_fields, vec!["dept".to_string()]);
    assert_eq!(plan.columns.len(), 1);
    assert_eq!(plan.columns[0].name, "count");
    assert!(plan.having.is_some(), "the clause rides in the plan");
    assert_eq!(plan.limit, Some(2));
    assert_eq!(plan.offset, Some(1));
}

#[test]
fn the_plan_keeps_the_limit_in_the_query_without_the_clause() {
    let lowered = lower_one(
        "SELECT dept, COUNT(*) FROM users GROUP BY dept LIMIT 2",
        &HqlParams::new(),
    );
    // Without the clause the engine's own call applies the limit.
    assert_eq!(lowered.query.limit, Some(2));
    let Command::Aggregate(plan) = &lowered.command else {
        panic!("the aggregate command");
    };
    assert!(plan.having.is_none());
    assert_eq!(plan.limit, None);
}

// -------------------------------------------------------------- the refusals

#[test]
fn a_having_without_an_aggregate_is_refused() {
    let (db, dir) = fixture("noaggregate");
    // The clause filters the **groups** - a plain `SELECT` has none, so the
    // clause is refused, never ignored.
    assert_plan_error(
        &db,
        "SELECT name FROM users HAVING name = 'alice'",
        "a `HAVING` needs an aggregate",
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_having_without_a_group_by_is_refused() {
    let (db, dir) = fixture("nogroup");
    assert_plan_error(
        &db,
        "SELECT COUNT(*) FROM users HAVING count > 1",
        "a `HAVING` needs a `GROUP BY`",
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_having_with_a_cursor_is_refused() {
    let (db, dir) = fixture("cursor");
    assert_plan_error(
        &db,
        "SELECT dept, COUNT(*) FROM users GROUP BY dept HAVING count > 1 CURSOR AFTER('eng')",
        "a `HAVING` cannot carry a cursor",
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn an_element_shape_in_a_having_is_refused() {
    let (db, dir) = fixture("element");
    assert_plan_error(
        &db,
        "SELECT dept, COUNT(*) FROM users GROUP BY dept HAVING tags ANY (x = 1)",
        "a `HAVING` cannot carry an element shape",
    );
    assert_plan_error(
        &db,
        "SELECT dept, COUNT(*) FROM users GROUP BY dept HAVING tags ALL OF ('a')",
        "a `HAVING` cannot carry an element shape",
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_having_over_an_unknown_column_is_refused() {
    let (db, dir) = fixture("unknowncolumn");
    assert_plan_error(
        &db,
        "SELECT dept, COUNT(*) FROM users GROUP BY dept HAVING nosuch > 1",
        "the `HAVING` names `nosuch`",
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn an_unbound_parameter_in_a_having_is_refused() {
    let (db, dir) = fixture("unbound");
    assert_plan_error(
        &db,
        "SELECT dept, COUNT(*) FROM users GROUP BY dept HAVING count > $min",
        "parameter `$min` was not bound",
    );
    std::fs::remove_dir_all(&dir).ok();
}

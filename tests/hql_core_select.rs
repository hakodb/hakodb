//! #625: the HQL core `SELECT` answers the **same rows** as the equivalent
//! Rust API call, lowers to the **expected `Query`**, and refuses every
//! shape the engine cannot answer - loudly, with a position.
//!
//! The discipline is the study's §18: a differential test per statement
//! shape, a plan-parity test per lowering, and a rejection test per refusal.

use std::sync::Arc;

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::hql::{lower, parse, HqlError, HqlParams, HqlRow, Lowered};
use hakodb::query::filter::{Filter, FilterGroup, FilterLogic, Operator};
use hakodb::query::query::{ElemMatch, Query};

fn temp_dir(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "hako-hql-{tag}-{}",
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

fn user(
    name: &str,
    age: i64,
    city: &str,
    tags: &[&str],
    scores: &[i64],
    items: &[(&str, i64)],
    zip: Option<&str>,
) -> HakoDoc {
    let mut doc = HakoDoc::default();
    doc.insert("name", Value::String(name.into()));
    doc.insert("age", Value::Int(age));
    doc.insert("city", Value::String(city.into()));
    doc.insert(
        "tags",
        Value::Array(tags.iter().map(|t| Value::String((*t).into())).collect()),
    );
    doc.insert(
        "scores",
        Value::Array(scores.iter().map(|s| Value::Int(*s)).collect()),
    );
    doc.insert(
        "items",
        Value::Array(
            items
                .iter()
                .map(|(sku, qty)| {
                    map(vec![
                        ("sku", Value::String((*sku).into())),
                        ("qty", Value::Int(*qty)),
                    ])
                })
                .collect(),
        ),
    );
    let mut profile = vec![("city", Value::String(city.into()))];
    if let Some(zip) = zip {
        profile.push(("zip", Value::String(zip.into())));
    }
    doc.insert("profile", map(profile));
    doc
}

/// The fixture: four users, one of them without a profile.
fn fixture(tag: &str) -> (Hako, std::path::PathBuf) {
    let dir = temp_dir(tag);
    let db = open(&dir);
    db.put_owned(
        "users",
        "u1",
        user(
            "alice",
            30,
            "paris",
            &["red", "blue"],
            &[1, 5, 9],
            &[("a", 2), ("b", 5)],
            Some("75001"),
        ),
    )
    .expect("put");
    db.put_owned(
        "users",
        "u2",
        user(
            "bob",
            25,
            "rome",
            &["blue", "green"],
            &[2, 4],
            &[("a", 1)],
            None,
        ),
    )
    .expect("put");
    db.put_owned(
        "users",
        "u3",
        user(
            "carol",
            35,
            "oslo",
            &["green"],
            &[7],
            &[("c", 9)],
            Some("0150"),
        ),
    )
    .expect("put");
    let mut dave = HakoDoc::default();
    dave.insert("name", Value::String("dave".into()));
    dave.insert("age", Value::Int(25));
    db.put_owned("users", "u4", dave).expect("put");
    // A derived collection name - the storage model's own name.
    db.put_owned(
        "u1/orders",
        "o1",
        user("order-1", 1, "paris", &[], &[], &[], None),
    )
    .expect("put");
    (db, dir)
}

/// The lowered statement of a one-statement script.
fn lower_one(script: &str, params: &HqlParams) -> Lowered {
    let statements = parse(script).expect("parse");
    assert_eq!(statements.len(), 1, "the script must hold one statement");
    lower(&statements[0], params).expect("lower")
}

/// The plan of two lowerings must be the same.
fn assert_same_plan(actual: &Query, expected: &Query) {
    assert_eq!(actual.collection, expected.collection, "the collection");
    assert_eq!(actual.filters, expected.filters, "the filters");
    assert_eq!(actual.or_groups, expected.or_groups, "the OR groups");
    assert_eq!(actual.not_groups, expected.not_groups, "the negated groups");
    assert_eq!(actual.elem_match, expected.elem_match, "the elemMatch clauses");
    assert_eq!(actual.projection, expected.projection, "the projection");
    assert_eq!(actual.limit, expected.limit, "the limit");
    assert_eq!(actual.offset, expected.offset, "the offset");
    assert_eq!(actual.start_at, expected.start_at, "the start_at bound");
    assert_eq!(actual.start_after, expected.start_after, "the start_after bound");
    assert_eq!(actual.end_at, expected.end_at, "the end_at bound");
    assert_eq!(actual.end_before, expected.end_before, "the end_before bound");
    let actual_order: Vec<(&str, bool)> = actual
        .order_by
        .iter()
        .map(|o| (o.field.as_str(), o.ascending))
        .collect();
    let expected_order: Vec<(&str, bool)> = expected
        .order_by
        .iter()
        .map(|o| (o.field.as_str(), o.ascending))
        .collect();
    assert_eq!(actual_order, expected_order, "the ORDER BY");
}

/// The HQL rows and the engine's rows must be the same rows.
///
/// The **values** are compared by name: the engine's projected row carries
/// the fields in the document's order, while the HQL row carries them in the
/// `SELECT`'s order (the study §10).
fn assert_same_rows(hql: &[HqlRow], rust: &[(String, Vec<(String, Value)>)]) {
    assert_eq!(hql.len(), rust.len(), "the row count");
    for (row, (id, fields)) in hql.iter().zip(rust) {
        assert_eq!(row.id, *id, "the row id");
        let mut expected = fields.clone();
        expected.sort_by(|a, b| a.0.cmp(&b.0));
        let mut actual = row.fields.clone();
        actual.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(actual, expected, "the row fields");
    }
}

/// Two HQL row sets must be the same rows.
fn assert_same_hql_rows(left: &[HqlRow], right: &[HqlRow]) {
    assert_eq!(left.len(), right.len(), "the row count");
    for (one, other) in left.iter().zip(right) {
        assert_eq!(one.id, other.id, "the row id");
        assert_eq!(one.fields, other.fields, "the row fields");
    }
}

/// The whole-document rows of the engine, in the HQL row shape.
fn doc_rows(rows: Vec<(String, HakoDoc)>) -> Vec<(String, Vec<(String, Value)>)> {
    rows.into_iter()
        .map(|(id, doc)| {
            (
                id,
                doc.fields
                    .iter()
                    .map(|(name, value)| (name.to_string(), value.clone()))
                    .collect(),
            )
        })
        .collect()
}

fn filter(field: &str, op: Operator, value: Value) -> Filter {
    Filter {
        field: field.to_string(),
        op,
        value,
    }
}

// ---------------------------------------------------------------- the reads

#[test]
fn the_whole_document_read_matches_the_rust_query() {
    let (db, dir) = fixture("all");
    let hql = db.hql("SELECT * FROM users", &HqlParams::new()).expect("hql");
    let rust = doc_rows(db.query(Query::new("users")).expect("query"));
    assert_eq!(hql.len(), 4);
    assert_same_rows(&hql, &rust);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_projection_pushes_the_fields_down() {
    let (db, dir) = fixture("pushdown");
    let script = "SELECT name, age FROM users WHERE age >= 25";
    let hql = db.hql(script, &HqlParams::new()).expect("hql");
    let mut expected = Query::new("users").where_filter("age", Operator::Gte, Value::Int(25));
    expected.projection = vec!["name".to_string(), "age".to_string()];
    assert_same_plan(&lower_one(script, &HqlParams::new()).query, &expected);
    let fields = vec!["name".to_string(), "age".to_string()];
    let rust = db.query_projected(expected, &fields).expect("query");
    assert_same_rows(&hql, &rust);
    // The HQL row carries the columns in the SELECT's order (the study §10).
    assert_eq!(hql[0].fields[0].0, "name");
    assert_eq!(hql[0].fields[1].0, "age");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_alias_renames_the_column_and_the_path_names_its_last_segment() {
    let (db, dir) = fixture("alias");
    let hql = db
        .hql(
            "SELECT name AS who, profile.city FROM users WHERE name = 'alice'",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(hql.len(), 1);
    assert_eq!(hql[0].id, "u1");
    assert_eq!(hql[0].fields[0].0, "who");
    assert_eq!(hql[0].fields[0].1, Value::String("alice".into()));
    assert_eq!(hql[0].fields[1].0, "city");
    assert_eq!(hql[0].fields[1].1, Value::String("paris".into()));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_absent_field_is_absent_from_the_row() {
    let (db, dir) = fixture("absent");
    let hql = db
        .hql(
            "SELECT name, profile.city FROM users WHERE name = 'dave'",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(hql.len(), 1);
    assert_eq!(hql[0].fields, vec![("name".to_string(), Value::String("dave".into()))]);
    std::fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------- the filters

#[test]
fn the_conjunction_answers_the_same_rows() {
    let (db, dir) = fixture("and");
    let script = "SELECT * FROM users WHERE age >= 25 AND city = 'paris'";
    let hql = db.hql(script, &HqlParams::new()).expect("hql");
    let expected = Query::new("users")
        .where_filter("age", Operator::Gte, Value::Int(25))
        .where_filter("city", Operator::Eq, Value::String("paris".into()));
    assert_same_plan(&lower_one(script, &HqlParams::new()).query, &expected);
    let rust = doc_rows(db.query(expected).expect("query"));
    assert_same_rows(&hql, &rust);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_disjunction_answers_the_same_rows() {
    let (db, dir) = fixture("or");
    let script = "SELECT * FROM users WHERE age = 25 OR age = 35";
    let hql = db.hql(script, &HqlParams::new()).expect("hql");
    // The study's shape: ONE OR group holding the members.
    let mut expected = Query::new("users");
    expected.or_groups.push(vec![
        filter("age", Operator::Eq, Value::Int(25)),
        filter("age", Operator::Eq, Value::Int(35)),
    ]);
    assert_same_plan(&lower_one(script, &HqlParams::new()).query, &expected);
    let rust = doc_rows(db.query(expected).expect("query"));
    assert_same_rows(&hql, &rust);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_negated_group_answers_the_same_rows() {
    let (db, dir) = fixture("not");
    let script = "SELECT * FROM users WHERE NOT age = 25";
    let hql = db.hql(script, &HqlParams::new()).expect("hql");
    let expected = Query::new("users").where_not(vec![filter(
        "age",
        Operator::Eq,
        Value::Int(25),
    )]);
    assert_same_plan(&lower_one(script, &HqlParams::new()).query, &expected);
    let rust = doc_rows(db.query(expected).expect("query"));
    assert_same_rows(&hql, &rust);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_negated_disjunction_answers_the_same_rows() {
    let (db, dir) = fixture("not-or");
    let script = "SELECT * FROM users WHERE NOT (age = 25 OR age = 35)";
    let hql = db.hql(script, &HqlParams::new()).expect("hql");
    let expected = Query::new("users").where_not_any(vec![
        filter("age", Operator::Eq, Value::Int(25)),
        filter("age", Operator::Eq, Value::Int(35)),
    ]);
    assert_same_plan(&lower_one(script, &HqlParams::new()).query, &expected);
    let rust = doc_rows(db.query(expected).expect("query"));
    assert_same_rows(&hql, &rust);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_in_and_between_answer_the_same_rows() {
    let (db, dir) = fixture("in-between");
    let script = "SELECT * FROM users WHERE age IN (25, 35) AND age BETWEEN 30 AND 40";
    let hql = db.hql(script, &HqlParams::new()).expect("hql");
    let expected = Query::new("users")
        .where_filter(
            "age",
            Operator::In,
            Value::Array(vec![Value::Int(25), Value::Int(35)]),
        )
        .where_between("age", Value::Int(30), Value::Int(40));
    assert_same_plan(&lower_one(script, &HqlParams::new()).query, &expected);
    let rust = doc_rows(db.query(expected).expect("query"));
    assert_same_rows(&hql, &rust);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_not_in_answers_the_same_rows() {
    let (db, dir) = fixture("not-in");
    let script = "SELECT * FROM users WHERE age NOT IN (25, 35)";
    let hql = db.hql(script, &HqlParams::new()).expect("hql");
    let expected = Query::new("users").where_filter(
        "age",
        Operator::NotIn,
        Value::Array(vec![Value::Int(25), Value::Int(35)]),
    );
    assert_same_plan(&lower_one(script, &HqlParams::new()).query, &expected);
    let rust = doc_rows(db.query(expected).expect("query"));
    assert_same_rows(&hql, &rust);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_like_and_the_string_operators_answer_the_same_rows() {
    let (db, dir) = fixture("strings");
    let script =
        "SELECT * FROM users WHERE city LIKE 'p%' AND name STARTS WITH 'a' AND name ENDS WITH 'e' AND city CONTAINS 'ari'";
    let hql = db.hql(script, &HqlParams::new()).expect("hql");
    let expected = Query::new("users")
        .where_filter("city", Operator::Like, Value::String("p%".into()))
        .where_filter("name", Operator::StartsWith, Value::String("a".into()))
        .where_filter("name", Operator::EndsWith, Value::String("e".into()))
        .where_filter("city", Operator::Contains, Value::String("ari".into()));
    assert_same_plan(&lower_one(script, &HqlParams::new()).query, &expected);
    let rust = doc_rows(db.query(expected).expect("query"));
    assert_same_rows(&hql, &rust);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_presence_operators_answer_the_same_rows() {
    let (db, dir) = fixture("presence");
    let script = "SELECT * FROM users WHERE profile.zip EXISTS AND tags IS NOT NULL";
    let hql = db.hql(script, &HqlParams::new()).expect("hql");
    let expected = Query::new("users")
        .where_filter("profile.zip", Operator::Exists, Value::Null)
        .where_filter("tags", Operator::IsNotNull, Value::Null);
    assert_same_plan(&lower_one(script, &HqlParams::new()).query, &expected);
    let rust = doc_rows(db.query(expected).expect("query"));
    assert_same_rows(&hql, &rust);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_elem_match_answers_the_same_rows() {
    let (db, dir) = fixture("elem-match");
    let script = "SELECT * FROM users WHERE items ANY (sku = 'a', qty > 1)";
    let hql = db.hql(script, &HqlParams::new()).expect("hql");
    let expected = Query::new("users").elem_match(
        "items",
        vec![
            filter("sku", Operator::Eq, Value::String("a".into())),
            filter("qty", Operator::Gt, Value::Int(1)),
        ],
    );
    assert_same_plan(&lower_one(script, &HqlParams::new()).query, &expected);
    let rust = doc_rows(db.query(expected).expect("query"));
    assert_same_rows(&hql, &rust);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_array_predicates_answer_the_same_rows() {
    let (db, dir) = fixture("arrays");
    let script = "SELECT * FROM users WHERE tags ANY OF ('blue') AND scores ALL WHERE > 0";
    let hql = db.hql(script, &HqlParams::new()).expect("hql");
    let expected = Query::new("users")
        .where_filter(
            "tags",
            Operator::ArrayContainsAny,
            Value::Array(vec![Value::String("blue".into())]),
        )
        .where_array_all("scores", Operator::Gt, Value::Int(0));
    assert_same_plan(&lower_one(script, &HqlParams::new()).query, &expected);
    let rust = doc_rows(db.query(expected).expect("query"));
    assert_same_rows(&hql, &rust);
    std::fs::remove_dir_all(&dir).ok();
}

// ------------------------------------------------------------ the order, the page

#[test]
fn the_order_the_limit_and_the_offset_answer_the_same_rows() {
    let (db, dir) = fixture("order");
    let script = "SELECT * FROM users ORDER BY age DESC, name ASC LIMIT 2 OFFSET 1";
    let hql = db.hql(script, &HqlParams::new()).expect("hql");
    let expected = Query::new("users")
        .order_by("age", false)
        .order_by("name", true)
        .limit(2)
        .offset(1);
    assert_same_plan(&lower_one(script, &HqlParams::new()).query, &expected);
    let rust = doc_rows(db.query(expected).expect("query"));
    assert_same_rows(&hql, &rust);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_cursor_window_answers_the_same_rows() {
    let (db, dir) = fixture("cursor");
    let script = "SELECT * FROM users ORDER BY age CURSOR AT (25), BEFORE (35)";
    let hql = db.hql(script, &HqlParams::new()).expect("hql");
    let mut expected = Query::new("users").order_by("age", true);
    expected.start_at = Some(vec![Value::Int(25)]);
    expected.end_before = Some(vec![Value::Int(35)]);
    assert_same_plan(&lower_one(script, &HqlParams::new()).query, &expected);
    let rust = doc_rows(db.query(expected).expect("query"));
    assert_same_rows(&hql, &rust);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_exclusive_cursor_bounds_answer_the_same_rows() {
    let (db, dir) = fixture("cursor-exclusive");
    let script = "SELECT * FROM users ORDER BY age CURSOR AFTER (25), TO (35)";
    let hql = db.hql(script, &HqlParams::new()).expect("hql");
    let mut expected = Query::new("users").order_by("age", true);
    expected.start_after = Some(vec![Value::Int(25)]);
    expected.end_at = Some(vec![Value::Int(35)]);
    assert_same_plan(&lower_one(script, &HqlParams::new()).query, &expected);
    let rust = doc_rows(db.query(expected).expect("query"));
    assert_same_rows(&hql, &rust);
    std::fs::remove_dir_all(&dir).ok();
}

// ------------------------------------------------------------ the parameters

#[test]
fn the_named_and_the_positional_parameters_bind_the_values() {
    let (db, dir) = fixture("params");
    let named = db
        .hql(
            "SELECT * FROM users WHERE age >= $min",
            &HqlParams::new().with("min", Value::Int(25)),
        )
        .expect("hql");
    let positional = db
        .hql(
            "SELECT * FROM users WHERE age >= $1",
            &HqlParams::positional(vec![Value::Int(25)]),
        )
        .expect("hql");
    assert_eq!(named.len(), 4);
    assert_same_hql_rows(&named, &positional);
    std::fs::remove_dir_all(&dir).ok();
}

// ------------------------------------------------------------ the lexical layer

#[test]
fn the_keywords_are_case_insensitive_and_the_identifiers_are_not() {
    let (db, dir) = fixture("case");
    let lower = db.hql("select * from users", &HqlParams::new()).expect("hql");
    let upper = db.hql("SELECT * FROM users", &HqlParams::new()).expect("hql");
    assert_same_hql_rows(&lower, &upper);
    // The identifiers are the engine's data - `Users` is another collection.
    let other = db.hql("SELECT * FROM Users", &HqlParams::new()).expect("hql");
    assert!(other.is_empty(), "the collection name is case-sensitive");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_comments_are_ignored() {
    let (db, dir) = fixture("comments");
    let hql = db
        .hql(
            "SELECT name -- the name of the user\nFROM users /* the collection */",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(hql.len(), 4);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_quoted_identifier_names_the_derived_collection() {
    let (db, dir) = fixture("quoted");
    let hql = db
        .hql("SELECT name FROM \"u1/orders\"", &HqlParams::new())
        .expect("hql");
    assert_eq!(hql.len(), 1);
    assert_eq!(hql[0].id, "o1");
    assert_eq!(hql[0].fields[0].1, Value::String("order-1".into()));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_script_may_hold_several_statements() {
    let (db, dir) = fixture("script");
    let hql = db
        .hql(
            "SELECT name FROM users WHERE name = 'alice'; SELECT age FROM users WHERE name = 'bob'",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(hql.len(), 2);
    assert_eq!(hql[0].id, "u1");
    assert_eq!(hql[1].id, "u2");
    std::fs::remove_dir_all(&dir).ok();
}

// ------------------------------------------------------------ the refusals

fn expect_plan_error(db: &Hako, script: &str, needle: &str) {
    let error = db
        .hql(script, &HqlParams::new())
        .expect_err("the statement must be refused");
    match error {
        HqlError::Plan { message } => assert!(
            message.contains(needle),
            "the message must name the refusal: {message}"
        ),
        other => panic!("expected a plan error, got {other:?}"),
    }
}

#[test]
fn the_two_disjunction_form_is_refused() {
    let (db, dir) = fixture("two-disjunctions");
    expect_plan_error(
        &db,
        "SELECT * FROM users WHERE (age = 25 OR city = 'rome') AND (name = 'alice' OR city = 'oslo')",
        "two disjunctions",
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_or_group_with_a_conjunction_is_refused() {
    let (db, dir) = fixture("or-conjunction");
    expect_plan_error(
        &db,
        "SELECT * FROM users WHERE age = 25 OR (city = 'rome' AND name = 'bob')",
        "an OR group cannot contain a conjunction",
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_or_group_with_a_negation_is_refused() {
    let (db, dir) = fixture("or-negation");
    expect_plan_error(
        &db,
        "SELECT * FROM users WHERE age = 25 OR NOT city = 'rome'",
        "an OR group cannot contain a negation",
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_elem_match_in_an_or_group_is_refused() {
    let (db, dir) = fixture("elem-or");
    expect_plan_error(
        &db,
        "SELECT * FROM users WHERE age = 25 OR items ANY (sku = 'a')",
        "an elemMatch clause cannot sit in an OR group",
    );
    std::fs::remove_dir_all(&dir).ok();
}

// The point read landed with the point-read phase (#630) - its tests are in
// `hql_point_read.rs`.

#[test]
fn the_three_segment_path_is_the_nested_collection_path() {
    // The 3+-segment spelling is the **nested collection path** (#638) -
    // it is not a parse error any more. The full behavior is in
    // `hql_nested_path.rs`; here the spelling is accepted and addresses
    // the collection of that name (which this fixture does not hold).
    let (db, dir) = fixture("three-segments");
    let rows = db
        .hql("SELECT * FROM users/u1/orders", &HqlParams::new())
        .expect("the statement must be accepted");
    assert!(rows.is_empty(), "the rows: {rows:?}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn an_unbound_parameter_is_refused() {
    let (db, dir) = fixture("unbound");
    expect_plan_error(
        &db,
        "SELECT * FROM users WHERE age >= $min",
        "parameter `$min` was not bound",
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_parse_error_carries_the_position() {
    let (db, dir) = fixture("parse-error");
    let error = db
        .hql("SELECT * FROM", &HqlParams::new())
        .expect_err("the script must not parse");
    match error {
        HqlError::Parse { message, position } => {
            assert!(position > 0, "the position must point at the token");
            assert!(
                message.contains("expected an identifier"),
                "the message: {message}"
            );
        }
        other => panic!("expected a parse error, got {other:?}"),
    }
    std::fs::remove_dir_all(&dir).ok();
}

// The projection's expressions landed with the expression layer (#628) - the
// tests are in `hql_expressions.rs`.

#[test]
fn the_empty_elem_match_clause_is_refused() {
    let (db, dir) = fixture("empty-elem-match");
    let error = db
        .hql("SELECT * FROM users WHERE items ANY ()", &HqlParams::new())
        .expect_err("the clause must be refused");
    match error {
        HqlError::Parse { message, .. } => assert!(
            message.contains("an elemMatch clause needs at least one predicate"),
            "the message: {message}"
        ),
        other => panic!("expected a parse error, got {other:?}"),
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_two_statements_need_a_semicolon() {
    let (db, dir) = fixture("semicolon");
    let error = db
        .hql("SELECT * FROM users SELECT * FROM users", &HqlParams::new())
        .expect_err("the script must not parse");
    match error {
        HqlError::Parse { message, .. } => assert!(
            message.contains("two statements need a `;`"),
            "the message: {message}"
        ),
        other => panic!("expected a parse error, got {other:?}"),
    }
    std::fs::remove_dir_all(&dir).ok();
}

// ------------------------------------------------------- the plan's own shape

#[test]
fn the_negated_group_of_the_plan_is_an_and_group() {
    // The negated group is the engine's: the group is evaluated, then
    // negated - so `NOT (a AND b)` is one AND group, negated.
    let script = "SELECT * FROM users WHERE NOT (age = 25 AND city = 'rome')";
    let lowered = lower_one(script, &HqlParams::new());
    assert_eq!(
        lowered.query.not_groups,
        vec![FilterGroup {
            logic: FilterLogic::And,
            filters: vec![
                filter("age", Operator::Eq, Value::Int(25)),
                filter("city", Operator::Eq, Value::String("rome".into())),
            ],
        }]
    );
    assert!(lowered.query.filters.is_empty());
    assert!(lowered.query.or_groups.is_empty());
}

#[test]
fn the_elem_match_clause_is_the_engine_s_own() {
    let script = "SELECT * FROM users WHERE items ANY (sku = 'a')";
    let lowered = lower_one(script, &HqlParams::new());
    assert_eq!(
        lowered.query.elem_match,
        vec![ElemMatch {
            field: "items".to_string(),
            filters: vec![filter("sku", Operator::Eq, Value::String("a".into()))],
        }]
    );
    assert!(lowered.query.filters.is_empty());
}

// ----------------------------------------------------------- #753 index hints

#[test]
fn the_index_hint_lowers_onto_the_query() {
    let use_hint = lower_one(
        "SELECT name FROM users WHERE age >= 20 USE INDEX age ORDER BY age LIMIT 5",
        &HqlParams::new(),
    );
    assert_eq!(
        use_hint.query.index_hint,
        Some(hakodb::query::query::IndexHint {
            index: "age".to_string(),
            mode: hakodb::query::query::HintMode::Prefer,
        })
    );
    let require_hint = lower_one(
        "SELECT name FROM users WHERE age >= 20 REQUIRE INDEX tenant,age",
        &HqlParams::new(),
    );
    assert_eq!(
        require_hint.query.index_hint,
        Some(hakodb::query::query::IndexHint {
            index: "tenant,age".to_string(),
            mode: hakodb::query::query::HintMode::Require,
        })
    );
    // The same spellings as the builder: the lowered query equals it.
    let expected = Query::new("users")
        .where_filter("age", Operator::Gte, Value::Int(20))
        .use_index("age");
    let actual = lower_one(
        "SELECT * FROM users WHERE age >= 20 USE INDEX age",
        &HqlParams::new(),
    )
    .query;
    assert_eq!(actual.index_hint, expected.index_hint);
    assert_eq!(actual.filters, expected.filters);
}

#[test]
fn the_index_hint_composes_with_group_by_and_aggregates() {
    let lowered = lower_one(
        "SELECT dept, COUNT(*) FROM users WHERE age >= 20 GROUP BY dept USE INDEX age",
        &HqlParams::new(),
    );
    assert_eq!(
        lowered.query.index_hint.as_ref().map(|h| h.index.as_str()),
        Some("age")
    );
}

#[test]
fn the_index_hint_is_refused_on_a_point_read_and_when_malformed() {
    let (db, dir) = fixture("hint-refuse");
    assert_plan_error(&db, "SELECT * FROM users/u1 USE INDEX age", "point read");
    assert_parse_error(&db, "SELECT * FROM users USE age", "expected `INDEX`");
    assert_parse_error(&db, "SELECT * FROM users USE INDEX", "expected an identifier");
    std::fs::remove_dir_all(&dir).ok();
}

/// The differential with the builder: `REQUIRE INDEX` pins the named index
/// and fails closed when it cannot serve; `USE INDEX` falls back.
#[test]
fn the_index_hint_matches_the_builder_and_require_fails_closed() {
    let (db, dir) = fixture("hint-run");
    db.create_index("users", "city").expect("index");
    use std::time::Duration;
    assert!(db.await_quiescent(Duration::from_secs(30)));
    // The same rows as the hint-free command.
    let plain = db.hql("SELECT name FROM users WHERE city = 'paris'", &HqlParams::new()).expect("plain");
    let hinted = db
        .hql(
            "SELECT name FROM users WHERE city = 'paris' REQUIRE INDEX city",
            &HqlParams::new(),
        )
        .expect("require city");
    let plain_ids: Vec<_> = plain.iter().map(|r| r.id.clone()).collect();
    let hinted_ids: Vec<_> = hinted.iter().map(|r| r.id.clone()).collect();
    assert_eq!(hinted_ids, plain_ids);
    // The plan the HQL lowers to equals the builder's require_index plan.
    let lowered = lower_one(
        "SELECT * FROM users WHERE city = 'paris' REQUIRE INDEX city",
        &HqlParams::new(),
    );
    let builder = db
        .explain(Query::new("users").where_filter("city", Operator::Eq, Value::String("paris".into())).require_index("city"))
        .expect("builder plan");
    let hql_plan = db.explain(lowered.query).expect("hql plan");
    assert_eq!(hql_plan.scan, builder.scan);
    assert!(hql_plan.index_hint_honored);
    // REQUIRE on an absent index is a runtime error (the engine's QueryError).
    match db.hql("SELECT name FROM users REQUIRE INDEX nope", &HqlParams::new()) {
        Err(HqlError::Runtime { message, .. }) => assert!(message.contains("nope"), "{message}"),
        other => panic!("expected a runtime error, got {other:?}"),
    }
    // USE on an absent index falls back silently.
    let fallback = db
        .hql("SELECT name FROM users USE INDEX nope", &HqlParams::new())
        .expect("use fallback");
    assert_eq!(fallback.len(), 4);
    std::fs::remove_dir_all(&dir).ok();
}

fn assert_plan_error(db: &Hako, script: &str, needle: &str) {
    match db.hql(script, &HqlParams::new()) {
        Err(HqlError::Plan { message }) => assert!(message.contains(needle), "the message: {message}"),
        other => panic!("expected a plan error, got {other:?}"),
    }
}

fn assert_parse_error(db: &Hako, script: &str, needle: &str) {
    match db.hql(script, &HqlParams::new()) {
        Err(HqlError::Parse { message, .. }) => assert!(message.contains(needle), "the message: {message}"),
        other => panic!("expected a parse error, got {other:?}"),
    }
}

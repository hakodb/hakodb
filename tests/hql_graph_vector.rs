//! #633: the HQL graph and vector commands (`TRAVERSE`, `MATCH`, `NEAR`,
//! `HYBRID`) answer the same rows as the engine's own calls, lower to the
//! engine's own plans, and refuse - loudly - the shapes they cannot answer.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::hql::{lower, parse, Command, HqlError, HqlParams, HqlRow};
use hakodb::index::traverse::{TraverseDir, TraverseSpec};
use hakodb::query::filter::{Filter, Operator};
use hakodb::index::vector::{encode_f32s, Metric};

fn temp_dir(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "hako-hql-graph-{tag}-{}",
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

/// A user with a `follows` reference.
fn user(follows: Option<&str>, active: bool, age: i64) -> HakoDoc {
    let mut doc = HakoDoc::default();
    if let Some(target) = follows {
        doc.insert(
            "follows",
            Value::Reference {
                collection: "users".into(),
                doc_id: target.into(),
            },
        );
    }
    doc.insert("active", Value::Bool(active));
    doc.insert("age", Value::Int(age));
    doc
}

/// An item with a text field and an embedding.
fn item(name: &str, emb: [f32; 2]) -> HakoDoc {
    let mut doc = HakoDoc::default();
    doc.insert("name", Value::String(name.into()));
    doc.insert("emb", Value::Binary(encode_f32s(&emb)));
    doc
}

/// The fixture: a three-user chain and a three-item vector corpus.
fn fixture(tag: &str) -> (Hako, std::path::PathBuf) {
    let dir = temp_dir(tag);
    let db = open(&dir);
    // The graph: u1 -> u2 -> u3.
    db.put("users", "u1", &user(Some("u2"), true, 30)).expect("put");
    db.put("users", "u2", &user(Some("u3"), false, 40)).expect("put");
    db.put("users", "u3", &user(None, true, 50)).expect("put");
    // The incoming direction needs the tracked target state.
    db.create_traverse_index("users").expect("traverse index");
    // The vector corpus.
    db.create_fts_index("items", "name").expect("fts");
    db.create_vector_index("items", "emb", 2, Metric::Cosine)
        .expect("vector");
    db.put("items", "d1", &item("alpha beta gamma", [1.0, 0.0]))
        .expect("put");
    db.put("items", "d2", &item("alpha beta delta", [0.9, 0.1]))
        .expect("put");
    db.put("items", "d3", &item("alpha epsilon", [0.0, 1.0]))
        .expect("put");
    assert!(db.await_quiescent(std::time::Duration::from_secs(60)));
    (db, dir)
}

/// The lowered statement of a one-statement script.
fn lower_one(script: &str, params: &HqlParams) -> hakodb::hql::Lowered {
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

/// The ids of the rows.
fn ids(rows: &[HqlRow]) -> Vec<&str> {
    rows.iter().map(|row| row.id.as_str()).collect()
}

/// The error of a script - the parse, the plan or the runtime one.
fn error_of(db: &Hako, script: &str, params: &HqlParams) -> HqlError {
    db.hql(script, params).expect_err("the script must fail")
}

// ---------------------------------------------------------------- the traverse

#[test]
fn the_traverse_answers_the_engine_s_reachable_set() {
    let (db, dir) = fixture("traverse");
    let hql = db
        .hql("TRAVERSE FROM users/u1 EDGE follows DEPTH 3", &HqlParams::new())
        .expect("hql");
    // The engine's own traverse scan.
    let engine = db
        .collection("users")
        .all()
        .where_traverse("users", "u1", TraverseDir::Outgoing, Some("follows"), 3)
        .get()
        .expect("query");
    let engine_ids: Vec<&str> = engine.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(ids(&hql), engine_ids);
    assert_eq!(ids(&hql), vec!["u2", "u3"]);
    // The rows carry the documents, not the walk's metadata.
    assert_eq!(column(&hql[0], "age"), Some(Value::Int(40)));
    assert!(column(&hql[0], "_depth").is_none());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_traverse_lowers_to_the_engine_s_traverse_filter() {
    let (_db, dir) = fixture("traverse-plan");
    let lowered = lower_one(
        "TRAVERSE FROM users/u1 EDGE follows DEPTH 3",
        &HqlParams::new(),
    );
    assert!(matches!(lowered.command, Command::Query));
    assert_eq!(lowered.query.filters.len(), 1);
    let filter = &lowered.query.filters[0];
    assert_eq!(filter.field, "users");
    assert!(matches!(filter.op, hakodb::query::filter::Operator::Traverse));
    // The marker IS the engine's own traverse filter.
    let expected = hakodb::query::builder::traverse_filter(
        "users",
        "u1",
        TraverseDir::Outgoing,
        Some("follows"),
        3,
    );
    assert_eq!(filter.value, expected.value);
    // The direction and the edge collection ride the marker.
    let lowered = lower_one(
        "TRAVERSE FROM users/u1 DIR INCOMING VIA follows",
        &HqlParams::new(),
    );
    let expected = hakodb::query::builder::traverse_filter_weighted(
        "users",
        "u1",
        TraverseDir::Incoming,
        None,
        32,
        "follows",
        None,
    );
    assert_eq!(lowered.query.filters[0].value, expected.value);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_traverse_carries_the_where_the_order_and_the_limit() {
    let (db, dir) = fixture("traverse-where");
    let hql = db
        .hql(
            "TRAVERSE FROM users/u1 EDGE follows DEPTH 3 WHERE active = TRUE",
            &HqlParams::new(),
        )
        .expect("hql");
    // The residual filter rides the query path.
    assert_eq!(ids(&hql), vec!["u3"]);
    let hql = db
        .hql(
            "TRAVERSE FROM users/u1 EDGE follows DEPTH 3 ORDER BY age DESC LIMIT 1",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(ids(&hql), vec!["u3"]);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_traverse_refuses_the_shapes_the_scan_cannot_answer() {
    let (db, dir) = fixture("traverse-refuse");
    // The OR group: the planner refuses the traverse plan for it. The
    // negated group and the elemMatch are applied by the scan (#641).
    let error = error_of(
        &db,
        "TRAVERSE FROM users/u1 EDGE follows WHERE active = TRUE OR age = 50",
        &HqlParams::new(),
    );
    assert!(matches!(error, HqlError::Plan { .. }), "{error:?}");
    std::fs::remove_dir_all(&dir).ok();
}

/// The traverse scan applies the negated groups (#641): the walk answers
/// the rows the negation keeps.
#[test]
fn the_traverse_applies_the_negated_group() {
    let (db, dir) = fixture("traverse-not");
    // The chain is u1 -> u2 -> u3; u2 is the only inactive user.
    let hql = db
        .hql(
            "TRAVERSE FROM users/u1 EDGE follows DEPTH 3 WHERE NOT active = TRUE",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(ids(&hql), vec!["u2"]);

    // The same answer as the engine's own traverse query with the same
    // negated group.
    let engine = db
        .collection("users")
        .all()
        .where_traverse("users", "u1", TraverseDir::Outgoing, Some("follows"), 3)
        .where_not(vec![Filter {
            field: "active".into(),
            op: Operator::Eq,
            value: Value::Bool(true),
        }])
        .get()
        .expect("query");
    let mut engine_ids: Vec<String> = engine.iter().map(|(id, _)| id.clone()).collect();
    engine_ids.sort();
    assert_eq!(engine_ids, vec!["u2".to_string()]);
    std::fs::remove_dir_all(&dir).ok();
}

/// The traverse scan applies the elemMatch clauses (#641): the walk
/// answers the rows whose array holds the element.
#[test]
fn the_traverse_applies_the_elem_match() {
    let (db, dir) = fixture("traverse-elem");
    // u3 carries the tag; u2 does not.
    let mut tagged = user(None, true, 50);
    tagged.insert(
        "tags",
        Value::Array(vec![Value::Map(vec![(
            "tag".into(),
            Value::String("x".into()),
        )])]),
    );
    db.put("users", "u3", &tagged).expect("put");
    assert!(db.await_quiescent(std::time::Duration::from_secs(60)));

    let hql = db
        .hql(
            "TRAVERSE FROM users/u1 EDGE follows DEPTH 3 WHERE tags ANY (tag = 'x')",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(ids(&hql), vec!["u3"]);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_traverse_needs_an_anchor() {
    let (db, dir) = fixture("traverse-anchor");
    let error = error_of(
        &db,
        "TRAVERSE FROM users WHERE active = TRUE",
        &HqlParams::new(),
    );
    assert!(matches!(error, HqlError::Parse { .. }), "{error:?}");
    std::fs::remove_dir_all(&dir).ok();
}

// ------------------------------------------------------------------- the match

#[test]
fn the_match_answers_the_engine_s_walk() {
    let (db, dir) = fixture("match");
    let hql = db
        .hql("MATCH users/u1 DEPTH 3 LIMIT 10", &HqlParams::new())
        .expect("hql");
    // The engine's own walk.
    let spec = TraverseSpec {
        direction: TraverseDir::Outgoing,
        edge_field: None,
        max_depth: 3,
        limit: 10,
        via_edge: None,
        weight_field: None,
        node_match: None,
        edge_type: None,
        edge_match: None,
        include_path: true,
        include_via: false,
    };
    let hits = db.find_paths("users", "u1", &spec).expect("find_paths");
    let engine_ids: Vec<&str> = hits.iter().map(|hit| hit.id.as_str()).collect();
    assert_eq!(ids(&hql), engine_ids);
    assert_eq!(ids(&hql), vec!["u2", "u3"]);
    // The reserved columns: the depth and the path.
    assert_eq!(column(&hql[0], "_depth"), Some(Value::Int(1)));
    assert_eq!(column(&hql[1], "_depth"), Some(Value::Int(2)));
    assert_eq!(
        column(&hql[0], "_path"),
        Some(Value::Array(vec![
            Value::String("users/u1".into()),
            Value::String("users/u2".into()),
        ]))
    );
    assert_eq!(
        column(&hql[1], "_path"),
        Some(Value::Array(vec![
            Value::String("users/u1".into()),
            Value::String("users/u2".into()),
            Value::String("users/u3".into()),
        ]))
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_match_lowers_to_the_engine_s_spec() {
    let (_db, dir) = fixture("match-plan");
    let lowered = lower_one("MATCH users/u1 DEPTH 2 LIMIT 5", &HqlParams::new());
    let Command::Match(plan) = &lowered.command else {
        panic!("the statement must lower to a match: {:?}", lowered.command);
    };
    assert_eq!(plan.collection, "users");
    assert_eq!(plan.doc_id, "u1");
    assert_eq!(plan.spec.direction, TraverseDir::Outgoing);
    assert_eq!(plan.spec.max_depth, 2);
    assert_eq!(plan.spec.limit, 5);
    assert!(plan.spec.include_path, "the `_path` column needs the path");
    // The edge collection rides the spec.
    let lowered = lower_one("MATCH users/u1 VIA follows", &HqlParams::new());
    let Command::Match(plan) = &lowered.command else {
        panic!("the statement must lower to a match: {:?}", lowered.command);
    };
    assert_eq!(plan.spec.via_edge.as_deref(), Some("follows"));
    assert_eq!(plan.spec.max_depth, 32, "the engine's depth guidance");
    assert_eq!(plan.spec.limit, 100, "the engine's default cap");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_match_needs_an_anchor() {
    let (db, dir) = fixture("match-anchor");
    let error = error_of(&db, "MATCH users", &HqlParams::new());
    assert!(matches!(error, HqlError::Parse { .. }), "{error:?}");
    std::fs::remove_dir_all(&dir).ok();
}

// -------------------------------------------------------------------- the near

#[test]
fn the_near_answers_the_engine_s_knn() {
    let (db, dir) = fixture("near");
    let hql = db
        .hql(
            "NEAR items FIELD emb VECTOR [1.0, 0.0] LIMIT 2",
            &HqlParams::new(),
        )
        .expect("hql");
    let engine = db
        .find_near_scored("items", "emb", &[1.0, 0.0], 2, None)
        .expect("find_near_scored");
    let engine_ids: Vec<&str> = engine.iter().map(|(id, _, _)| id.as_str()).collect();
    assert_eq!(ids(&hql), engine_ids);
    assert_eq!(ids(&hql), vec!["d1", "d2"]);
    // The reserved column: the engine's score (a distance - lower is closer).
    for (row, (_, score, _)) in hql.iter().zip(engine.iter()) {
        assert_eq!(column(row, "_score"), Some(Value::Float(*score)));
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_near_takes_the_vector_from_a_parameter() {
    let (db, dir) = fixture("near-param");
    let params = HqlParams::new().with(
        "v",
        Value::Array(vec![Value::Float(1.0), Value::Float(0.0)]),
    );
    let hql = db
        .hql("NEAR items FIELD emb VECTOR $v LIMIT 1", &params)
        .expect("hql");
    assert_eq!(ids(&hql), vec!["d1"]);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_near_needs_a_limit() {
    let (db, dir) = fixture("near-limit");
    let error = error_of(
        &db,
        "NEAR items FIELD emb VECTOR [1.0, 0.0]",
        &HqlParams::new(),
    );
    assert!(matches!(error, HqlError::Parse { .. }), "{error:?}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_field_reference_in_the_vector_is_a_plan_error() {
    let (db, dir) = fixture("near-field");
    let error = error_of(
        &db,
        "NEAR items FIELD emb VECTOR [emb] LIMIT 1",
        &HqlParams::new(),
    );
    assert!(matches!(error, HqlError::Plan { .. }), "{error:?}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_non_numeric_vector_member_is_a_parse_error() {
    let (db, dir) = fixture("near-string");
    let error = error_of(
        &db,
        "NEAR items FIELD emb VECTOR [1.0, 'x'] LIMIT 1",
        &HqlParams::new(),
    );
    assert!(matches!(error, HqlError::Parse { .. }), "{error:?}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_dimension_mismatch_is_the_engine_s_error() {
    let (db, dir) = fixture("near-dim");
    let error = error_of(
        &db,
        "NEAR items FIELD emb VECTOR [1.0] LIMIT 1",
        &HqlParams::new(),
    );
    match error {
        HqlError::Runtime { engine, .. } => {
            assert!(engine.is_some(), "the engine's error must ride along");
        }
        other => panic!("the dimension mismatch must be a runtime error: {other:?}"),
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn an_unindexed_vector_field_answers_no_rows() {
    let (db, dir) = fixture("near-unindexed");
    let hql = db
        .hql(
            "NEAR users FIELD emb VECTOR [1.0, 0.0] LIMIT 5",
            &HqlParams::new(),
        )
        .expect("hql");
    assert!(hql.is_empty(), "the engine's fail-closed behaviour");
    std::fs::remove_dir_all(&dir).ok();
}

// ------------------------------------------------------------------ the hybrid

#[test]
fn the_hybrid_answers_the_engine_s_fusion() {
    let (db, dir) = fixture("hybrid");
    let hql = db
        .hql(
            "HYBRID items TEXT name 'alpha beta' VECTOR emb VECTOR [1.0, 0.0] LIMIT 3",
            &HqlParams::new(),
        )
        .expect("hql");
    let engine = db
        .hybrid_search_filtered(
            "items",
            "name",
            "alpha beta",
            "emb",
            &[1.0, 0.0],
            3,
            60,
            &[],
        )
        .expect("hybrid");
    let engine_ids: Vec<&str> = engine.iter().map(|(id, _, _)| id.as_str()).collect();
    assert_eq!(ids(&hql), engine_ids);
    assert_eq!(ids(&hql), vec!["d1", "d2", "d3"]);
    // The reserved column: the fused score (higher is better).
    for (row, (_, score, _)) in hql.iter().zip(engine.iter()) {
        assert_eq!(column(row, "_score"), Some(Value::Float(*score)));
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_hybrid_needs_a_limit() {
    let (db, dir) = fixture("hybrid-limit");
    let error = error_of(
        &db,
        "HYBRID items TEXT name 'alpha' VECTOR emb VECTOR [1.0, 0.0]",
        &HqlParams::new(),
    );
    assert!(matches!(error, HqlError::Parse { .. }), "{error:?}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_hybrid_text_query_is_a_string() {
    let (db, dir) = fixture("hybrid-text");
    let error = error_of(
        &db,
        "HYBRID items TEXT name 42 VECTOR emb VECTOR [1.0, 0.0] LIMIT 1",
        &HqlParams::new(),
    );
    assert!(matches!(error, HqlError::Plan { .. }), "{error:?}");
    std::fs::remove_dir_all(&dir).ok();
}

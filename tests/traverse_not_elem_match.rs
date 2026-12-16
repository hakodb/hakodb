//! The traverse scan must apply the query's negated groups and its
//! elemMatch clauses (#641).
//!
//! The traverse scan (the query path's graph walk) applied only the plain
//! residual filters, so a NOT group or an elemMatch never filtered the
//! walk's hits: the walk answered the rows the filters should have
//! removed. The other scans apply both (the executor's matcher), so the
//! traverse scan was the odd one out.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::index::traverse::TraverseDir;
use hakodb::query::builder::traverse_filter;
use hakodb::query::filter::{Filter, Operator};
use hakodb::query::query::Query;
use std::path::PathBuf;
use std::time::Duration;

fn open_db(name: &str) -> (PathBuf, Hako) {
    let dir = std::env::temp_dir().join(format!(
        "hakodb-traverse-not-{}-{}",
        name,
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");
    (dir, db)
}

/// `a` points at `b` (active) and at `c` (not active).
fn seed(db: &Hako) {
    db.create_traverse_index("users").expect("traverse index");
    let mut a = HakoDoc::default();
    a.insert(
        "link",
        Value::Reference {
            collection: "users".into(),
            doc_id: "b".into(),
        },
    );
    a.insert(
        "link2",
        Value::Reference {
            collection: "users".into(),
            doc_id: "c".into(),
        },
    );
    a.insert("active", Value::Bool(true));
    db.put_owned("users", "a", a).expect("put a");

    let mut b = HakoDoc::default();
    b.insert("active", Value::Bool(true));
    b.insert(
        "tags",
        Value::Array(vec![Value::Map(vec![(
            "k".to_string().into(),
            Value::String("x".into()),
        )])]),
    );
    db.put_owned("users", "b", b).expect("put b");

    let mut c = HakoDoc::default();
    c.insert("active", Value::Bool(false));
    c.insert(
        "tags",
        Value::Array(vec![Value::Map(vec![(
            "k".to_string().into(),
            Value::String("y".into()),
        )])]),
    );
    db.put_owned("users", "c", c).expect("put c");

    assert!(db.await_quiescent(Duration::from_secs(60)), "quiescent");
}

fn trav() -> Query {
    let f = traverse_filter("users", "a", TraverseDir::Outgoing, None, 3);
    Query::new("users").where_filter(&f.field, f.op, f.value)
}

fn ids(db: &Hako, q: Query) -> Vec<String> {
    let mut out: Vec<String> = db.query(q).expect("query").into_iter().map(|(id, _)| id).collect();
    out.sort();
    out
}

fn not_active() -> Vec<Filter> {
    vec![Filter {
        field: "active".into(),
        op: Operator::Eq,
        value: Value::Bool(true),
    }]
}

fn tag_is_y() -> Vec<Filter> {
    vec![Filter {
        field: "k".into(),
        op: Operator::Eq,
        value: Value::String("y".into()),
    }]
}

fn tag_is_x() -> Vec<Filter> {
    vec![Filter {
        field: "k".into(),
        op: Operator::Eq,
        value: Value::String("x".into()),
    }]
}

/// The walk answers both hits.
#[test]
fn the_walk_answers_both_hits() {
    let (dir, db) = open_db("plain");
    seed(&db);
    assert_eq!(ids(&db, trav()), vec!["b".to_string(), "c".to_string()]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The negated group alone answers the not-active rows - the shape the
/// traverse scan has to agree with.
#[test]
fn the_negated_group_alone_answers_the_not_active_rows() {
    let (dir, db) = open_db("not-alone");
    seed(&db);
    let q = Query::new("users").where_not(not_active());
    assert_eq!(ids(&db, q), vec!["c".to_string()]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The negated group + the walk: the walk must drop the rows the
/// negation rejects. Before the fix the walk answered both hits.
#[test]
fn the_negated_group_filters_the_walk() {
    let (dir, db) = open_db("not-walk");
    seed(&db);
    let q = trav().where_not(not_active());
    assert_eq!(
        ids(&db, q),
        vec!["c".to_string()],
        "the NOT group must filter the walk's hits"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The elemMatch alone answers the rows whose array holds the element.
#[test]
fn the_elem_match_alone_answers_the_matching_rows() {
    let (dir, db) = open_db("elem-alone");
    seed(&db);
    let q = Query::new("users").elem_match("tags", tag_is_y());
    assert_eq!(ids(&db, q), vec!["c".to_string()]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The elemMatch + the walk: the walk must drop the rows the element
/// match rejects. Before the fix the walk answered both hits.
#[test]
fn the_elem_match_filters_the_walk() {
    let (dir, db) = open_db("elem-walk");
    seed(&db);
    let q = trav().elem_match("tags", tag_is_y());
    assert_eq!(
        ids(&db, q),
        vec!["c".to_string()],
        "the elemMatch must filter the walk's hits"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A negated group over a **missing** field is UNKNOWN and rejects the
/// row (the three-valued rule) - the walk must not answer it.
#[test]
fn a_negated_group_over_a_missing_field_rejects_the_hit() {
    let (dir, db) = open_db("not-missing");
    seed(&db);
    let q = trav().where_not(vec![Filter {
        field: "absent".into(),
        op: Operator::Eq,
        value: Value::Int(1),
    }]);
    assert!(
        ids(&db, q).is_empty(),
        "an absent field under a NOT is UNKNOWN and rejects the row"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The negated group is a **residual** filter: it runs after the walk,
/// so the walk must not be capped at the candidates (#494's rule - the
/// same one the plain residual filter follows).
#[test]
fn the_negated_group_does_not_cut_the_page_short() {
    const NODES: usize = 12;
    let (dir, db) = open_db("not-page");
    db.create_traverse_index("g").expect("traverse index");
    for i in 0..NODES {
        let mut doc = HakoDoc::default();
        if i + 1 < NODES {
            doc.insert(
                "link",
                Value::Reference {
                    collection: "g".into(),
                    doc_id: format!("n{:02}", i + 1),
                },
            );
        }
        // The even nodes are active - the NOT group keeps the odd ones.
        doc.insert("active", Value::Bool(i % 2 == 0));
        db.put_owned("g", &format!("n{i:02}"), doc).expect("put");
    }
    assert!(db.await_quiescent(Duration::from_secs(60)), "quiescent");

    let f = traverse_filter("g", "n00", TraverseDir::Outgoing, None, NODES);
    let q = Query::new("g")
        .where_filter(&f.field, f.op, f.value)
        .where_not(not_active())
        .limit(3);
    assert_eq!(
        ids(&db, q),
        vec!["n01".to_string(), "n03".to_string(), "n05".to_string()],
        "the page holds three matching rows, not the three walked candidates"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The elemMatch is a **residual** filter: it runs after the walk, so
/// the walk must not be capped at the candidates (#494's rule - the same
/// one the plain residual filter and the negated group follow).
#[test]
fn the_elem_match_does_not_cut_the_page_short() {
    const NODES: usize = 12;
    let (dir, db) = open_db("elem-page");
    db.create_traverse_index("g").expect("traverse index");
    for i in 0..NODES {
        let mut doc = HakoDoc::default();
        if i + 1 < NODES {
            doc.insert(
                "link",
                Value::Reference {
                    collection: "g".into(),
                    doc_id: format!("n{:02}", i + 1),
                },
            );
        }
        // The even nodes carry the tag.
        doc.insert(
            "tags",
            Value::Array(vec![Value::Map(vec![(
                "k".to_string().into(),
                Value::String(if i % 2 == 0 { "x".into() } else { "y".into() }),
            )])]),
        );
        db.put_owned("g", &format!("n{i:02}"), doc).expect("put");
    }
    assert!(db.await_quiescent(Duration::from_secs(60)), "quiescent");

    let f = traverse_filter("g", "n00", TraverseDir::Outgoing, None, NODES);
    let q = Query::new("g")
        .where_filter(&f.field, f.op, f.value)
        .elem_match("tags", tag_is_x())
        .limit(3);
    assert_eq!(
        ids(&db, q),
        vec!["n02".to_string(), "n04".to_string(), "n06".to_string()],
        "the page holds three matching rows, not the three walked candidates"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

//! The traverse path's RESIDUAL FILTER must read a dotted path (#497).
//!
//! The traverse path read the filter's field with a flat lookup
//! (`hit.doc.get`), while the decoded path reads the path
//! (`view.get_path`, the #71 F2 rule: descend into Map values only, an
//! absent path fails the predicate closed). A dotted filter therefore
//! never found its value: every hit's field read as absent, the filter
//! rejected the row, and the traverse query returned NO rows while the
//! same filter on the scan path returned the matching rows.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::index::traverse::TraverseDir;
use hakodb::query::builder::traverse_filter;
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

const NODES: usize = 12;

fn open_db(name: &str) -> (PathBuf, Hako) {
    let dir = std::env::temp_dir().join(format!(
        "hakodb-traverse-dotfilter-{}-{}",
        name,
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");
    (dir, db)
}

/// The nested age: a scattered permutation.
fn age_of(i: usize) -> i64 {
    ((i * 3) % 5) as i64
}

/// The chain n00 -> n01 -> ... -> n11. The walk from `n00` hits
/// n01..n11.
fn seed(db: &Hako) {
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
        doc.insert(
            "profile",
            Value::Map(vec![(Arc::from("age"), Value::Int(age_of(i)))]),
        );
        doc.insert("n", Value::Int(i as i64));
        db.put_owned("g", &format!("n{i:02}"), doc).expect("put");
    }
    assert!(db.await_quiescent(Duration::from_secs(60)), "quiescent");
}

/// The walk query with the residual filter.
fn trav_filtered(field: &str, op: Operator, value: Value) -> Query {
    let f = traverse_filter("g", "n00", TraverseDir::Outgoing, None, NODES);
    Query::new("g")
        .where_filter(&f.field, f.op, f.value)
        .where_filter(field, op, value)
        .limit(NODES)
}

fn ids(db: &Hako, q: Query) -> Vec<String> {
    db.query(q).expect("query").into_iter().map(|(id, _)| id).collect()
}

/// A dotted residual filter keeps the hits whose nested value matches.
#[test]
fn the_dotted_residual_filter_keeps_the_hits() {
    let (dir, db) = open_db("filter");
    seed(&db);

    // The walk hits n01..n11; the nested age is >= 3 for n01, n03, n06.
    let want: Vec<String> = (1..NODES)
        .filter(|i| age_of(*i) >= 3)
        .map(|i| format!("n{i:02}"))
        .collect();
    assert_eq!(
        ids(
            &db,
            trav_filtered("profile.age", Operator::Gte, Value::Int(3))
        ),
        want,
        "the dotted filter keeps the hits whose nested age matches"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The flat residual filter is unchanged.
#[test]
fn the_flat_residual_filter_is_unchanged() {
    let (dir, db) = open_db("flat");
    seed(&db);

    let want: Vec<String> = (1..NODES)
        .filter(|i| *i >= 5)
        .map(|i| format!("n{i:02}"))
        .collect();
    assert_eq!(
        ids(&db, trav_filtered("n", Operator::Gte, Value::Int(5))),
        want,
        "the flat filter keeps the hits whose flat value matches"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The traverse path and the scan path agree on the same dotted filter.
#[test]
fn the_lanes_agree_on_the_dotted_filter() {
    let (dir, db) = open_db("lanes");
    seed(&db);

    let mut want: Vec<String> = ids(
        &db,
        Query::new("g")
            .where_filter("profile.age", Operator::Gte, Value::Int(3))
            .limit(NODES * 2),
    );
    want.sort();

    let mut got = ids(
        &db,
        trav_filtered("profile.age", Operator::Gte, Value::Int(3)),
    );
    got.sort();

    assert_eq!(got, want, "the traverse and the scan path see the same rows");

    let _ = std::fs::remove_dir_all(&dir);
}

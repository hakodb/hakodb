//! #651: an elemMatch clause with an empty sub-filter list is refused.
//!
//! `ElemMatch`'s contract says it plainly (`src/query/query.rs`): "absent/
//! non-arrays never match; **empty sub-filter lists are refused at plan
//! time** (the clause would be vacuously true and match every doc)".
//!
//! The refusal was not implemented: the Rust API built the clause, the
//! plan carried it, and the runtime pass is
//! `clause.filters.iter().all(...)` - and `all()` over an empty iterator
//! is **true**, so every document whose field is a non-empty array
//! matched the clause.
//!
//! The fix has the two halves the contract asks for:
//!
//! * the **admission** refuses the shape (a loud error, never the wrong
//!   rows) - every query entry point checks it;
//! * the **runtime belt** treats an empty sub-filter list as matching
//!   nothing, so a clause that slips through (the watch matcher does not
//!   go through the query admission) can never widen the result set.

use hakodb::config::HakoConfig;
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::query::filter::{Filter, Operator};
use hakodb::query::query::Query;
use std::path::PathBuf;

fn tmp_dir(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hakodb-651-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&p);
    p
}

fn open_db(tag: &str) -> (PathBuf, Hako) {
    let dir = tmp_dir(tag);
    let db = Hako::open(&dir, HakoConfig::default()).expect("open");
    (dir, db)
}

/// A document whose `tags` is a **non-empty** array - the shape the empty
/// sub-filter list used to match.
fn seed(db: &Hako) {
    let mut doc = HakoDoc::default();
    doc.insert(
        "tags",
        Value::Array(vec![Value::String("a".into()), Value::String("b".into())]),
    );
    db.put("t", "d1", &doc).expect("put");
}

/// The Rust API refuses the shape: a loud error, never the wrong rows.
#[test]
fn the_rust_api_refuses_an_empty_elem_match() {
    let (dir, db) = open_db("refuse");
    seed(&db);

    let q = Query::new("t").elem_match("tags", vec![]);
    let err = db
        .query(q)
        .expect_err("an empty sub-filter list must be refused");
    let message = err.to_string();
    assert!(
        message.contains("elemMatch"),
        "the error must name the shape: {message}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The runtime belt: even where the plan slips through - the watch matcher
/// does not go through the query admission - an empty sub-filter list
/// matches **nothing**.
#[test]
fn the_belt_matches_nothing() {
    let (dir, db) = open_db("belt");
    seed(&db);

    let q = Query::new("t").elem_match("tags", vec![]);
    let plan = db.plan_for_watch(&q);
    let bytes = db
        .get_raw_bytes("t", "d1")
        .expect("raw")
        .expect("present");
    assert!(
        !Hako::matches_watch("d1", &bytes, &plan),
        "an empty sub-filter list must match nothing"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The control: a clause **with** a filter still answers its rows, and an
/// empty sub-filter list is the only refused shape.
#[test]
fn the_clause_with_a_filter_still_answers() {
    let (dir, db) = open_db("control");
    seed(&db);

    let q = Query::new("t").elem_match(
        "tags",
        vec![Filter {
            field: String::new(),
            op: Operator::Eq,
            value: Value::String("a".into()),
        }],
    );
    let hits: Vec<String> = db
        .query(q)
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(hits, ["d1"], "the clause with a filter answers its row");

    let _ = std::fs::remove_dir_all(&dir);
}

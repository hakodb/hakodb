//! #564: the full-text scan must not truncate the **candidates** before
//! the residual filter runs.
//!
//! The FTS route pushes the query's `limit` into the inverted-index scan
//! as a candidate budget (`planner.rs:188-198`), and the scan stops at
//! that budget (`executor.rs:4233-4241`). The residual predicate then
//! runs on those candidates, so the page comes up **short** - and with an
//! offset it is short by the offset as well (the budget is `limit`, not
//! `limit + offset`).
//!
//! The contract: the scan supplies **candidates**, the matcher decides
//! the **matches**, and the offset/limit cut over the matches. A
//! candidate budget may only be pushed into the scan when EVERY candidate
//! is a match.

use std::path::PathBuf;
use std::time::Duration;

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;

const ROWS: usize = 40;

fn cfg() -> HakoConfig {
    HakoConfig {
        durability_mode: DurabilityMode::Manual,
        ..Default::default()
    }
}

fn open(tag: &str) -> (PathBuf, Hako) {
    let dir = std::env::temp_dir().join(format!(
        "hako-fts-budget-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let db = Hako::open(&dir, cfg()).expect("open");
    (dir, db)
}

/// Every document carries the text "mango" (they all match the full-text
/// predicate); every fourth one is "fresh" (the residual predicate keeps
/// a quarter of them).
fn seed(db: &Hako) {
    for i in 0..ROWS {
        let mut d = HakoDoc::default();
        d.insert("text", Value::String(format!("mango fresh juice {i}")));
        d.insert("category", Value::String(if i % 4 == 0 { "fresh".into() } else { "old".into() }));
        db.put("records", &format!("r{i:02}"), &d).expect("put");
    }
    db.create_fts_index("records", "text").expect("fts");
    assert!(
        db.await_quiescent(Duration::from_secs(60)),
        "the fts index never settled"
    );
}

/// The truth: the full-text lane's own order, with the residual
/// predicate applied by the test. The page must be this list, sliced.
fn matching_in_fts_order(db: &Hako) -> Vec<String> {
    db.query(
        Query::new("records").where_filter("text", Operator::Match, Value::String("mango".into())),
    )
    .expect("query")
    .into_iter()
    .filter(|(_, doc)| matches!(doc.get("category"), Some(Value::String(s)) if s == "fresh"))
    .map(|(id, _)| id)
    .collect()
}

fn page(db: &Hako, offset: usize, limit: usize) -> Vec<String> {
    db.query(
        Query::new("records")
            .where_filter("text", Operator::Match, Value::String("mango".into()))
            .where_filter("category", Operator::Eq, Value::String("fresh".into()))
            .limit(limit)
            .offset(offset),
    )
    .expect("query")
    .into_iter()
    .map(|(id, _)| id)
    .collect()
}

/// The residual predicate decides the page: the full-text scan must not
/// cut the candidates before it.
#[test]
fn the_residual_filter_decides_the_page_not_the_candidate_budget() {
    let (dir, db) = open("residual");
    seed(&db);

    let matching = matching_in_fts_order(&db);
    assert_eq!(matching.len(), 10, "a quarter of the rows are fresh");

    let got = page(&db, 0, 10);
    assert_eq!(
        got, matching,
        "the page must be the matching rows, not the first candidates that survive the filter"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The offset cuts over the matches: the budget must be `limit + offset`,
/// not `limit`.
#[test]
fn the_offset_cuts_over_the_matches_not_the_candidates() {
    let (dir, db) = open("offset");
    seed(&db);

    let matching = matching_in_fts_order(&db);
    assert_eq!(matching.len(), 10, "a quarter of the rows are fresh");

    let got = page(&db, 5, 10);
    let expected: Vec<String> = matching.iter().skip(5).cloned().collect();
    assert_eq!(
        got, expected,
        "the page must be the matching rows after the offset"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The control: a full-text query with **no** residual predicate - every
/// candidate is a match, so the budget may stay in the scan.
#[test]
fn the_full_text_only_shape_keeps_its_candidate_budget() {
    let (dir, db) = open("control");
    seed(&db);

    let got: Vec<String> = db
        .query(
            Query::new("records")
                .where_filter("text", Operator::Match, Value::String("mango".into()))
                .limit(10),
        )
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(got.len(), 10, "the full-text lane answers its page");

    let _ = std::fs::remove_dir_all(&dir);
}

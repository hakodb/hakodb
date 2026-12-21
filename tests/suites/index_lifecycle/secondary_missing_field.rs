//! #476: an index-served ORDER BY must not drop the documents that lack
//! the ordered field.
//!
//! A secondary index holds only the documents that CARRY the field. The
//! scan keeps the documents without it - they sort FIRST (`None` is below
//! `Some`) - so an index-served ORDER BY answered a DIFFERENT row set: it
//! silently dropped them, and a LIMIT then returned the wrong page.
//!
//! Every query runs twice: once on a collection with a secondary index and
//! once on an identical collection without one. The two must answer the
//! same rows - and, when the query asks for an order, in the same order.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "hako-secondary-missing-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&path);
    path
}

/// The same rows AND the same order (the ORDER BY values, row for row).
///
/// The tie order is not compared: the scan path keeps its scan order for
/// the rows that share an ORDER BY value, the index path walks the doc
/// ids. A document without the field renders as the empty string, so the
/// group of them compares equal whatever its internal order is.
fn same_answer(db: &Hako, tag: &str, q: impl Fn(&str) -> Query) {
    let indexed = answer(db, q("idx"));
    let scanned = answer(db, q("scan"));
    assert_eq!(
        indexed, scanned,
        "the index plan and the scan plan disagree: {tag}"
    );
}

/// The rows of a query: the doc ids and the ORDER BY values, in order.
fn answer(db: &Hako, q: Query) -> Vec<(String, String)> {
    db.query(q)
        .expect("query")
        .into_iter()
        .map(|(id, doc)| {
            let value = doc
                .get("score")
                .map(|v| format!("{v:?}"))
                .unwrap_or_default();
            (id, value)
        })
        .collect()
}

/// The same ROW SET (the order is not part of the contract).
fn same_set(db: &Hako, tag: &str, q: impl Fn(&str) -> Query) {
    let mut indexed: Vec<String> = db.query(q("idx")).expect("query").into_iter().map(|(id, _)| id).collect();
    let mut scanned: Vec<String> = db.query(q("scan")).expect("query").into_iter().map(|(id, _)| id).collect();
    indexed.sort();
    scanned.sort();
    assert_eq!(
        indexed, scanned,
        "the index plan and the scan plan disagree: {tag}"
    );
}

/// Seed the same documents into "idx" (indexed) and "scan" (not indexed).
/// Every third document carries the `score` field.
fn seed(db: &Hako, rows: usize) {
    let mut batch = Vec::new();
    for i in 0..rows {
        let mut doc = HakoDoc::default();
        doc.insert("name", Value::String(format!("n{i:03}")));
        if i % 3 == 0 {
            doc.insert("score", Value::Int(i as i64));
        }
        for col in ["idx", "scan"] {
            batch.push(BatchMutation::Put {
                collection: col.into(),
                doc_id: format!("d{i:03}"),
                doc: doc.clone(),
            });
        }
    }
    db.write_batch(batch).expect("seed");
}

/// The index must be READY before the planner may use it, else the query
/// silently takes the scan path and the test would prove nothing.
fn ready(db: &Hako) {
    assert!(
        db.await_quiescent(std::time::Duration::from_secs(60)),
        "the index backfill did not settle"
    );
}

/// The core defect: the index-served ORDER BY dropped the documents
/// without the field (the row set was the index's, not the collection's).
#[test]
fn the_order_by_keeps_the_documents_without_the_field() {
    let dir = temp_dir("order");
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");
    seed(&db, 30);
    db.create_index("idx", "score").expect("secondary");
    ready(&db);

    same_answer(&db, "asc", |c| Query::new(c).order_by("score", true));
    same_answer(&db, "desc", |c| Query::new(c).order_by("score", false));
}

/// The documents without the field sort FIRST, so a LIMIT picked the
/// wrong page: the index walk started at the first indexed value.
#[test]
fn a_limited_page_matches_the_scan() {
    let dir = temp_dir("limit");
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");
    seed(&db, 30);
    db.create_index("idx", "score").expect("secondary");
    ready(&db);

    same_answer(&db, "limit", |c| {
        Query::new(c).order_by("score", true).limit(5)
    });
    same_answer(&db, "limit-desc", |c| {
        Query::new(c).order_by("score", false).limit(5)
    });
    same_answer(&db, "offset", |c| {
        Query::new(c).order_by("score", true).offset(4).limit(5)
    });
}

/// A filter on the ordered field rejects the documents without it (the
/// scan requires the field to be present), so the index may still serve
/// the row set - and it must: the index is the fast path.
#[test]
fn a_filter_on_the_field_still_rides_the_index() {
    let dir = temp_dir("filter");
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");
    seed(&db, 30);
    db.create_index("idx", "score").expect("secondary");
    ready(&db);

    let plan = db
        .explain_report(
            Query::new("idx")
                .where_filter("score", Operator::Gt, Value::Int(10))
                .order_by("score", true),
        )
        .expect("explain");
    assert_eq!(
        plan.scan, "secondary_index_range(score)",
        "a filter on the field keeps the index"
    );
    same_set(&db, "filter", |c| {
        Query::new(c)
            .where_filter("score", Operator::Gt, Value::Int(10))
            .order_by("score", true)
    });
}

/// The common case: every document carries the field, so the index
/// covers the collection and the index-served ORDER BY stands.
#[test]
fn an_index_that_covers_every_document_still_rides_the_index() {
    let dir = temp_dir("covers");
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");

    let mut batch = Vec::new();
    for i in 0..30 {
        let mut doc = HakoDoc::default();
        doc.insert("score", Value::Int(i as i64));
        for col in ["idx", "scan"] {
            batch.push(BatchMutation::Put {
                collection: col.into(),
                doc_id: format!("d{i:03}"),
                doc: doc.clone(),
            });
        }
    }
    db.write_batch(batch).expect("seed");
    db.create_index("idx", "score").expect("secondary");
    ready(&db);

    let plan = db
        .explain_report(Query::new("idx").order_by("score", true))
        .expect("explain");
    assert_eq!(
        plan.scan, "secondary_index_range(score)",
        "an index that covers the collection keeps the index"
    );
    same_answer(&db, "covers", |c| Query::new(c).order_by("score", true));
}

/// A document written WITHOUT the field breaks the coverage: the cached
/// plan must not be reused (the index no longer holds the collection's
/// row set).
#[test]
fn a_document_added_without_the_field_keeps_the_answer_right() {
    let dir = temp_dir("added");
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");

    let mut batch = Vec::new();
    for i in 0..30 {
        let mut doc = HakoDoc::default();
        doc.insert("score", Value::Int(i as i64));
        batch.push(BatchMutation::Put {
            collection: "idx".into(),
            doc_id: format!("d{i:03}"),
            doc: doc.clone(),
        });
    }
    db.write_batch(batch).expect("seed");
    db.create_index("idx", "score").expect("secondary");
    ready(&db);

    // The first query caches the index-served plan.
    let first = db
        .query(Query::new("idx").order_by("score", true))
        .expect("query");
    assert_eq!(first.len(), 30);

    // A document without the field: the index no longer covers the
    // collection.
    let mut doc = HakoDoc::default();
    doc.insert("name", Value::String("no-score".into()));
    db.put_owned("idx", "d999", doc).expect("write");
    ready(&db);

    let second = db
        .query(Query::new("idx").order_by("score", true))
        .expect("query");
    assert_eq!(
        second.len(),
        31,
        "the document without the field must not be dropped"
    );
    assert!(
        second.iter().any(|(id, _)| id == "d999"),
        "the document without the field must be in the answer"
    );
}

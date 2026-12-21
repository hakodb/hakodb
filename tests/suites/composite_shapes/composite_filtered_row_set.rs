//! #505: the composite walk may serve the row set when the documents it
//! drops are exactly the documents the query rejects.
//!
//! A composite index holds only the documents that carry **every** indexed
//! field, so it drops the documents that lack one. #477 made the planner
//! refuse the walk in that case - correct, but too coarse: a query that
//! filters one of the composite's fields already rejects the documents
//! that lack it.
//!
//! The C++ `Cmp` lane (the benchmark: `WHERE tenant = 'tenant-2' ORDER BY
//! score DESC LIMIT 20`) is that shape. The benchmark's bulk-update stage
//! replaces 100 documents with a document that carries only `status`, so
//! they leave the composite tree - and the secondary index on `tenant`
//! too. The tree therefore held 9 900 of the collection's 10 000
//! documents, #477 refused the walk, and the lane fell back to the
//! secondary posting plus a TopN sort: **17.5x slower** than v0.25.5.
//!
//! The rule: the composite tree is a SUBSET of the secondary index on the
//! filtered field F (the tree holds the documents that carry F AND every
//! other indexed field). Equal counts mean equal sets, so every document
//! that carries F carries every indexed field too - the tree drops only
//! the documents the query rejects.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::index::composite::definition::SortDirection;
use hakodb::query::filter::Operator;
use hakodb::query::plan::ScanType;
use hakodb::query::query::Query;

/// The composite paths only ride the index when the collection is big
/// enough (`work_per_thread > 50`, four query workers by default) - below
/// that the query takes the scan path and the test would prove nothing.
const ROWS: usize = 300;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "hako-composite-filtered-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&path);
    path
}

fn ids(db: &Hako, q: Query) -> Vec<String> {
    db.query(q)
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

/// The same ROW SET (the order is not part of the contract).
fn same_set(db: &Hako, tag: &str, q: impl Fn(&str) -> Query) {
    let mut indexed = ids(db, q("idx"));
    let mut scanned = ids(db, q("scan"));
    indexed.sort();
    scanned.sort();
    assert_eq!(
        indexed, scanned,
        "the index plan and the scan plan disagree: {tag}"
    );
}

/// The same rows IN THE SAME ORDER (the ORDER BY is part of the contract).
///
/// The tie order is NOT compared: the scan path keeps its scan order for
/// the rows that share an ORDER BY value, the index path walks the doc
/// ids. The ORDER BY VALUES must match, row for row.
fn same_order(db: &Hako, tag: &str, fields: &[&str], q: impl Fn(&str) -> Query) {
    let indexed = order_values(db, fields, q("idx"));
    let scanned = order_values(db, fields, q("scan"));
    assert_eq!(
        indexed, scanned,
        "the index plan and the scan plan disagree: {tag}"
    );
}

fn order_values(db: &Hako, fields: &[&str], q: Query) -> Vec<Vec<String>> {
    db.query(q)
        .expect("query")
        .into_iter()
        .map(|(_, doc)| {
            fields
                .iter()
                .map(|f| match doc.get(f) {
                    Some(v) => format!("{v:?}"),
                    None => String::new(),
                })
                .collect()
        })
        .collect()
}

/// Seed the same documents into "idx" (indexed) and "scan" (not indexed).
fn seed(db: &Hako, rows: usize) {
    let mut batch = Vec::new();
    for i in 0..rows {
        let mut doc = HakoDoc::default();
        doc.insert("tenant", Value::String(format!("tenant-{}", i % 8)));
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
}

/// The benchmark's bulk-update stage: every tenth document is REPLACED by
/// a document that carries only `status` - it leaves the composite tree
/// AND the secondary index on `tenant` (the two counts stay equal).
fn replace_every_tenth(db: &Hako) {
    let mut batch = Vec::new();
    for i in 0..ROWS {
        if i % 10 != 0 {
            continue;
        }
        let mut doc = HakoDoc::default();
        doc.insert("status", Value::String("updated".into()));
        for col in ["idx", "scan"] {
            batch.push(BatchMutation::Put {
                collection: col.into(),
                doc_id: format!("d{i:03}"),
                doc: doc.clone(),
            });
        }
    }
    db.write_batch(batch).expect("bulk update");
}

/// The index must be READY before the planner may use it, else the query
/// silently takes the scan path and the test would prove nothing.
fn ready(db: &Hako) {
    assert!(
        db.await_quiescent(std::time::Duration::from_secs(60)),
        "the index backfill did not settle"
    );
}

/// The bench indexes: a secondary on `tenant` and the composite
/// `(tenant ASC, score DESC)`.
fn indexes(db: &Hako) {
    db.create_index("idx", "tenant").expect("secondary");
    db.create_composite_index(
        "idx",
        vec![
            ("tenant".to_string(), SortDirection::Asc),
            ("score".to_string(), SortDirection::Desc),
        ],
    )
    .expect("composite");
    ready(db);
}

/// The Cmp shape: the documents the tree drops fail the query's filter, so
/// the composite serves the row set - and the answer is the scan's answer.
#[test]
fn the_composite_serves_the_row_set_when_the_dropped_docs_fail_the_filter() {
    let dir = temp_dir("cmp");
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");
    seed(&db, ROWS);
    indexes(&db);
    replace_every_tenth(&db);
    ready(&db);

    let q = |c: &str| {
        Query::new(c)
            .where_filter("tenant", Operator::Eq, Value::String("tenant-2".into()))
            .order_by("score", false)
            .limit(20)
    };
    let plan = db.explain(q("idx")).expect("explain");
    assert!(
        matches!(plan.scan, ScanType::CompositeIndex { .. }),
        "the composite must serve the row set: {:?}",
        plan.scan
    );
    assert!(plan.order_by_satisfied, "the tree's order is the answer's order");
    same_order(&db, "cmp", &["score"], q);

    let _ = std::fs::remove_dir_all(&dir);
}

/// The guard: a document that carries the FILTERED field but lacks the
/// composite's other field belongs in the answer - the tree cannot hold
/// it, so the walk must stay refused (the counts differ).
#[test]
fn a_document_that_carries_the_filtered_field_is_never_dropped() {
    let dir = temp_dir("guard");
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");
    seed(&db, ROWS);
    indexes(&db);
    replace_every_tenth(&db);

    // Carries `tenant` (the filtered field) but not `score`: it matches the
    // query, and the composite tree cannot hold it.
    let mut doc = HakoDoc::default();
    doc.insert("tenant", Value::String("tenant-2".into()));
    for col in ["idx", "scan"] {
        db.write_batch(vec![BatchMutation::Put {
            collection: col.into(),
            doc_id: "d_new".into(),
            doc: doc.clone(),
        }])
        .expect("write");
    }
    ready(&db);

    let q = |c: &str| {
        Query::new(c)
            .where_filter("tenant", Operator::Eq, Value::String("tenant-2".into()))
            .order_by("score", false)
            .limit(20)
    };
    let plan = db.explain(q("idx")).expect("explain");
    assert!(
        !matches!(plan.scan, ScanType::CompositeIndex { .. }),
        "the walk must stay refused: {:?}",
        plan.scan
    );
    same_order(&db, "guard", &["score"], q);
    // The document has no `score`: it sorts last in the DESC order and the
    // LIMIT cuts it - the unlimited query must still answer it.
    let all = Query::new("idx")
        .where_filter("tenant", Operator::Eq, Value::String("tenant-2".into()));
    assert!(
        ids(&db, all).contains(&"d_new".to_string()),
        "the document that carries the filtered field belongs in the answer"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The plan cache must not survive the premise breaking: a document that
/// carries the filtered field but not the composite's other field makes
/// the tree's row set smaller than the answer's.
#[test]
fn the_cached_plan_expires_when_the_premise_breaks() {
    let dir = temp_dir("cache");
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");
    seed(&db, ROWS);
    indexes(&db);
    replace_every_tenth(&db);
    ready(&db);

    let q = |c: &str| {
        Query::new(c)
            .where_filter("tenant", Operator::Eq, Value::String("tenant-2".into()))
            .order_by("score", false)
            .limit(20)
    };
    same_order(&db, "before", &["score"], q);

    // The premise breaks: the new document carries `tenant` but not
    // `score`, so the tree drops a document the query keeps.
    let mut doc = HakoDoc::default();
    doc.insert("tenant", Value::String("tenant-2".into()));
    for col in ["idx", "scan"] {
        db.write_batch(vec![BatchMutation::Put {
            collection: col.into(),
            doc_id: "d_new".into(),
            doc: doc.clone(),
        }])
        .expect("write");
    }
    ready(&db);

    same_order(&db, "after", &["score"], q);
    let all = Query::new("idx")
        .where_filter("tenant", Operator::Eq, Value::String("tenant-2".into()));
    assert!(
        ids(&db, all).contains(&"d_new".to_string()),
        "the document that carries the filtered field belongs in the answer"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The other composite shapes ride the same rule: the eq-prefix + range
/// walk (the P4 path) and the plain ORDER BY walk.
#[test]
fn the_other_composite_shapes_use_the_same_rule() {
    let dir = temp_dir("shapes");
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");
    seed(&db, ROWS);
    indexes(&db);
    replace_every_tenth(&db);
    ready(&db);

    // The eq-prefix + range walk.
    let q = |c: &str| {
        Query::new(c)
            .where_filter("tenant", Operator::Eq, Value::String("tenant-2".into()))
            .where_filter("score", Operator::Gte, Value::Int(10))
    };
    let plan = db.explain(q("idx")).expect("explain");
    assert!(
        matches!(plan.scan, ScanType::CompositeIndexRange { .. }),
        "the composite range must serve the row set: {:?}",
        plan.scan
    );
    same_set(&db, "range", q);

    // The plain ORDER BY walk (no filter): the tree does not cover the
    // collection and the query rejects nothing - the walk stays refused.
    let q2 = |c: &str| Query::new(c).order_by("score", false);
    let plan2 = db.explain(q2("idx")).expect("explain");
    assert!(
        !matches!(plan2.scan, ScanType::CompositeIndexRange { .. }),
        "the walk must stay refused without a filter: {:?}",
        plan2.scan
    );
    same_set(&db, "order", q2);

    let _ = std::fs::remove_dir_all(&dir);
}

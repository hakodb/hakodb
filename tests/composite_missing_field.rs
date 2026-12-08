//! #477: an index-served query must not drop the documents that lack one
//! of the composite index's fields.
//!
//! A composite index holds only the documents that carry **every** indexed
//! field. The planner hands the tree's walk to the executor as the
//! answer's row set, so the documents the tree does not hold were
//! silently dropped - while the scan keeps them (a document without the
//! field sorts FIRST: `None` is below `Some`).
//!
//! Every query runs twice: once on a collection with a composite index and
//! once on an identical collection without one. The two must answer the
//! same rows - and, when the query asks for an order, in the same order.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::index::composite::definition::SortDirection;
use hakodb::query::filter::Operator;
use hakodb::query::plan::ScanType;
use hakodb::query::query::Query;

/// The composite-range planner path only rides the index when the
/// collection is big enough (`work_per_thread > 50`, four query workers by
/// default) - below that the query takes the scan path and the test would
/// prove nothing.
const ROWS: usize = 300;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "hako-composite-missing-{tag}-{}-{}",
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
///
/// Every third document lacks `name` and every third lacks `extra`; the
/// composite holds only the documents that carry BOTH.
fn seed(db: &Hako, rows: usize) {
    let mut batch = Vec::new();
    for i in 0..rows {
        let mut doc = HakoDoc::default();
        doc.insert("cat", Value::String(format!("c{}", i % 7)));
        if i % 3 != 0 {
            doc.insert("name", Value::String(format!("n{i:03}")));
        }
        if i % 3 != 1 {
            doc.insert("extra", Value::Int(i as i64));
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

/// The composite `(cat, name, extra)`.
fn composite(db: &Hako) {
    db.create_composite_index(
        "idx",
        vec![
            ("cat".to_string(), SortDirection::Asc),
            ("name".to_string(), SortDirection::Asc),
            ("extra".to_string(), SortDirection::Asc),
        ],
    )
    .expect("composite");
    ready(db);
}

/// The core defect: the pure ORDER BY path handed the tree's row set to
/// the executor, so the documents without every indexed field vanished.
#[test]
fn the_order_by_keeps_the_documents_without_the_field() {
    let dir = temp_dir("order");
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");
    seed(&db, ROWS);
    composite(&db);

    same_order(&db, "asc", &["cat", "name"], |c| {
        Query::new(c).order_by("cat", true).order_by("name", true)
    });
    same_order(&db, "desc", &["cat", "name"], |c| {
        Query::new(c).order_by("cat", false).order_by("name", false)
    });
    // A LIMIT picked the wrong page: the documents without the field sort
    // first, so the index walk started in the middle of the answer.
    same_order(&db, "limit", &["cat", "name"], |c| {
        Query::new(c)
            .order_by("cat", true)
            .order_by("name", true)
            .limit(10)
    });

    let _ = std::fs::remove_dir_all(&dir);
}

/// The eq-prefix + order path: the prefix filter rejects the documents
/// without the LEADING field, but the documents without a TRAILING field
/// were still dropped.
#[test]
fn the_eq_prefix_order_keeps_the_documents_without_the_field() {
    let dir = temp_dir("prefix-order");
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");
    seed(&db, ROWS);
    composite(&db);

    same_order(&db, "prefix-order", &["name"], |c| {
        Query::new(c)
            .where_filter("cat", Operator::Eq, Value::String("c0".into()))
            .where_filter("name", Operator::Gte, Value::String("n000".into()))
            .order_by("name", true)
    });

    let _ = std::fs::remove_dir_all(&dir);
}

/// The plain range path (no ORDER BY): the walk's row set was the
/// answer's row set there too.
#[test]
fn the_range_keeps_the_documents_without_the_field() {
    let dir = temp_dir("range");
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");
    seed(&db, ROWS);
    composite(&db);

    same_set(&db, "range", |c| {
        Query::new(c)
            .where_filter("cat", Operator::Eq, Value::String("c0".into()))
            .where_filter("name", Operator::Gte, Value::String("n000".into()))
    });

    let _ = std::fs::remove_dir_all(&dir);
}

/// The point-lookup path: the prefix walk over the tree could not see the
/// documents without the trailing field - the answer was EMPTY where the
/// scan found the row.
#[test]
fn the_point_lookup_keeps_the_documents_without_the_field() {
    let dir = temp_dir("point");
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");
    seed(&db, ROWS);
    composite(&db);

    same_set(&db, "point", |c| {
        Query::new(c)
            .where_filter("cat", Operator::Eq, Value::String("c0".into()))
            .where_filter("name", Operator::Eq, Value::String("n007".into()))
    });

    let _ = std::fs::remove_dir_all(&dir);
}

/// The plan cache must not survive the coverage breaking: a document
/// written WITHOUT the indexed field changes the tree's row set, and the
/// cached plan would keep dropping it.
#[test]
fn the_cached_plan_expires_when_the_coverage_breaks() {
    let dir = temp_dir("cache");
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg.clone()).expect("open");

    // Every document carries both fields: the tree covers the collection,
    // so the pure ORDER BY rides the composite.
    let mut batch = Vec::new();
    for i in 0..ROWS {
        let mut doc = HakoDoc::default();
        doc.insert("cat", Value::String(format!("c{}", i % 7)));
        doc.insert("name", Value::String(format!("n{i:03}")));
        for col in ["idx", "scan"] {
            batch.push(BatchMutation::Put {
                collection: col.into(),
                doc_id: format!("d{i:03}"),
                doc: doc.clone(),
            });
        }
    }
    db.write_batch(batch).expect("seed");
    db.create_composite_index(
        "idx",
        vec![
            ("cat".to_string(), SortDirection::Asc),
            ("name".to_string(), SortDirection::Asc),
        ],
    )
    .expect("composite");
    ready(&db);

    let q = |c: &str| Query::new(c).order_by("cat", true).order_by("name", true);
    same_order(&db, "before", &["cat", "name"], q);

    // A document without `name`: the tree cannot hold it, so the walk's
    // row set is no longer the collection's.
    let mut doc = HakoDoc::default();
    doc.insert("cat", Value::String("c0".into()));
    for col in ["idx", "scan"] {
        db.write_batch(vec![BatchMutation::Put {
            collection: col.into(),
            doc_id: "d_new".into(),
            doc: doc.clone(),
        }])
        .expect("write");
    }
    ready(&db);

    same_order(&db, "after", &["cat", "name"], q);

    let _ = std::fs::remove_dir_all(&dir);
}

/// The perf guards: the paths that were RIGHT must keep riding the index.
///
/// - a composite that covers every document keeps the pure ORDER BY path,
/// - a query that filters EVERY composite field keeps the range path (the
///   documents the tree drops fail one of those filters).
#[test]
fn the_covered_paths_still_ride_the_index() {
    let dir = temp_dir("guards");
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg.clone()).expect("open");

    // Every document carries both fields: the tree covers the collection.
    let mut batch = Vec::new();
    for i in 0..ROWS {
        let mut doc = HakoDoc::default();
        doc.insert("cat", Value::String(format!("c{}", i % 7)));
        doc.insert("name", Value::String(format!("n{i:03}")));
        for col in ["idx", "scan"] {
            batch.push(BatchMutation::Put {
                collection: col.into(),
                doc_id: format!("d{i:03}"),
                doc: doc.clone(),
            });
        }
    }
    db.write_batch(batch).expect("seed");
    db.create_composite_index(
        "idx",
        vec![
            ("cat".to_string(), SortDirection::Asc),
            ("name".to_string(), SortDirection::Asc),
        ],
    )
    .expect("composite");
    ready(&db);

    let plan = db
        .explain(Query::new("idx").order_by("cat", true).order_by("name", true))
        .expect("explain");
    assert!(
        matches!(plan.scan, ScanType::CompositeIndexRange { .. }),
        "the covered composite must still serve the ORDER BY: {:?}",
        plan.scan
    );

    // The sparse tree, but the query filters EVERY composite field: the
    // documents the tree drops fail one of those filters.
    let dir2 = temp_dir("guards-sparse");
    let db2 = Hako::open(&dir2, cfg.clone()).expect("open");
    seed(&db2, ROWS);
    db2.create_composite_index(
        "idx",
        vec![
            ("cat".to_string(), SortDirection::Asc),
            ("name".to_string(), SortDirection::Asc),
        ],
    )
    .expect("composite");
    ready(&db2);

    let plan = db2
        .explain(
            Query::new("idx")
                .where_filter("cat", Operator::Eq, Value::String("c0".into()))
                .where_filter("name", Operator::Gte, Value::String("n000".into())),
        )
        .expect("explain");
    assert!(
        matches!(plan.scan, ScanType::CompositeIndexRange { .. }),
        "the fully filtered query must still ride the composite: {:?}",
        plan.scan
    );

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&dir2);
}

//! #473: the composite index must order its keys by the VALUE they encode.
//!
//! The composite has its own key encoder (`src/index/composite/key_encoder.rs`)
//! and it is not order-preserving either - the strings are length-first and
//! the Int / Timestamp values are two's-complement. The tree walks in the
//! ENCODED order while the planner claims the walk satisfies the ORDER BY:
//! a range across zero panicked ("range start is greater than range end in
//! BTreeMap"), an index-served ORDER BY answered in the encoded order and a
//! string range dropped the rows it should keep.
//!
//! Every query runs twice: once on a collection with a composite index and
//! once on an identical collection without one. The two must answer the same
//! rows - and, when the query asks for an order, in the same order.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::index::composite::definition::SortDirection;
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;

/// The composite-range planner path only rides the index when the
/// collection is big enough (`work_per_thread > 50`, four query workers by
/// default) - below that the query takes the scan path and the test would
/// prove nothing.
const ROWS: usize = 300;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "hako-composite-order-{tag}-{}-{}",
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
/// The tie order is NOT compared: the scan path keeps its scan order for the
/// rows that share an ORDER BY value, the index path walks the doc ids. The
/// ORDER BY VALUES must match, row for row.
fn same_order(db: &Hako, tag: &str, fields: &[&str], q: impl Fn(&str) -> Query) {
    let indexed = order_values(db, fields, q("idx"));
    let scanned = order_values(db, fields, q("scan"));
    assert_eq!(
        indexed, scanned,
        "the index plan and the scan plan disagree: {tag}"
    );
}

/// The ORDER BY values of the rows, in the order the query returned them.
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
fn seed(db: &Hako, docs: &[(String, HakoDoc)]) {
    let mut batch = Vec::new();
    for (id, doc) in docs {
        for col in ["idx", "scan"] {
            batch.push(BatchMutation::Put {
                collection: col.into(),
                doc_id: id.clone(),
                doc: doc.clone(),
            });
        }
    }
    db.write_batch(batch).expect("seed");
}

/// The index must be READY before the planner may use it, else the query
/// silently takes the scan path and the test proves nothing.
fn ready(db: &Hako) {
    assert!(
        db.await_quiescent(std::time::Duration::from_secs(60)),
        "the index backfill did not settle"
    );
}

/// A range that spans zero: the encoded bounds used to be inverted (the
/// negatives sort AFTER the positives in the byte order) and the range
/// panicked.
#[test]
fn a_leading_range_across_zero_selects_the_same_rows() {
    let dir = temp_dir("span-zero");
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");

    let mut docs = Vec::new();
    for i in 0..ROWS {
        let mut doc = HakoDoc::default();
        doc.insert("score", Value::Int(i as i64 - 100));
        doc.insert("cat", Value::String(format!("c{}", i % 3)));
        docs.push((format!("d{i:03}"), doc));
    }
    seed(&db, &docs);
    db.create_composite_index(
        "idx",
        vec![
            ("score".to_string(), SortDirection::Asc),
            ("cat".to_string(), SortDirection::Asc),
        ],
    )
    .expect("composite");
    ready(&db);

    same_set(&db, "span-zero", |c| {
        Query::new(c)
            .where_filter("score", Operator::Gte, Value::Int(-10))
            .where_filter("score", Operator::Lte, Value::Int(10))
    });
    same_set(&db, "negatives-only", |c| {
        Query::new(c)
            .where_filter("score", Operator::Gte, Value::Int(-15))
            .where_filter("score", Operator::Lte, Value::Int(-5))
    });
    same_set(&db, "positives-only", |c| {
        Query::new(c)
            .where_filter("score", Operator::Gte, Value::Int(5))
            .where_filter("score", Operator::Lte, Value::Int(15))
    });
    // ... and the same range WITH an ORDER BY: the index order is the value
    // order, so the rows come back sorted.
    same_order(&db, "span-zero-order", &["score"], |c| {
        Query::new(c)
            .where_filter("score", Operator::Gte, Value::Int(-10))
            .where_filter("score", Operator::Lte, Value::Int(10))
            .order_by("score", true)
    });

    let _ = std::fs::remove_dir_all(&dir);
}

/// An ORDER BY that rides the composite must answer in the VALUE order. The
/// encoded order is length-first for the strings, so "z" used to come before
/// "aa" (and last in the descending walk).
#[test]
fn an_index_served_order_by_is_the_value_order() {
    let dir = temp_dir("string-order");
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");

    let mut names: Vec<String> = (0..24).map(|i| format!("aa{i:02}")).collect();
    names.push("z".to_string());
    names.push("b".to_string());
    let mut docs = Vec::new();
    for (i, name) in names.iter().enumerate() {
        let mut doc = HakoDoc::default();
        doc.insert("cat", Value::String("c".to_string()));
        doc.insert("name", Value::String(name.clone()));
        docs.push((format!("d{i:03}"), doc));
    }
    seed(&db, &docs);
    db.create_composite_index(
        "idx",
        vec![
            ("cat".to_string(), SortDirection::Asc),
            ("name".to_string(), SortDirection::Asc),
        ],
    )
    .expect("composite");
    ready(&db);

    same_order(&db, "asc", &["cat", "name"], |c| {
        Query::new(c).order_by("cat", true).order_by("name", true)
    });
    same_order(&db, "desc", &["cat", "name"], |c| {
        Query::new(c).order_by("cat", false).order_by("name", false)
    });
    same_order(&db, "asc-limit", &["cat", "name"], |c| {
        Query::new(c)
            .order_by("cat", true)
            .order_by("name", true)
            .limit(5)
    });
    same_order(&db, "desc-limit", &["cat", "name"], |c| {
        Query::new(c)
            .order_by("cat", false)
            .order_by("name", false)
            .limit(5)
    });

    let _ = std::fs::remove_dir_all(&dir);
}

/// A `Desc` composite field must walk in the DESCENDING value order: the
/// payload's byte inversion reverses neither the two's-complement Ints nor
/// the length-first strings.
#[test]
fn a_descending_composite_field_walks_in_the_descending_value_order() {
    let dir = temp_dir("desc");
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");

    let mut docs = Vec::new();
    for i in 0..ROWS {
        let mut doc = HakoDoc::default();
        doc.insert("score", Value::Int(i as i64 - 100));
        doc.insert("name", Value::String(format!("n{i}")));
        docs.push((format!("d{i:03}"), doc));
    }
    seed(&db, &docs);
    db.create_composite_index(
        "idx",
        vec![
            ("score".to_string(), SortDirection::Desc),
            ("name".to_string(), SortDirection::Asc),
        ],
    )
    .expect("composite");
    ready(&db);

    // The ORDER BY rides the descending field: the tree walks from the
    // highest score down.
    same_order(&db, "desc-order", &["score"], |c| Query::new(c).order_by("score", false));
    same_order(&db, "asc-order", &["score"], |c| Query::new(c).order_by("score", true));
    // ... and the range on the descending field selects the same rows.
    same_set(&db, "desc-range", |c| {
        Query::new(c)
            .where_filter("score", Operator::Gte, Value::Int(-5))
            .where_filter("score", Operator::Lte, Value::Int(5))
    });
    same_set(&db, "desc-range-above", |c| {
        Query::new(c)
            .where_filter("score", Operator::Gte, Value::Int(5))
            .where_filter("score", Operator::Lte, Value::Int(50))
    });

    let _ = std::fs::remove_dir_all(&dir);
}

/// A string range with unequal-length bounds used to drop the rows whose
/// value sorts inside the range ("aa" is between "a" and "c").
#[test]
fn a_string_range_keeps_the_rows_inside_the_range() {
    let dir = temp_dir("string-range");
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");

    let mut docs = Vec::new();
    for i in 0..ROWS {
        // The names cycle through the lengths: the length-first encoding put
        // "z" before "aa", so a range that ends at "c" dropped the longer
        // names inside it.
        let name = match i % 7 {
            0 => "a".to_string(),
            1 => "aa".to_string(),
            2 => "b".to_string(),
            3 => "bb".to_string(),
            4 => "c".to_string(),
            5 => "d".to_string(),
            _ => "z".to_string(),
        };
        let mut doc = HakoDoc::default();
        doc.insert("name", Value::String(name));
        doc.insert("cat", Value::String("c".to_string()));
        docs.push((format!("d{i:03}"), doc));
    }
    seed(&db, &docs);
    db.create_composite_index(
        "idx",
        vec![
            ("name".to_string(), SortDirection::Asc),
            ("cat".to_string(), SortDirection::Asc),
        ],
    )
    .expect("composite");
    ready(&db);

    same_set(&db, "a-c", |c| {
        Query::new(c)
            .where_filter("name", Operator::Gte, Value::String("a".into()))
            .where_filter("name", Operator::Lte, Value::String("c".into()))
    });
    same_set(&db, "aa-c", |c| {
        Query::new(c)
            .where_filter("name", Operator::Gte, Value::String("aa".into()))
            .where_filter("name", Operator::Lte, Value::String("c".into()))
    });
    same_order(&db, "a-c-order", &["name"], |c| {
        Query::new(c)
            .where_filter("name", Operator::Gte, Value::String("a".into()))
            .where_filter("name", Operator::Lte, Value::String("c".into()))
            .order_by("name", true)
    });

    let _ = std::fs::remove_dir_all(&dir);
}

/// The persisted snapshot must still load: the fix changes the ORDER of the
/// entries inside the snapshot, not the bytes.
#[test]
fn the_composite_snapshot_survives_a_reopen() {
    let dir = temp_dir("reopen");
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    {
        let db = Hako::open(&dir, cfg.clone()).expect("open");
        let mut docs = Vec::new();
        for i in 0..12 {
            let mut doc = HakoDoc::default();
            doc.insert("cat", Value::String(format!("c{}", i % 2)));
            // The names have different lengths: the length-first encoding
            // would put "n0".."n9" before "n10".."n11".
            doc.insert("name", Value::String(format!("n{i}")));
            docs.push((format!("d{i:02}"), doc));
        }
        seed(&db, &docs);
        db.create_composite_index(
            "idx",
            vec![
                ("cat".to_string(), SortDirection::Asc),
                ("name".to_string(), SortDirection::Asc),
            ],
        )
        .expect("composite");
        ready(&db);
        db.export_index_snapshot().expect("snapshot");
    }
    {
        // The reopen restores the composite from the snapshot (the WAL tails
        // match), so the restored tree must still answer in the value order.
        let db = Hako::open(&dir, cfg).expect("reopen");
        ready(&db);
        let rows = ids(
            &db,
            Query::new("idx").order_by("cat", true).order_by("name", true),
        );
        // The (cat, name) order: the names are "n0".."n11", so the value
        // order is n0, n10, n2, ... (not the doc-id order).
        let mut expected: Vec<(String, String, String)> = (0..12)
            .map(|i| (format!("c{}", i % 2), format!("n{i}"), format!("d{i:02}")))
            .collect();
        expected.sort();
        let expected: Vec<String> = expected.into_iter().map(|(_, _, id)| id).collect();
        assert_eq!(
            rows, expected,
            "the restored composite must answer in the value order"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A range that cannot match must answer the empty set, not panic: the
/// bounds reach the map as `start > end`, which the BTreeMap rejects.
#[test]
fn an_impossible_range_answers_nothing() {
    let dir = temp_dir("impossible");
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");

    let mut docs = Vec::new();
    for i in 0..ROWS {
        let mut doc = HakoDoc::default();
        doc.insert("score", Value::Int(i as i64 - 100));
        doc.insert("cat", Value::String(format!("c{}", i % 3)));
        docs.push((format!("d{i:03}"), doc));
    }
    seed(&db, &docs);
    db.create_composite_index(
        "idx",
        vec![
            ("score".to_string(), SortDirection::Asc),
            ("cat".to_string(), SortDirection::Asc),
        ],
    )
    .expect("composite");
    ready(&db);

    // the bounds cannot match: the start is above the end
    same_set(&db, "inverted", |c| {
        Query::new(c)
            .where_filter("score", Operator::Gte, Value::Int(10))
            .where_filter("score", Operator::Lte, Value::Int(-10))
    });

    let _ = std::fs::remove_dir_all(&dir);
}

/// The same for the numeric types: the two's-complement bytes and the raw
/// IEEE bits put the negatives after the positives.
#[test]
fn the_numbers_sort_by_value() {
    let dir = temp_dir("numbers");
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");

    let mut docs = Vec::new();
    for i in 0..ROWS {
        let mut doc = HakoDoc::default();
        doc.insert("score", Value::Int(i as i64 - 100));
        doc.insert("cat", Value::String(format!("c{}", i % 2)));
        docs.push((format!("d{i:03}"), doc));
    }
    seed(&db, &docs);
    db.create_composite_index(
        "idx",
        vec![
            ("score".to_string(), SortDirection::Asc),
            ("cat".to_string(), SortDirection::Asc),
        ],
    )
    .expect("composite");
    ready(&db);

    same_order(&db, "int-asc", &["score"], |c| Query::new(c).order_by("score", true));
    same_order(&db, "int-desc", &["score"], |c| Query::new(c).order_by("score", false));
    same_set(&db, "int-range", |c| {
        Query::new(c)
            .where_filter("score", Operator::Gte, Value::Int(-5))
            .where_filter("score", Operator::Lte, Value::Int(5))
    });

    let _ = std::fs::remove_dir_all(&dir);
}

//! Regression (issue #438): an update must not leave a **stale posting**
//! in the index.
//!
//! The index-only aggregation counts the secondary index's posting list
//! without reading the documents, and a posting can be stale: an update
//! that changes a document's indexed field inserted the new posting but
//! left the old one. So `COUNT(*)` with an `Eq` filter counted a
//! document that no longer carries the value (and the composite covering
//! lane summed a stale row).

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::index::composite::definition::SortDirection;
use hakodb::query::filter::Operator;
use hakodb::query::query::{AggregateOp, Query};
use std::time::Duration;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-stale-{}-{}-{}",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&p);
    p
}

fn open(path: &std::path::Path) -> Hako {
    Hako::open(
        path,
        HakoConfig {
            durability_mode: DurabilityMode::Manual,
            ..Default::default()
        },
    )
    .expect("open")
}

fn settle(db: &Hako) {
    assert!(db.await_quiescent(Duration::from_secs(30)), "quiescence");
}

fn doc_with(name: &str, score: i64) -> HakoDoc {
    let mut doc = HakoDoc::default();
    doc.insert("name", Value::String(name.to_string()));
    doc.insert("score", Value::Int(score));
    doc
}

fn count(db: &Hako, field: &str, value: Value) -> f64 {
    let mut q = Query::new("records").where_filter(field, Operator::Eq, value);
    q.aggregations = vec![AggregateOp::Count];
    db.execute_aggregation(q).expect("count")["count"]
}

fn sum(db: &Hako, field: &str, target: &str, value: Value) -> f64 {
    let mut q = Query::new("records").where_filter(field, Operator::Eq, value);
    q.aggregations = vec![AggregateOp::Sum(target.to_string())];
    let res = db.execute_aggregation(q).expect("sum");
    // An empty match set carries no aggregate key at all (both the fast
    // and the slow path).
    res.get(&format!("sum_{target}")).copied().unwrap_or(0.0)
}

fn ids(db: &Hako, field: &str, op: Operator, value: Value) -> Vec<String> {
    let q = Query::new("records").where_filter(field, op, value);
    let mut out: Vec<String> = db
        .query(q)
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    out.sort();
    out
}

/// The patch path: the indexed field changes, the old posting must go.
/// The index-only count trusted the posting list, so it answered 1 for a
/// document that no longer carries the value.
#[test]
fn a_patched_field_leaves_no_stale_posting() {
    let d = dir("patch");
    let db = open(&d);
    db.put("records", "r2", &doc_with("mango", 5)).expect("put");
    db.create_index("records", "name").expect("index");
    settle(&db);

    db.patch(
        "records",
        "r2",
        vec![("name".into(), Value::String("apple".into()))],
    )
    .expect("patch");
    settle(&db);

    assert_eq!(
        count(&db, "name", Value::String("mango".into())),
        0.0,
        "the old posting must be gone: the count must not see the moved doc"
    );
    assert_eq!(
        count(&db, "name", Value::String("apple".into())),
        1.0,
        "the new posting must be there"
    );
    // The row path was always right - it re-checks the filter.
    assert!(ids(&db, "name", Operator::Eq, Value::String("mango".into())).is_empty());
    assert_eq!(
        ids(&db, "name", Operator::Eq, Value::String("apple".into())),
        vec!["r2"]
    );
}

/// The put path: an overwrite replaces the whole document, so the old
/// posting must go the same way.
#[test]
fn an_overwritten_field_leaves_no_stale_posting() {
    let d = dir("put");
    let db = open(&d);
    db.put("records", "r2", &doc_with("mango", 5)).expect("put");
    db.create_index("records", "name").expect("index");
    settle(&db);

    db.put("records", "r2", &doc_with("apple", 7)).expect("put");
    settle(&db);

    assert_eq!(
        count(&db, "name", Value::String("mango".into())),
        0.0,
        "the old posting must be gone"
    );
    assert_eq!(
        count(&db, "name", Value::String("apple".into())),
        1.0,
        "the new posting must be there"
    );
}

/// A doc written twice in one batch: the second put's previous state is
/// the first put's new state, so only the last posting survives.
#[test]
fn a_batch_double_put_leaves_one_posting() {
    let d = dir("batch");
    let db = open(&d);
    db.create_index("records", "name").expect("index");
    settle(&db);

    db.write_batch(vec![
        hakodb::engine::BatchMutation::Put {
            collection: "records".into(),
            doc_id: "r2".into(),
            doc: doc_with("mango", 5),
        },
        hakodb::engine::BatchMutation::Put {
            collection: "records".into(),
            doc_id: "r2".into(),
            doc: doc_with("apple", 7),
        },
    ])
    .expect("batch");
    settle(&db);

    assert_eq!(
        count(&db, "name", Value::String("mango".into())),
        0.0,
        "the first put's posting must be gone"
    );
    assert_eq!(
        count(&db, "name", Value::String("apple".into())),
        1.0,
        "the last put's posting must be there"
    );
}

/// The stale posting must not survive a reopen: the RAM index snapshot
/// carries the in-memory postings, so a stale one would come back.
#[test]
fn a_reopen_does_not_bring_the_old_posting_back() {
    let d = dir("reopen");
    {
        let db = open(&d);
        db.put("records", "r2", &doc_with("mango", 5)).expect("put");
        db.create_index("records", "name").expect("index");
        settle(&db);

        db.patch(
            "records",
            "r2",
            vec![("name".into(), Value::String("apple".into()))],
        )
        .expect("patch");
        settle(&db);
    } // the drop writes the RAM index snapshot

    let db = open(&d);
    settle(&db);

    assert_eq!(
        count(&db, "name", Value::String("mango".into())),
        0.0,
        "the stale posting must not come back with the snapshot"
    );
    assert_eq!(
        count(&db, "name", Value::String("apple".into())),
        1.0,
        "the new posting must be there"
    );
}

/// The composite index: the covering aggregation reads the values out of
/// the tree keys, so a stale key sums a row that moved away. (The
/// covering lane needs the filter field in a secondary index too - the
/// aggregation fast path is gated on it.)
#[test]
fn a_composite_index_drops_the_old_key() {
    let d = dir("composite");
    let db = open(&d);
    db.put("records", "r2", &doc_with("mango", 5)).expect("put");
    db.put("records", "r3", &doc_with("mango", 3)).expect("put");
    db.create_index("records", "name").expect("index");
    db.create_composite_index(
        "records",
        vec![
            ("name".to_string(), SortDirection::Asc),
            ("score".to_string(), SortDirection::Asc),
        ],
    )
    .expect("composite");
    settle(&db);

    db.patch(
        "records",
        "r2",
        vec![("name".into(), Value::String("apple".into()))],
    )
    .expect("patch");
    settle(&db);

    assert_eq!(
        sum(&db, "name", "score", Value::String("mango".into())),
        3.0,
        "the old composite key must be gone: only r3 stays under \"mango\""
    );
    assert_eq!(
        sum(&db, "name", "score", Value::String("apple".into())),
        5.0,
        "the new composite key must be there"
    );
    assert_eq!(
        count(&db, "name", Value::String("mango".into())),
        1.0,
        "the moved doc must not be counted under the old value"
    );
}

/// The FTS index: the inverted index is a posting list too - the old text
/// must lose the document.
#[test]
fn the_fts_index_drops_the_old_text() {
    let d = dir("fts");
    let db = open(&d);
    let mut doc = HakoDoc::default();
    doc.insert("text", Value::String("mango apple".into()));
    db.put("records", "r2", &doc).expect("put");
    db.create_fts_index("records", "text").expect("fts");
    settle(&db);

    let mut doc = HakoDoc::default();
    doc.insert("text", Value::String("banana".into()));
    db.put("records", "r2", &doc).expect("put");
    settle(&db);

    assert!(
        ids(&db, "text", Operator::Match, Value::String("mango".into())).is_empty(),
        "the old text must not match"
    );
    assert_eq!(
        ids(&db, "text", Operator::Match, Value::String("banana".into())),
        vec!["r2"],
        "the new text must match"
    );
}

/// #444: the create-time backfill must index the CURRENT state of a
/// document.
///
/// The backfill reads the documents through a pointer snapshot, so a write
/// that lands while it runs leaves the snapshot pointing at the document's
/// PREVIOUS bytes. The backfill then inserts the OLD composite key - and
/// that key outlives the write (the worker's op ran before it), so the
/// query answers with a row that moved away.
#[test]
fn a_backfill_does_not_index_a_stale_state() {
    let d = dir("backfill-race");
    let db = open(&d);
    // The seed: many docs, so the backfill is still running when the write
    // lands.
    let mut batch = Vec::new();
    for i in 0..4000 {
        batch.push(hakodb::engine::BatchMutation::Put {
            collection: "records".into(),
            doc_id: format!("d{:05}", i),
            doc: doc_with("mango", i as i64),
        });
    }
    db.write_batch(batch).expect("batch");
    settle(&db);

    // The composite index: the backfill starts (async).
    db.create_composite_index(
        "records",
        vec![
            ("name".to_string(), SortDirection::Asc),
            ("score".to_string(), SortDirection::Asc),
        ],
    )
    .expect("composite");

    // A write lands while the backfill is still running: the doc moves from
    // "mango" to "apple".
    db.patch(
        "records",
        "d03999",
        vec![("name".into(), Value::String("apple".into()))],
    )
    .expect("patch");

    settle(&db);

    let mango = ids(&db, "name", Operator::Eq, Value::String("mango".into()));
    assert_eq!(mango.len(), 3999, "the moved doc must not answer twice");
    assert!(
        !mango.iter().any(|id| id == "d03999"),
        "the stale key must not return the row that moved away"
    );
    assert_eq!(
        ids(&db, "name", Operator::Eq, Value::String("apple".into())),
        vec!["d03999"],
        "the row must be found under its current value"
    );
}

/// #459: the **secondary** index's create-time backfill must index the
/// CURRENT state of a document - the same race as the composite one
/// (#444), in the single-index path.
///
/// The backfill reads the documents through a pointer snapshot, so a write
/// that lands while it runs leaves the snapshot pointing at the document's
/// PREVIOUS bytes. The backfill then inserts the OLD posting - and that
/// posting outlives the write (the worker's op ran before it), so the
/// query answers with a row that moved away.
#[test]
fn a_secondary_backfill_does_not_index_a_stale_state() {
    let d = dir("backfill-race-secondary");
    let db = open(&d);
    // The seed: many docs, so the backfill is still running when the write
    // lands.
    let mut batch = Vec::new();
    for i in 0..4000 {
        batch.push(hakodb::engine::BatchMutation::Put {
            collection: "records".into(),
            doc_id: format!("d{:05}", i),
            doc: doc_with("mango", i as i64),
        });
    }
    db.write_batch(batch).expect("batch");
    settle(&db);

    // The secondary index: the backfill starts (async).
    db.create_index("records", "name").expect("index");

    // A batch of writes lands while the backfill is still running: the docs
    // move from "mango" to "apple". One batch = one landing, and the docs
    // are spread over the backfill's processing order, so the backfill
    // reads at least one of them AFTER its write.
    let moved: Vec<String> = (0..50).map(|i| format!("d{:05}", i * 37)).collect();
    let mut batch = Vec::new();
    for id in &moved {
        batch.push(hakodb::engine::BatchMutation::Put {
            collection: "records".into(),
            doc_id: id.clone(),
            doc: doc_with("apple", 1),
        });
    }
    db.write_batch(batch).expect("batch");

    settle(&db);

    let mango = ids(&db, "name", Operator::Eq, Value::String("mango".into()));
    assert_eq!(
        mango.len(),
        3950,
        "the moved docs must not answer under the old value"
    );
    assert!(
        !mango.iter().any(|id| moved.contains(id)),
        "the stale posting must not return the row that moved away"
    );
    assert_eq!(
        count(&db, "name", Value::String("mango".into())),
        3950.0,
        "the index-only count must not count the moved docs"
    );
    let mut apple = ids(&db, "name", Operator::Eq, Value::String("apple".into()));
    apple.sort();
    let mut expected = moved.clone();
    expected.sort();
    assert_eq!(
        apple, expected,
        "the moved docs must be found under their current value"
    );
}

/// #461: the **lazy collection load** (`start_collection_load`) must index
/// the CURRENT state of a document - the same race as #444 and #459, in the
/// lazy-load path.
///
/// The load backfills the RAM indexes from a pointer snapshot, so a write
/// that lands while it runs leaves the snapshot pointing at the document's
/// PREVIOUS bytes. The backfill then inserts the OLD posting - and that
/// posting outlives the write (the worker's op ran before it), so the
/// query answers with a row that moved away.
#[test]
fn a_lazy_load_does_not_index_a_stale_state() {
    let d = dir("lazy-load-race");
    // Phase 1: the seed + the index (the collection is not lazy yet).
    {
        let db = open(&d);
        let mut batch = Vec::new();
        for i in 0..4000 {
            batch.push(hakodb::engine::BatchMutation::Put {
                collection: "records".into(),
                doc_id: format!("d{:05}", i),
                doc: doc_with("mango", i as i64),
            });
        }
        db.write_batch(batch).expect("batch");
        db.create_index("records", "name").expect("index");
        settle(&db);
    }

    // Phase 2: the collection is lazy, so the reopen leaves it unloaded and
    // the RAM indexes empty.
    let db = Hako::open(
        &d,
        HakoConfig {
            durability_mode: DurabilityMode::Manual,
            lazy_collections: vec!["records".to_string()],
            ..Default::default()
        },
    )
    .expect("open");
    assert!(db.is_lazy_unloaded("records"), "the collection must be lazy");
    assert!(db.start_collection_load("records").expect("start"));

    // A batch of writes lands while the load is still running: the docs
    // move from "mango" to "apple". The docs are spread over the load's
    // processing order, so the backfill reads at least one of them AFTER
    // its write.
    let moved: Vec<String> = (0..50).map(|i| format!("d{:05}", i * 37)).collect();
    let mut batch = Vec::new();
    for id in &moved {
        batch.push(hakodb::engine::BatchMutation::Put {
            collection: "records".into(),
            doc_id: id.clone(),
            doc: doc_with("apple", 1),
        });
    }
    db.write_batch(batch).expect("batch");

    settle(&db);

    let mango = ids(&db, "name", Operator::Eq, Value::String("mango".into()));
    assert_eq!(
        mango.len(),
        3950,
        "the moved docs must not answer under the old value"
    );
    assert!(
        !mango.iter().any(|id| moved.contains(id)),
        "the stale posting must not return the row that moved away"
    );
    assert_eq!(
        count(&db, "name", Value::String("mango".into())),
        3950.0,
        "the index-only count must not count the moved docs"
    );
    let mut apple = ids(&db, "name", Operator::Eq, Value::String("apple".into()));
    apple.sort();
    let mut expected = moved.clone();
    expected.sort();
    assert_eq!(
        apple, expected,
        "the moved docs must be found under their current value"
    );
}

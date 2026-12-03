//! #388: the covering read — a composite scan whose fields cover the
//! projection answers from the index bytes. It must return exactly what the
//! pointer path returns (values, field order, write timestamp), and it must
//! fall back to the document for anything the index cannot answer.

use hakodb::config::HakoConfig;
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako, IndexSchema};
use hakodb::query::executor::covering_read_runs;
use hakodb::query::query::Query;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;

const COLL: &str = "records";

/// The firing counter is process-wide — serialize the tests that read it.
fn serial() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-cover-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&p);
    p
}

fn doc(i: usize) -> HakoDoc {
    let mut d = HakoDoc::default();
    d.insert("key", Value::String(format!("k{i:05}")));
    d.insert("score", Value::Int((i % 100) as i64));
    d.insert("tenant", Value::String(format!("t{:02}", i % 30)));
    d.insert("name", Value::String(format!("name-{}", i % 25)));
    let mut profile = Vec::new();
    profile.push((std::sync::Arc::from("city"), Value::String(format!("c{}", i % 7))));
    d.insert("profile", Value::Map(profile));
    d
}

/// A collection whose composite index is `(key, score)` — the covering shape.
fn open(dir: &std::path::Path, n: usize) -> Hako {
    let db = Hako::open(
        dir,
        HakoConfig {
            background_maintenance: false,
            ..Default::default()
        },
    )
    .expect("open");
    let batch: Vec<_> = (0..n)
        .map(|i| BatchMutation::Put {
            collection: COLL.to_string(),
            doc_id: format!("k{i:05}"),
            doc: doc(i),
        })
        .collect();
    db.write_batch(batch).expect("seed");
    db.ensure_indexes(&IndexSchema {
        secondary: vec![(COLL.to_string(), "key".into())],
        composite: vec![(COLL.to_string(), vec!["key".into(), "score".into()])],
        fts: vec![],
        vector: vec![],
        tracked: vec![],
    })
    .expect("indexes");
    assert!(db.await_quiescent(Duration::from_secs(30)));
    db
}

fn query(db: &Hako, projection: Vec<String>, offset: Option<usize>) -> Vec<(String, HakoDoc)> {
    let mut q = Query::new(COLL).order_by("key", true).limit(50);
    if let Some(o) = offset {
        q = q.offset(o);
    }
    db.query(q.select_fields(projection)).expect("query")
}

#[test]
fn covering_read_matches_the_pointer_path() {
    let _guard = serial();
    let db = open(&dir("cover"), 2000);
    // The projection is covered by the composite → the index answers.
    let before = covering_read_runs();
    let covered = query(&db, vec!["key".into(), "score".into()], None);
    assert_eq!(covering_read_runs(), before + 1);
    // `tenant` is not in the composite → the pointer path answers.
    let before = covering_read_runs();
    let pointer = query(
        &db,
        vec!["key".into(), "score".into(), "tenant".into()],
        None,
    );
    assert_eq!(covering_read_runs(), before);
    assert_eq!(covered.len(), 50);
    assert_eq!(covered.len(), pointer.len());
    for ((id_a, doc_a), (id_b, doc_b)) in covered.iter().zip(pointer.iter()) {
        assert_eq!(id_a, id_b);
        assert_eq!(doc_a.get("key"), doc_b.get("key"));
        assert_eq!(doc_a.get("score"), doc_b.get("score"));
        // The write timestamp comes from the document, not the index.
        assert_eq!(doc_a._time, doc_b._time);
        // The field order is the document's (sorted) order.
        let names_a: Vec<&str> = doc_a.fields.iter().map(|(k, _)| k.as_ref()).collect();
        let names_b: Vec<&str> = doc_b.fields.iter().map(|(k, _)| k.as_ref()).collect();
        assert_eq!(names_a, vec!["key", "score"]);
        assert_eq!(names_b, vec!["key", "score", "tenant"]);
    }
}

#[test]
fn covering_read_keeps_the_offset() {
    let _guard = serial();
    let db = open(&dir("offset"), 2000);
    let covered = query(&db, vec!["key".into(), "score".into()], Some(500));
    let pointer = query(
        &db,
        vec!["key".into(), "score".into(), "tenant".into()],
        Some(500),
    );
    assert_eq!(covered.len(), 50);
    assert_eq!(covered.len(), pointer.len());
    for ((id_a, doc_a), (id_b, doc_b)) in covered.iter().zip(pointer.iter()) {
        assert_eq!(id_a, id_b);
        assert_eq!(doc_a.get("key"), doc_b.get("key"));
        assert_eq!(doc_a.get("score"), doc_b.get("score"));
    }
    // The offset skips live rows, not index entries.
    assert!(covered.first().unwrap().0.as_str() >= "k00500");
}

/// A value the composite key cannot carry losslessly (a Map) falls back to
/// the document — the row must still carry the full value.
#[test]
fn covering_read_falls_back_for_a_non_scalar_field() {
    let _guard = serial();
    let db = open(&dir("fallback"), 2000);
    let covered = query(&db, vec!["key".into(), "profile".into()], None);
    let pointer = query(
        &db,
        vec!["key".into(), "profile".into(), "tenant".into()],
        None,
    );
    assert_eq!(covered.len(), pointer.len());
    for ((id_a, doc_a), (id_b, doc_b)) in covered.iter().zip(pointer.iter()) {
        assert_eq!(id_a, id_b);
        assert_eq!(doc_a.get("profile"), doc_b.get("profile"));
    }
}

/// A deleted document must not answer from a stale index entry.
#[test]
fn covering_read_skips_a_deleted_document() {
    let _guard = serial();
    let db = open(&dir("deleted"), 2000);
    let before = query(&db, vec!["key".into(), "score".into()], None);
    assert_eq!(before.len(), 50);
    db.delete(COLL, &before[10].0).expect("delete");
    assert!(db.await_quiescent(Duration::from_secs(30)));
    let after = query(&db, vec!["key".into(), "score".into()], None);
    assert_eq!(after.len(), 50);
    assert!(!after.iter().any(|(id, _)| id == &before[10].0));
}

/// The cursor shape — a range predicate on the composite's leading field —
/// rides the composite when the composite covers the collection, and the
/// covering read answers the projection from the index bytes.
#[test]
fn cursor_shape_rides_the_covering_composite() {
    let _guard = serial();
    let db = open(&dir("cursor"), 2000);
    let mut q = Query::new(COLL)
        .where_filter(
            "key",
            hakodb::query::filter::Operator::Gt,
            Value::String("k00500".into()),
        )
        .order_by("key", true)
        .limit(50);
    let plan = db.explain(q.clone()).expect("explain");
    assert!(
        matches!(plan.scan, hakodb::query::plan::ScanType::CompositeIndexRange { .. }),
        "the cursor shape must ride the composite: {:?}",
        plan.scan
    );
    let before = covering_read_runs();
    let covered = db
        .query(q.clone().select_fields(vec!["key".into(), "score".into()]))
        .expect("query");
    assert_eq!(covering_read_runs(), before + 1);
    // The pointer path (a field the composite does not carry) must return
    // the same rows in the same order.
    let pointer = db
        .query(
            q.clone()
                .select_fields(vec!["key".into(), "score".into(), "tenant".into()]),
        )
        .expect("query");
    assert_eq!(covered.len(), pointer.len());
    for ((id_a, doc_a), (id_b, doc_b)) in covered.iter().zip(pointer.iter()) {
        assert_eq!(id_a, id_b);
        assert_eq!(doc_a.get("key"), doc_b.get("key"));
        assert_eq!(doc_a.get("score"), doc_b.get("score"));
        assert_eq!(doc_a._time, doc_b._time);
    }
    assert_eq!(covered.len(), 50);
    assert!(covered.first().unwrap().0.as_str() > "k00500");
}

/// The row set must not depend on the projection, and a document that
/// misses one of the composite's fields keeps the composite from claiming
/// the collection: the secondary index answers instead, so no row is lost.
#[test]
fn cursor_shape_keeps_the_rows_of_a_partial_document() {
    let _guard = serial();
    let db = open(&dir("partial"), 2000);
    // One document without `score` — the composite cannot carry it.
    let mut partial = HakoDoc::default();
    partial.insert("key", Value::String("k99999".into()));
    partial.insert("tenant", Value::String("t99".into()));
    db.put(COLL, "k99999", &partial).expect("put");
    assert!(db.await_quiescent(Duration::from_secs(30)));

    let mut q = Query::new(COLL)
        .where_filter(
            "key",
            hakodb::query::filter::Operator::Gt,
            Value::String("k00500".into()),
        )
        .order_by("key", true)
        .limit(2000);
    let plan = db.explain(q.clone()).expect("explain");
    assert!(
        matches!(
            plan.scan,
            hakodb::query::plan::ScanType::SecondaryIndexRange { .. }
        ),
        "an incomplete composite must not take the cursor shape: {:?}",
        plan.scan
    );
    let projected = db
        .query(q.clone().select_fields(vec!["key".into(), "score".into()]))
        .expect("query");
    let plain = db.query(q).expect("query");
    assert_eq!(projected.len(), plain.len());
    for ((id_a, doc_a), (id_b, doc_b)) in projected.iter().zip(plain.iter()) {
        assert_eq!(id_a, id_b);
        assert_eq!(doc_a.get("key"), doc_b.get("key"));
    }
    // The document without `score` is still in the result — the index did
    // not swallow it.
    assert!(
        plain.iter().any(|(id, _)| id == "k99999"),
        "the partial document must not be dropped"
    );
}

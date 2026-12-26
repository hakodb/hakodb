//! #388: the covering read — a composite scan whose fields cover the
//! projection answers from the index bytes. It must return exactly what the
//! pointer path returns (values, field order, write timestamp), and it must
//! fall back to the document for anything the index cannot answer.

use hakodb::config::HakoConfig;
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako, IndexSchema};
use hakodb::query::executor::executor::covering_read_runs;
use hakodb::query::filter::Operator;
use hakodb::query::plan::ScanType;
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
    let q = Query::new(COLL)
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

    let q = Query::new(COLL)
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

/// A collection whose composite index is `(key, profile.city)` — a dotted
/// index field.
fn open_dotted(dir: &std::path::Path, n: usize) -> Hako {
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
        secondary: vec![],
        composite: vec![(COLL.to_string(), vec!["key".into(), "profile.city".into()])],
        fts: vec![],
        vector: vec![],
        tracked: vec![],
    })
    .expect("indexes");
    assert!(db.await_quiescent(Duration::from_secs(30)));
    db
}

/// A dotted projection is a nested path: the pointer path decodes the whole
/// top-level field and the engine prunes it afterwards. The index holds the
/// flat nested value, not that shape — the covering read must not fire.
#[test]
fn dotted_projection_keeps_the_pointer_path() {
    let _guard = serial();
    // A composite that indexes the nested path — the index CAN carry the
    // value, but not in the shape the projection selects.
    let db = open_dotted(&dir("dotted"), 2000);
    let before = covering_read_runs();
    let rows = db
        .query(
            Query::new(COLL)
                .order_by("key", true)
                .limit(50)
                .select_fields(vec!["profile.city".into()]),
        )
        .expect("query");
    assert_eq!(
        covering_read_runs(),
        before,
        "a dotted projection must not ride the index bytes"
    );
    assert_eq!(rows.len(), 50);
    // The pruned shape: the top-level map with only the nested key.
    for (_, doc) in rows.iter() {
        match doc.get("profile") {
            Some(Value::Map(m)) => {
                assert_eq!(m.len(), 1, "only the projected sub-key survives");
                assert_eq!(m[0].0.as_ref(), "city");
            }
            other => panic!("the pruned map must be present: {other:?}"),
        }
    }
}

/// A range predicate whose value the composite and the secondary index do NOT
/// encode the same way (a Reference: a bare type tag in the composite, its
/// payload in the secondary index) must keep the secondary path — the two
/// bounds would select different rows.
#[test]
fn cursor_shape_with_a_non_scalar_filter_keeps_the_secondary_index() {
    let _guard = serial();
    let db = Hako::open(
        dir("nonscalar"),
        HakoConfig {
            background_maintenance: false,
            ..Default::default()
        },
    )
    .expect("open");
    let batch: Vec<_> = (0..500)
        .map(|i| {
            let mut d = HakoDoc::default();
            d.insert("key", Value::String(format!("k{i:05}")));
            d.insert(
                "ref",
                Value::Reference {
                    collection: "authors".into(),
                    doc_id: format!("a{i:05}"),
                },
            );
            BatchMutation::Put {
                collection: COLL.to_string(),
                doc_id: format!("k{i:05}"),
                doc: d,
            }
        })
        .collect();
    db.write_batch(batch).expect("seed");
    db.ensure_indexes(&IndexSchema {
        secondary: vec![(COLL.to_string(), "ref".into())],
        composite: vec![(COLL.to_string(), vec!["ref".into(), "key".into()])],
        fts: vec![],
        vector: vec![],
        tracked: vec![],
    })
    .expect("indexes");
    assert!(db.await_quiescent(Duration::from_secs(30)));

    let q = Query::new(COLL)
        .where_filter(
            "ref",
            hakodb::query::filter::Operator::Gt,
            Value::Reference {
                collection: "authors".into(),
                doc_id: "a00100".into(),
            },
        )
        .order_by("ref", true)
        .limit(50);
    let plan = db.explain(q.clone()).expect("explain");
    assert!(
        matches!(
            plan.scan,
            hakodb::query::plan::ScanType::SecondaryIndexRange { .. }
        ),
        "a non-scalar filter value must keep the secondary index: {:?}",
        plan.scan
    );
    let rows = db.query(q).expect("query");
    assert_eq!(rows.len(), 50);
}

/// A filter whose value has a numeric twin (an Int against a stored
/// String) is the DHP `passw` hole: the index's exact-key range is empty
/// while the semantic compare matches. The pointer path redoes an empty
/// result as a verified sweep — the covering read must not answer an
/// empty page of its own, or the projection would lose the row.
#[test]
fn cross_type_eq_keeps_the_pointer_path() {
    let _guard = serial();
    let db = Hako::open(
        dir("xtype"),
        HakoConfig {
            background_maintenance: false,
            ..Default::default()
        },
    )
    .expect("open");
    let batch: Vec<_> = (0..300)
        .map(|i| {
            let mut d = doc(i);
            if i == 7 {
                // A tenant that reads as the number 5 — the filter is Int(5).
                d = HakoDoc::default();
                d.insert("key", Value::String(format!("k{i:05}")));
                d.insert("tenant", Value::String("5".into()));
                d.insert("score", Value::Int(999));
                d.insert("name", Value::String("name-5".into()));
            }
            BatchMutation::Put {
                collection: COLL.to_string(),
                doc_id: format!("k{i:05}"),
                doc: d,
            }
        })
        .collect();
    db.write_batch(batch).expect("seed");
    db.ensure_indexes(&IndexSchema {
        secondary: vec![(COLL.to_string(), "tenant".into())],
        composite: vec![(COLL.to_string(), vec!["tenant".into(), "score".into()])],
        fts: vec![],
        vector: vec![],
        tracked: vec![],
    })
    .expect("indexes");
    assert!(db.await_quiescent(Duration::from_secs(30)));

    let q = Query::new(COLL)
        .where_filter("tenant", Operator::Eq, Value::Int(5))
        .where_filter("score", Operator::Gte, Value::Int(3))
        .order_by("score", true)
        .limit(50);
    let plain = db.query(q.clone()).expect("query");
    assert_eq!(plain.len(), 1, "the stored \"5\" must match the Int(5) filter");
    let before = covering_read_runs();
    let projected = db
        .query(q.select_fields(vec!["tenant".into(), "score".into()]))
        .expect("query");
    assert_eq!(
        covering_read_runs(),
        before + 1,
        "the covering read must have been the path under test"
    );
    assert_eq!(
        projected.len(),
        plain.len(),
        "the projection must not lose the cross-type row"
    );
    assert_eq!(projected[0].0, plain[0].0);
    assert_eq!(projected[0].1.get("score"), plain[0].1.get("score"));
}

/// The count guard (the composite holds every document) is a plan-time
/// fact, and the plan cache freezes the plan that used it. A write that
/// adds a document without the indexed field breaks the premise — a
/// cached plan would silently drop that document from the page.
#[test]
fn a_document_without_the_composite_field_drops_the_cached_plan() {
    let _guard = serial();
    let db = open(&dir("stale"), 200);
    let q = Query::new(COLL)
        .where_filter(
            "key",
            Operator::Gt,
            Value::String("k00000".into()),
        )
        .order_by("key", true)
        .limit(500);
    let plan = db.explain(q.clone()).expect("explain");
    assert!(
        matches!(plan.scan, ScanType::CompositeIndexRange { .. }),
        "the cursor shape must ride the composite: {:?}",
        plan.scan
    );
    // The plan is cached now.
    let before = db.query(q.clone()).expect("query");
    assert_eq!(before.len(), 199);

    // A document without `score` — the composite cannot carry it.
    let mut partial = HakoDoc::default();
    partial.insert("key", Value::String("k99999".into()));
    partial.insert("tenant", Value::String("t99".into()));
    db.put(COLL, "k99999", &partial).expect("put");
    assert!(db.await_quiescent(Duration::from_secs(30)));

    let plan = db.explain(q.clone()).expect("explain");
    assert!(
        matches!(plan.scan, ScanType::SecondaryIndexRange { .. }),
        "the stale composite plan must be dropped: {:?}",
        plan.scan
    );
    let after = db
        .query(q.select_fields(vec!["key".into(), "score".into()]))
        .expect("query");
    assert_eq!(after.len(), 200);
    assert!(
        after.iter().any(|(id, _)| id == "k99999"),
        "the partial document must not be dropped"
    );
}

/// The composite's byte order is the ENCODED order (a string is
/// length-first), not the value order of a multi-field sort. A two-field
/// ORDER BY keeps the secondary path, which sorts by value.
#[test]
fn a_multi_field_order_keeps_the_value_order() {
    let _guard = serial();
    let db = Hako::open(
        dir("multiorder"),
        HakoConfig {
            background_maintenance: false,
            ..Default::default()
        },
    )
    .expect("open");
    let names = [
        "b0", "b2", "b4", "b6", "b8", "b10", "a001", "a003", "a005", "a007", "a009", "a011",
    ];
    let batch: Vec<_> = names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let mut d = HakoDoc::default();
            d.insert("key", Value::Int(1));
            d.insert("name", Value::String((*name).into()));
            BatchMutation::Put {
                collection: COLL.to_string(),
                doc_id: format!("d{i:02}"),
                doc: d,
            }
        })
        .collect();
    db.write_batch(batch).expect("seed");
    db.ensure_indexes(&IndexSchema {
        secondary: vec![(COLL.to_string(), "key".into())],
        composite: vec![(COLL.to_string(), vec!["key".into(), "name".into()])],
        fts: vec![],
        vector: vec![],
        tracked: vec![],
    })
    .expect("indexes");
    assert!(db.await_quiescent(Duration::from_secs(30)));

    let q = Query::new(COLL)
        .where_filter("key", Operator::Gt, Value::Int(0))
        .order_by("key", true)
        .order_by("name", true);
    let plan = db.explain(q.clone()).expect("explain");
    assert!(
        matches!(plan.scan, ScanType::SecondaryIndexRange { .. }),
        "a multi-field ORDER BY must not ride the composite: {:?}",
        plan.scan
    );
    let before = covering_read_runs();
    let projected = db
        .query(q.clone().select_fields(vec!["key".into(), "name".into()]))
        .expect("query");
    assert_eq!(
        covering_read_runs(),
        before,
        "the covering read must not fire for a multi-field ORDER BY"
    );
    let plain = db.query(q).expect("query");
    let names_of = |rows: &[(String, HakoDoc)]| -> Vec<String> {
        rows.iter()
            .map(|(_, d)| match d.get("name") {
                Some(Value::String(s)) => s.clone(),
                other => panic!("the name must be present: {other:?}"),
            })
            .collect()
    };
    let mut want: Vec<String> = names.iter().map(|s| s.to_string()).collect();
    want.sort();
    assert_eq!(
        names_of(&plain),
        want,
        "a multi-field ORDER BY must keep the value order"
    );
    assert_eq!(names_of(&projected), want, "the projection must keep the order");
}

/// A plan without a row budget (a range filter, no ORDER BY) must not be
/// answered from the index: the walk would decode every row of the range
/// and throw all but `limit` away — the pointer path stops at the limit.
#[test]
fn the_covering_read_needs_a_row_budget() {
    let _guard = serial();
    let db = Hako::open(
        dir("budget"),
        HakoConfig {
            background_maintenance: false,
            ..Default::default()
        },
    )
    .expect("open");
    let batch: Vec<_> = (0..2000)
        .map(|i| {
            BatchMutation::Put {
                collection: COLL.to_string(),
                doc_id: format!("k{i:05}"),
                doc: doc(i),
            }
        })
        .collect();
    db.write_batch(batch).expect("seed");
    db.ensure_indexes(&IndexSchema {
        secondary: vec![(COLL.to_string(), "key".into())],
        composite: vec![(COLL.to_string(), vec!["score".into(), "key".into()])],
        fts: vec![],
        vector: vec![],
        tracked: vec![],
    })
    .expect("indexes");
    assert!(db.await_quiescent(Duration::from_secs(30)));

    let q = Query::new(COLL)
        .where_filter("score", Operator::Gte, Value::Int(0))
        .limit(10);
    let before = covering_read_runs();
    let rows = db
        .query(q.select_fields(vec!["key".into(), "score".into()]))
        .expect("query");
    assert_eq!(
        covering_read_runs(),
        before,
        "a plan without a row budget must not ride the index bytes"
    );
    assert_eq!(rows.len(), 10);
}

/// The index encodes ServerTimestamp as Null (the same fallback the
/// secondary index uses), so a Null in the key cannot tell the two apart —
/// that row comes from the document.
#[test]
fn a_server_timestamp_keeps_the_document_value() {
    let _guard = serial();
    let db = Hako::open(
        dir("server-ts"),
        HakoConfig {
            background_maintenance: false,
            ..Default::default()
        },
    )
    .expect("open");
    let batch: Vec<_> = (0..20)
        .map(|i| {
            let mut d = doc(i);
            if i == 3 {
                d.insert("score", Value::ServerTimestamp);
            }
            BatchMutation::Put {
                collection: COLL.to_string(),
                doc_id: format!("k{i:05}"),
                doc: d,
            }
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

    let q = Query::new(COLL).order_by("key", true).limit(20);
    let plain = db.query(q.clone()).expect("query");
    let projected = db
        .query(q.select_fields(vec!["key".into(), "score".into()]))
        .expect("query");
    assert_eq!(projected.len(), plain.len());
    for ((id_a, doc_a), (id_b, doc_b)) in projected.iter().zip(plain.iter()) {
        assert_eq!(id_a, id_b);
        assert_eq!(
            doc_a.get("score"),
            doc_b.get("score"),
            "the projected value must be the document's"
        );
    }
    assert_eq!(projected[3].1.get("score"), Some(&Value::ServerTimestamp));
}

/// #774: the projected lane (`query_projected`) also answers the covering
/// range from the index bytes, with the same rows, values and timestamps.
#[test]
fn projected_range_rides_the_covering_composite() {
    let _guard = serial();
    let db = open(&dir("proj-range"), 2000);
    let q = Query::new(COLL)
        .where_filter("key", Operator::Gt, Value::String("k00500".into()))
        .order_by("key", true)
        .limit(50);
    assert!(
        matches!(
            db.explain(q.clone()).expect("explain").scan,
            ScanType::CompositeIndexRange { .. }
        ),
        "the range shape must ride the composite"
    );
    let rep = db
        .explain_report(
            q.clone()
                .select_fields(vec!["key".into(), "score".into()]),
        )
        .expect("explain_report");
    assert!(rep.covering, "range projection must report covering: {rep}");

    let before = covering_read_runs();
    let fields = vec!["key".to_string(), "score".to_string()];
    let fast = db.query_projected(q.clone(), &fields).expect("projected");
    assert_eq!(covering_read_runs(), before + 1, "the covering read must fire");
    let slow = db
        .query_projected(q.clone(), &["key".into(), "score".into(), "tenant".into()])
        .expect("pointer");
    assert_eq!(fast.len(), 50);
    assert_eq!(fast.len(), slow.len());
    for ((id_a, fields_a), (id_b, fields_b)) in fast.iter().zip(slow.iter()) {
        assert_eq!(id_a, id_b);
        for field in &fields {
            assert_eq!(
                fields_a.iter().find(|(k, _)| k == field).map(|(_, v)| v),
                fields_b.iter().find(|(k, _)| k == field).map(|(_, v)| v),
                "field {field} must match the pointer path"
            );
        }
    }
    // The decoded lane still returns the same page with timestamps.
    let decoded = db
        .query(q.clone().select_fields(fields.clone()))
        .expect("decoded");
    assert_eq!(decoded.len(), fast.len());
    for (id_a, doc_a) in decoded.iter() {
        let row = fast.iter().find(|(id_b, _)| id_b == id_a).expect("same row");
        assert_eq!(doc_a.get("key"), row.1.iter().find(|(k, _)| k == "key").map(|(_, v)| v));
        assert_eq!(doc_a.get("score"), row.1.iter().find(|(k, _)| k == "score").map(|(_, v)| v));
    }
}

/// #774: a secondary range scan carries its indexed field in the key, so a
/// projection of that field (+ id) is answered without the document.
#[test]
fn secondary_range_covers_its_indexed_field() {
    let _guard = serial();
    // Only a secondary index on `key` - no composite competing for the walk.
    let db = Hako::open(
        dir("sec-range"),
        HakoConfig {
            background_maintenance: false,
            ..Default::default()
        },
    )
    .expect("open");
    let batch: Vec<_> = (0..500)
        .map(|i| BatchMutation::Put {
            collection: COLL.to_string(),
            doc_id: format!("k{i:05}"),
            doc: doc(i),
        })
        .collect();
    db.write_batch(batch).expect("seed");
    db.ensure_indexes(&IndexSchema {
        secondary: vec![(COLL.to_string(), "key".into())],
        composite: vec![],
        fts: vec![],
        vector: vec![],
        tracked: vec![],
    })
    .expect("indexes");
    assert!(db.await_quiescent(Duration::from_secs(30)));
    let q = Query::new(COLL)
        .where_filter("key", Operator::Gte, Value::String("k00100".into()))
        .order_by("key", true)
        .limit(25);
    let plan = db.explain(q.clone()).expect("explain");
    assert!(
        matches!(plan.scan, ScanType::SecondaryIndexRange { .. }),
        "expected the secondary range on key, got {:?}",
        plan.scan
    );
    let rep = db
        .explain_report(q.clone().select_fields(vec!["key".into()]))
        .expect("explain_report");
    assert!(rep.covering, "secondary range must report covering: {rep}");

    let before = covering_read_runs();
    let rows = db
        .query(q.clone().select_fields(vec!["key".into()]))
        .expect("query");
    assert_eq!(covering_read_runs(), before + 1, "the covering read must fire");
    assert_eq!(rows.len(), 25);
    let plain = db
        .query(q.clone().select_fields(vec!["key".into(), "tenant".into()]))
        .expect("pointer");
    assert_eq!(rows.len(), plain.len());
    for ((id_a, doc_a), (id_b, doc_b)) in rows.iter().zip(plain.iter()) {
        assert_eq!(id_a, id_b);
        assert_eq!(doc_a.get("key"), doc_b.get("key"));
        assert_eq!(doc_a._time, doc_b._time);
        assert!(doc_a.get("key").is_some());
    }
    // A projection outside the secondary key keeps the pointer path.
    let before = covering_read_runs();
    let _ = db
        .query(q.select_fields(vec!["score".into()]))
        .expect("non-covering");
    assert_eq!(covering_read_runs(), before, "outside the key stays on the pointer path");
}

/// #774: a deleted document must not answer from the covering range either.
#[test]
fn projected_range_skips_deleted_rows() {
    let _guard = serial();
    let db = open(&dir("proj-deleted"), 500);
    let q = Query::new(COLL)
        .order_by("key", true)
        .limit(25);
    let before = db
        .query_projected(q.clone(), &["key".into(), "score".into()])
        .expect("first");
    assert_eq!(before.len(), 25);
    let deleted = before[3].0.clone();
    db.delete(COLL, &deleted).expect("delete");
    assert!(db.await_quiescent(Duration::from_secs(30)));
    let after = db
        .query_projected(q, &["key".into(), "score".into()])
        .expect("after");
    assert_eq!(after.len(), 25);
    assert!(!after.iter().any(|(id, _)| id == &deleted));
}

/// #774: the plain `offset` shape on a composite range is answered from the
/// key bytes with the offset skipped before the page is materialized.
#[test]
fn range_offset_reading_is_covered() {
    let _guard = serial();
    let db = open(&dir("range-offset"), 1000);
    let q = Query::new(COLL)
        .order_by("key", true)
        .limit(10)
        .offset(200);
    let before = covering_read_runs();
    let rows = db
        .query(q.clone().select_fields(vec!["key".into(), "score".into()]))
        .expect("query");
    assert_eq!(covering_read_runs(), before + 1, "the covering read must fire");
    assert_eq!(rows.len(), 10);
    let full = db
        .query(q.select_fields(vec!["key".into(), "score".into(), "tenant".into()]))
        .expect("pointer");
    assert_eq!(
        rows.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(),
        full.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>()
    );
}

/// #786: an OFFSET window over a single-field secondary index with one
/// additional projected scalar field rides the index key + dense row column.
#[test]
fn secondary_offset_window_covers_second_projected_field() {
    let _guard = serial();
    let db = secondary_only(&dir("sec-offset"), 500);
    let q = Query::new(COLL)
        .order_by("key", true)
        .limit(10)
        .offset(25);
    let plan = db.explain(q.clone()).expect("explain");
    assert!(
        matches!(plan.scan, ScanType::SecondaryIndexRange { .. }),
        "expected the secondary range on key, got {:?}",
        plan.scan
    );
    let rep = db
        .explain_report(q.clone().select_fields(vec!["key".into(), "score".into()]))
        .expect("explain_report");
    assert!(rep.covering, "the OFFSET window must report covering: {rep}");
    let before = covering_read_runs();
    let rows = db
        .query(q.clone().select_fields(vec!["key".into(), "score".into()]))
        .expect("query");
    assert_eq!(covering_read_runs(), before + 1, "the covering read must fire");
    assert_eq!(rows.len(), 10);
    let plain = db
        .query(q.clone().select_fields(vec!["key".into(), "score".into(), "tenant".into()]))
        .expect("pointer");
    assert_eq!(rows.len(), plain.len());
    for ((id_a, doc_a), (id_b, doc_b)) in rows.iter().zip(plain.iter()) {
        assert_eq!(id_a, id_b);
        assert_eq!(doc_a.get("key"), doc_b.get("key"));
        assert_eq!(doc_a.get("score"), doc_b.get("score"));
        assert_eq!(doc_a._time, doc_b._time);
        let names: Vec<&str> = doc_a.fields.iter().map(|(k, _)| k.as_ref()).collect();
        assert_eq!(names, vec!["key", "score"]);
    }
    assert_eq!(rows.first().map(|(id, _)| id.as_str()), Some("k00025"));

    // The projected lane answers the same OFFSET window from the same cover.
    let before = covering_read_runs();
    let projected = db
        .query_projected(q, &["key".into(), "score".into()])
        .expect("projected");
    assert_eq!(covering_read_runs(), before + 1, "the projected lane must cover");
    assert_eq!(
        projected.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(),
        rows.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>()
    );
    assert_eq!(
        projected[0].1.iter().find(|(k, _)| k == "score").map(|(_, v)| v),
        rows[0].1.get("score")
    );

    // Range bound + OFFSET window on the scan field.
    let q = Query::new(COLL)
        .where_filter("key", Operator::Gte, Value::String("k00100".into()))
        .order_by("key", true)
        .limit(10)
        .offset(7);
    let before = covering_read_runs();
    let rows = db
        .query(q.clone().select_fields(vec!["key".into(), "score".into()]))
        .expect("query");
    assert_eq!(covering_read_runs(), before + 1, "range + offset must cover");
    let plain = db
        .query(q.select_fields(vec!["key".into(), "score".into(), "tenant".into()]))
        .expect("pointer");
    assert_eq!(rows.len(), plain.len());
    for ((id_a, doc_a), (id_b, doc_b)) in rows.iter().zip(plain.iter()) {
        assert_eq!(id_a, id_b);
        assert_eq!(doc_a.get("key"), doc_b.get("key"));
        assert_eq!(doc_a.get("score"), doc_b.get("score"));
    }
    assert_eq!(rows.first().map(|(id, _)| id.as_str()), Some("k00107"));

    // A write between two queries invalidates the row's cached column entry.
    let mut updated = doc(26);
    updated.insert("score", Value::Int(777));
    db.put(COLL, "k00026", &updated).expect("put");
    assert!(db.await_quiescent(Duration::from_secs(30)));
    let q = Query::new(COLL)
        .order_by("key", true)
        .limit(10)
        .offset(25);
    let rows = db
        .query(q.select_fields(vec!["key".into(), "score".into()]))
        .expect("query");
    let row = rows.iter().find(|(id, _)| id == "k00026").expect("updated row");
    assert_eq!(row.1.get("score"), Some(&Value::Int(777)));
}

/// #786: a deleted row before or inside the OFFSET window never answers the
/// page and the page matches the pointer path; a missing/unsupported second
/// field falls back per row to the document path without losing shape.
#[test]
fn secondary_offset_falls_back_and_skips_deleted_rows() {
    let _guard = serial();
    let db = secondary_only(&dir("sec-offset-deleted"), 400);
    // Delete one row before the window and one inside it.
    db.delete(COLL, "k00010").expect("delete before");
    db.delete(COLL, "k00032").expect("delete inside");
    let before = db
        .query(
            Query::new(COLL)
                .order_by("key", true)
                .select_fields(vec!["key".into(), "score".into()]),
        )
        .expect("before-delete");
    assert!(
        !before.iter().any(|(id, _)| id == "k00010" || id == "k00032"),
        "deleted rows must not answer the covering range"
    );
    assert!(db.await_quiescent(Duration::from_secs(30)));
    let q = Query::new(COLL)
        .order_by("key", true)
        .limit(10)
        .offset(25);
    let rows = db
        .query(q.clone().select_fields(vec!["key".into(), "score".into()]))
        .expect("query");
    let plain = db
        .query(q.select_fields(vec!["key".into(), "score".into(), "tenant".into()]))
        .expect("pointer");
    assert_eq!(
        rows.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(),
        plain.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>()
    );
    assert!(!rows.iter().any(|(id, _)| id == "k00010" || id == "k00032"));

    // Unsupported second field (a Map) and a row missing the field: the
    // covering read falls back per row and keeps the pointer-path shape.
    let db2 = Hako::open(
        dir("sec-offset-fallback"),
        HakoConfig {
            background_maintenance: false,
            ..Default::default()
        },
    )
    .expect("open");
    let mut batch = Vec::new();
    for i in 0..60 {
        let mut d = doc(i);
        if i == 30 {
            d.insert("score", Value::Map(vec![(std::sync::Arc::from("k"), Value::Int(1))]));
        }
        if i == 31 {
            let mut only_key = HakoDoc::default();
            only_key.insert("key", Value::String(format!("k{i:05}")));
            d = only_key;
        }
        batch.push(BatchMutation::Put {
            collection: COLL.to_string(),
            doc_id: format!("k{i:05}"),
            doc: d,
        });
    }
    db2.write_batch(batch).expect("seed");
    db2.ensure_indexes(&IndexSchema {
        secondary: vec![(COLL.to_string(), "key".into())],
        composite: vec![],
        fts: vec![],
        vector: vec![],
        tracked: vec![],
    })
    .expect("indexes");
    assert!(db2.await_quiescent(Duration::from_secs(30)));
    let q = Query::new(COLL)
        .order_by("key", true)
        .limit(10)
        .offset(25);
    let before = covering_read_runs();
    let rows = db2
        .query(q.clone().select_fields(vec!["key".into(), "score".into()]))
        .expect("query");
    assert_eq!(covering_read_runs(), before + 1, "the covering read must fire");
    let plain = db2
        .query(q.select_fields(vec!["key".into(), "score".into(), "tenant".into()]))
        .expect("pointer");
    for ((id_a, doc_a), (id_b, doc_b)) in rows.iter().zip(plain.iter()) {
        assert_eq!(id_a, id_b);
        assert_eq!(doc_a.get("key"), doc_b.get("key"));
        assert_eq!(doc_a.get("score"), doc_b.get("score"));
        assert_eq!(doc_a._time, doc_b._time);
    }
    // A Map in the second field survives the fallback; a missing field
    // stays absent.
    let map_row = rows.iter().find(|(id, _)| id == "k00030").expect("map row");
    assert!(matches!(map_row.1.get("score"), Some(Value::Map(_))));
    let missing_row = rows.iter().find(|(id, _)| id == "k00031").expect("missing row");
    assert_eq!(missing_row.1.get("score"), None);
}

/// #785: a keyset cursor window over a single-field index with one extra
/// scalar projection rides the index key + dense row column.
#[test]
fn secondary_cursor_window_covers_second_projected_field() {
    let _guard = serial();
    let db = secondary_only(&dir("sec-cursor"), 500);
    let mut q = Query::new(COLL).order_by("key", true).limit(10);
    q.start_after = Some(vec![Value::String("k00099".into())]);
    let plan = db.explain(q.clone()).expect("explain");
    assert!(
        matches!(plan.scan, ScanType::SecondaryIndexRange { .. }),
        "the cursor window must ride the secondary range: {:?}",
        plan.scan
    );
    let rep = db
        .explain_report(q.clone().select_fields(vec!["key".into(), "score".into()]))
        .expect("explain_report");
    assert!(rep.covering, "cursor window must report covering: {rep}");
    let before = covering_read_runs();
    let rows = db
        .query(q.clone().select_fields(vec!["key".into(), "score".into()]))
        .expect("query");
    assert_eq!(covering_read_runs(), before + 1, "the covering read must fire");
    assert_eq!(rows.len(), 10);
    assert_eq!(
        rows.first().map(|(id, _)| id.as_str()),
        Some("k00100"),
        "start_after is exclusive"
    );
    let plain = db
        .query(q.clone().select_fields(vec!["key".into(), "score".into(), "tenant".into()]))
        .expect("pointer");
    assert_eq!(rows.len(), plain.len());
    for ((id_a, doc_a), (id_b, doc_b)) in rows.iter().zip(plain.iter()) {
        assert_eq!(id_a, id_b);
        assert_eq!(doc_a.get("key"), doc_b.get("key"));
        assert_eq!(doc_a.get("score"), doc_b.get("score"));
        assert_eq!(doc_a._time, doc_b._time);
        let names: Vec<&str> = doc_a.fields.iter().map(|(k, _)| k.as_ref()).collect();
        assert_eq!(names, vec!["key", "score"]);
    }

    // The projected lane answers the same cursor window from the same cover.
    let before = covering_read_runs();
    let projected = db
        .query_projected(q.clone(), &["key".into(), "score".into()])
        .expect("projected");
    assert_eq!(covering_read_runs(), before + 1, "the projected lane must cover");
    assert_eq!(
        projected.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(),
        rows.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>()
    );

    // Cursor bound + OFFSET: the offset cuts over the bounded window.
    let mut q = Query::new(COLL).order_by("key", true).limit(5).offset(3);
    q.start_after = Some(vec![Value::String("k00200".into())]);
    let rows = db
        .query(q.clone().select_fields(vec!["key".into(), "score".into()]))
        .expect("query");
    let plain = db
        .query(q.select_fields(vec!["key".into(), "score".into(), "tenant".into()]))
        .expect("pointer");
    assert_eq!(
        rows.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(),
        plain.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>()
    );
    assert_eq!(rows.first().map(|(id, _)| id.as_str()), Some("k00204"));

    // A deleted row inside the window never answers and the page matches.
    db.delete(COLL, "k00103").expect("delete");
    assert!(db.await_quiescent(Duration::from_secs(30)));
    let mut q = Query::new(COLL).order_by("key", true).limit(10);
    q.start_after = Some(vec![Value::String("k00099".into())]);
    let rows = db
        .query(q.clone().select_fields(vec!["key".into(), "score".into()]))
        .expect("query");
    let plain = db
        .query(q.select_fields(vec!["key".into(), "score".into(), "tenant".into()]))
        .expect("pointer");
    assert_eq!(rows.len(), 10);
    assert!(!rows.iter().any(|(id, _)| id == "k00103"));
    assert_eq!(
        rows.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(),
        plain.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>()
    );

    // A write between queries invalidates the cached column value.
    let mut updated = doc(104);
    updated.insert("score", Value::Int(777));
    db.put(COLL, "k00104", &updated).expect("put");
    assert!(db.await_quiescent(Duration::from_secs(30)));
    let mut q = Query::new(COLL).order_by("key", true).limit(10);
    q.start_after = Some(vec![Value::String("k00099".into())]);
    let rows = db
        .query(q.select_fields(vec!["key".into(), "score".into()]))
        .expect("query");
    let row = rows.iter().find(|(id, _)| id == "k00104").expect("updated row");
    assert_eq!(row.1.get("score"), Some(&Value::Int(777)));
}

/// #785: descending keyset cursor window keeps the value order and rows.
#[test]
fn secondary_cursor_window_descending_covers_second_projected_field() {
    let _guard = serial();
    let db = secondary_only(&dir("sec-cursor-desc"), 300);
    let mut q = Query::new(COLL).order_by("key", false).limit(10);
    q.end_before = Some(vec![Value::String("k00200".into())]);
    let plan = db.explain(q.clone()).expect("explain");
    assert!(
        matches!(plan.scan, ScanType::SecondaryIndexRange { .. }),
        "the descending cursor must ride the secondary range: {:?}",
        plan.scan
    );
    let before = covering_read_runs();
    let rows = db
        .query(q.clone().select_fields(vec!["key".into(), "score".into()]))
        .expect("query");
    assert_eq!(covering_read_runs(), before + 1, "the covering read must fire");
    let plain = db
        .query(q.select_fields(vec!["key".into(), "score".into(), "tenant".into()]))
        .expect("pointer");
    assert_eq!(rows.len(), 10);
    assert_eq!(
        rows.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(),
        plain.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>()
    );
    assert!(rows.first().unwrap().0.as_str() > "k00200");
    assert!(
        rows.windows(2).all(|w| w[0].0 > w[1].0),
        "descending order must be preserved"
    );
}

/// #785: the keyset cursor shape as the harness sends it - a one-sided
/// `field > anchor` range filter, ORDER BY field, LIMIT, projection
/// `field` + one extra scalar - rides the secondary index and the covering
/// read answers from the key bytes + dense row column.
#[test]
fn secondary_gt_cursor_window_covers_second_projected_field() {
    let _guard = serial();
    let db = secondary_only(&dir("sec-gt-cursor"), 500);
    let q = Query::new(COLL)
        .where_filter("key", Operator::Gt, Value::String("k00099".into()))
        .order_by("key", true)
        .limit(10);
    let plan = db.explain(q.clone()).expect("explain");
    assert!(
        matches!(plan.scan, ScanType::SecondaryIndexRange { .. }),
        "the keyset cursor window must ride the secondary range: {:?}",
        plan.scan
    );
    let before = covering_read_runs();
    let rows = db
        .query(q.clone().select_fields(vec!["key".into(), "score".into()]))
        .expect("query");
    assert_eq!(covering_read_runs(), before + 1, "the covering read must fire");
    assert_eq!(rows.len(), 10);
    assert_eq!(rows.first().map(|(id, _)| id.as_str()), Some("k00100"));
    let plain = db
        .query(q.clone().select_fields(vec!["key".into(), "score".into(), "tenant".into()]))
        .expect("pointer");
    assert_eq!(
        rows.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(),
        plain.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>()
    );
    for ((id_a, doc_a), (id_b, doc_b)) in rows.iter().zip(plain.iter()) {
        assert_eq!(id_a, id_b);
        assert_eq!(doc_a.get("key"), doc_b.get("key"));
        assert_eq!(doc_a.get("score"), doc_b.get("score"));
        assert_eq!(doc_a._time, doc_b._time);
    }
    // The next page continues from the last key, never repeating it.
    let anchor = rows.last().unwrap().0.clone();
    let q2 = Query::new(COLL)
        .where_filter("key", Operator::Gt, Value::String(anchor.clone()))
        .order_by("key", true)
        .limit(10);
    let next = db
        .query(q2.select_fields(vec!["key".into(), "score".into()]))
        .expect("next page");
    assert_eq!(next.len(), 10);
    assert!(next.first().unwrap().0.as_str() > anchor.as_str());
    assert!(next.iter().all(|(id, _)| !rows.iter().any(|(seen, _)| seen == id)));
}

/// #786/#785: dotted / `_time` projections and unclaimed cursor shapes stay
/// on existing paths (fail closed).
#[test]
fn secondary_offset_extra_field_fails_closed_outside_scope() {
    let _guard = serial();
    let db = secondary_only(&dir("sec-offset-failclosed"), 200);
    // Three projected names (two extra fields) fail closed too.
    let q = Query::new(COLL)
        .order_by("key", true)
        .limit(5)
        .offset(3)
        .select_fields(vec!["key".into(), "score".into(), "name".into()]);
    let before = covering_read_runs();
    let _ = db.query(q).expect("query");
    assert_eq!(covering_read_runs(), before, "more than one extra field must fail closed");
    // A field that is not the scan field plus one extra (e.g. projection
    // only of two non-scan fields) stays on the pointer path.
    let q = Query::new(COLL)
        .order_by("key", true)
        .limit(5)
        .offset(3)
        .select_fields(vec!["score".into(), "name".into()]);
    let before = covering_read_runs();
    let _ = db.query(q).expect("query");
    assert_eq!(covering_read_runs(), before, "projection without the scan field must fail closed");
    // Dotted projection keeps the pointer path.
    let q = Query::new(COLL)
        .order_by("key", true)
        .limit(5)
        .offset(3)
        .select_fields(vec!["key".into(), "profile.city".into()]);
    let before = covering_read_runs();
    let _ = db.query(q).expect("query");
    assert_eq!(covering_read_runs(), before, "dotted projection must fail closed");
    // `_time` projection keeps the pointer path.
    let q = Query::new(COLL)
        .order_by("key", true)
        .limit(5)
        .offset(3)
        .select_fields(vec!["key".into(), "_time".into()]);
    let before = covering_read_runs();
    let _ = db.query(q).expect("query");
    assert_eq!(covering_read_runs(), before, "_time projection must fail closed");
    // A two-sided range on the scan field is not the keyset window shape.
    let q = Query::new(COLL)
        .where_filter("key", Operator::Gte, Value::String("k00010".into()))
        .where_filter("key", Operator::Lte, Value::String("k00050".into()))
        .order_by("key", true)
        .limit(5)
        .select_fields(vec!["key".into(), "score".into()]);
    let before = covering_read_runs();
    let _ = db.query(q).expect("query");
    assert_eq!(covering_read_runs(), before, "a two-sided range must fail closed");
}

fn secondary_only(dir: &std::path::Path, n: usize) -> Hako {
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
        composite: vec![],
        fts: vec![],
        vector: vec![],
        tracked: vec![],
    })
    .expect("indexes");
    assert!(db.await_quiescent(Duration::from_secs(30)));
    db
}

/// #774: a real cursor window (`start_after`) on the covering composite is
/// answered from the key bytes through `query_projected` too.
#[test]
fn projected_cursor_window_rides_the_covering_composite() {
    let _guard = serial();
    let db = open(&dir("proj-cursor"), 2000);
    let mut q = Query::new(COLL)
        .order_by("key", true)
        .limit(10);
    q.start_after = Some(vec![Value::String("k00500".into())]);
    let plan = db.explain(q.clone()).expect("explain");
    assert!(
        matches!(plan.scan, ScanType::CompositeIndexRange { .. }),
        "the cursor window must ride the composite: {:?}",
        plan.scan
    );
    let before = covering_read_runs();
    let fast = db
        .query_projected(q.clone(), &["key".into(), "score".into()])
        .expect("projected");
    assert_eq!(covering_read_runs(), before + 1, "the covering read must fire");
    assert_eq!(fast.len(), 10);
    let slow = db
        .query_projected(q, &["key".into(), "score".into(), "tenant".into()])
        .expect("pointer");
    assert_eq!(
        fast.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(),
        slow.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(),
        "the cursor window must keep the same rows and order"
    );
    assert!(fast.first().is_some_and(|(id, _)| id.as_str() > "k00500"));
}

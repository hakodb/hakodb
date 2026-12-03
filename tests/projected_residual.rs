//! Equivalence for the fused residual-filter path used by projected pages.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-proj-residual-{}-{}-{}",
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
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(path, cfg).expect("open");
    let mut batch = Vec::new();
    for i in 0..4000usize {
        let mut doc = HakoDoc::default();
        doc.insert("key", Value::String(format!("{:010}", i)));
        doc.insert("name", Value::String(format!("name-{}", i % 25)));
        doc.insert("score", Value::Int(i as i64));
        batch.push(BatchMutation::Put {
            collection: "records".into(),
            doc_id: format!("r{i:04}"),
            doc,
        });
    }
    db.write_batch(batch).expect("seed");
    while !db.is_indexes_ready() {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));
    db
}

fn base(limit: usize, offset: usize) -> Query {
    Query::new("records")
        .where_filter("name", Operator::Eq, Value::String("name-7".into()))
        .limit(limit)
        .offset(offset)
}

fn reference(db: &Hako, q: &Query) -> Vec<(String, Option<Value>)> {
    db.query(q.clone())
        .expect("decoded")
        .into_iter()
        .map(|(id, doc)| (id, doc.get("key").cloned()))
        .collect()
}

fn projected(db: &Hako, q: &Query) -> Vec<(String, Option<Value>)> {
    db.query_projected(q.clone(), &["key".to_string()])
        .expect("projected")
        .into_iter()
        .map(|(id, fields)| {
            (
                id,
                fields.into_iter().find(|(key, _)| key == "key").map(|(_, value)| value),
            )
        })
        .collect()
}

#[test]
fn fused_projected_page_matches_decoded_reference() {
    let d = dir("fused");
    let db = open(&d);

    for (limit, offset) in [(1usize, 0usize), (10, 0), (100, 0), (10, 5), (50, 50)] {
        let q = base(limit, offset);
        assert_eq!(projected(&db, &q), reference(&db, &q), "limit={limit} offset={offset}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn projected_sidecar_invalidates_on_patch() {
    let d = dir("sidecar");
    let db = open(&d);
    db.create_index("records", "name").expect("index");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    let q = Query::new("records")
        .where_filter("name", Operator::Eq, Value::String("name-7".into()))
        .limit(10);

    let before = projected(&db, &q);
    assert!(!before.is_empty(), "sidecar seed query returned no rows");
    let target = before[0].0.clone();
    db.patch(
        "records",
        &target,
        vec![("key".into(), Value::String("patched".into()))],
    )
    .expect("patch");

    let after = projected(&db, &q);
    assert_eq!(
        after.iter().find(|(id, _)| id == &target).map(|(_, v)| v.clone()),
        Some(Some(Value::String("patched".into()))),
        "stale sidecar entry survived patch"
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn projected_offset_pages_match_decoded_with_key_index() {
    let d = dir("offset-push");
    let db = open(&d);
    db.create_index("records", "key").expect("key index");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    for page in 0..5usize {
        let mut q = Query::new("records");
        q.order_by.push(hakodb::query::order::OrderBy {
            field: "key".into(),
            ascending: true,
        });
        q.limit = Some(50);
        q.offset = Some(page * 50);

        let decoded: Vec<(String, Option<Value>, Option<Value>)> = db
            .query(q.clone())
            .expect("decoded")
            .into_iter()
            .map(|(id, doc)| (id, doc.get("key").cloned(), doc.get("score").cloned()))
            .collect();
        let projected: Vec<(String, Option<Value>, Option<Value>)> = db
            .query_projected(q, &["key".to_string(), "score".to_string()])
            .expect("projected")
            .into_iter()
            .map(|(id, fields)| {
                let key = fields.iter().find(|(k, _)| k == "key").map(|(_, v)| v.clone());
                let score = fields.iter().find(|(k, _)| k == "score").map(|(_, v)| v.clone());
                (id, key, score)
            })
            .collect();
        assert_eq!(projected, decoded, "page={page}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn projected_postfilter_range_page_matches_decoded() {
    let d = dir("postfilter");
    let db = open(&d);
    db.create_index("records", "key").expect("key index");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    let mut q = Query::new("records")
        .where_filter("name", Operator::Eq, Value::String("name-7".into()));
    q.order_by.push(hakodb::query::order::OrderBy {
        field: "key".into(),
        ascending: true,
    });
    q.limit = Some(100);

    let decoded: Vec<(String, Option<Value>, Option<Value>)> = db
        .query(q.clone())
        .expect("decoded")
        .into_iter()
        .map(|(id, doc)| (id, doc.get("key").cloned(), doc.get("score").cloned()))
        .collect();
    let projected: Vec<(String, Option<Value>, Option<Value>)> = db
        .query_projected(q, &["key".to_string(), "score".to_string()])
        .expect("projected")
        .into_iter()
        .map(|(id, fields)| {
            let key = fields.iter().find(|(k, _)| k == "key").map(|(_, v)| v.clone());
            let score = fields.iter().find(|(k, _)| k == "score").map(|(_, v)| v.clone());
            (id, key, score)
        })
        .collect();
    assert_eq!(projected, decoded, "post-filter range page must match decoded");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn declined_projected_shape_keeps_its_rows() {
    let d = dir("declined");
    let db = open(&d);
    let q = Query::new("records")
        .where_filter("name", Operator::Eq, Value::String("name-7".into()))
        .where_filter("score", Operator::Gte, Value::Int(1000))
        .limit(50);
    assert_eq!(projected(&db, &q), reference(&db, &q));
    let _ = std::fs::remove_dir_all(&d);
}

/// The residual predicate decides the row; the projection is decoded for the
/// winner only (and must still carry the nested path it asked for).
#[test]
fn residual_filter_decides_before_the_projection_is_decoded() {
    let d = dir("split");
    let db = open(&d);
    let mut doc = HakoDoc::default();
    doc.insert("key", Value::String("k1".into()));
    doc.insert("name", Value::String("name-split".into()));
    doc.insert("score", Value::Int(42));
    doc.insert(
        "profile",
        Value::Map(vec![
            (std::sync::Arc::from("city"), Value::String("c1".into())),
            (std::sync::Arc::from("zip"), Value::Int(7)),
        ]),
    );
    db.put("records", "r-split", &doc).expect("put");

    // Hits: the projection carries the nested path, pruned to it.
    let q = Query::new("records")
        .where_filter("name", Operator::Eq, Value::String("name-split".into()));
    let rows = db
        .query_projected(q, &["score".to_string(), "profile.city".to_string()])
        .expect("projected");
    assert_eq!(rows.len(), 1);
    let fields = &rows[0].1;
    assert_eq!(
        fields.iter().find(|(k, _)| k == "score").map(|(_, v)| v.clone()),
        Some(Value::Int(42))
    );
    let profile = fields
        .iter()
        .find(|(k, _)| k == "profile")
        .map(|(_, v)| v.clone())
        .expect("profile field");
    match profile {
        Value::Map(m) => {
            assert_eq!(m.len(), 1, "the nested prune must keep only the asked path");
            assert_eq!(m[0].0.as_ref(), "city");
            assert_eq!(m[0].1, Value::String("c1".into()));
        }
        other => panic!("expected a pruned map, got {other:?}"),
    }

    // Misses: the row is rejected even though it carries the projection.
    let q = Query::new("records")
        .where_filter("name", Operator::Eq, Value::String("name-miss".into()));
    let rows = db
        .query_projected(q, &["score".to_string()])
        .expect("projected");
    assert!(rows.is_empty(), "a non-matching row must not be projected");
    let _ = std::fs::remove_dir_all(&d);
}

/// Cross-type equality still hits in the projected path: the byte compare
/// sees another tag and falls back to the semantic comparator.
#[test]
fn projected_cross_type_eq_still_hits() {
    let d = dir("crosstype");
    let db = open(&d);
    let mut doc = HakoDoc::default();
    doc.insert("key", Value::String("k1".into()));
    doc.insert("pin", Value::Int(7062007));
    db.put("records", "r-x", &doc).expect("put");

    let q = Query::new("records").where_filter("pin", Operator::Eq, Value::String("7062007".into()));
    let rows = db
        .query_projected(q, &["key".to_string()])
        .expect("projected");
    assert_eq!(rows.len(), 1, "cross-type Eq must hit");
    let _ = std::fs::remove_dir_all(&d);
}

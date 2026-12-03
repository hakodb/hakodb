//! Legacy field-id stores must answer every query shape the name-based path
//! answers, byte-for-byte identical to the v5 store.
//!
//! The layout (v6/v7/v8) is no longer written — this test lives inside the
//! crate because only the test build can produce those bytes (`HakoConfig:
//! doc_format_v6` writes them in `cfg(test)` only).

use crate::config::{DurabilityMode, HakoConfig};
use crate::document::hako_doc::HakoDoc;
use crate::document::value::Value;
use crate::engine::{BatchMutation, Hako, IndexSchema};
use crate::query::filter::Operator;
use crate::query::query::{AggregateOp, Query};
use std::time::Duration;

const COLL: &str = "records";
const N: usize = 2000;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-fid-parity-{tag}-{}-{}",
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
    d.insert("name", Value::String(format!("name-{}", i % 25)));
    d.insert("key", Value::String(format!("k{i:05}")));
    d.insert("score", Value::Int((i % 100) as i64));
    d.insert("tenant", Value::String(format!("t{:02}", i % 30)));
    d.insert("active", Value::Bool(i.is_multiple_of(3)));
    d.insert("description", Value::String(format!("desc {i}")));
    let mut profile = Vec::new();
    profile.push((
        std::sync::Arc::from("city"),
        Value::String(format!("c{}", i % 7)),
    ));
    d.insert("profile", Value::Map(profile));
    d
}

fn open(dir: &std::path::Path, v6: bool) -> Hako {
    let db = Hako::open(
        dir,
        HakoConfig {
            doc_format_v6: v6,
            durability_mode: DurabilityMode::Manual,
            background_maintenance: false,
            ..Default::default()
        },
    )
    .expect("open");
    let batch: Vec<_> = (0..N)
        .map(|i| BatchMutation::Put {
            collection: COLL.to_string(),
            doc_id: format!("k{i:05}"),
            doc: doc(i),
        })
        .collect();
    db.write_batch(batch).expect("seed");
    db.ensure_indexes(&IndexSchema {
        secondary: vec![
            (COLL.to_string(), "key".into()),
            (COLL.to_string(), "tenant".into()),
        ],
        composite: vec![(COLL.to_string(), vec!["score".into(), "key".into()])],
        fts: vec![],
        vector: vec![],
        tracked: vec![],
    })
    .expect("indexes");
    assert!(db.await_quiescent(Duration::from_secs(30)));
    db
}

fn projected(db: &Hako, q: Query) -> Vec<(String, Vec<(String, String)>)> {
    let fields = q.projection.clone();
    db.query_projected(q, &fields)
        .expect("projected")
        .into_iter()
        .map(|(id, fields)| {
            (
                id,
                fields
                    .into_iter()
                    .map(|(k, v)| (k, format!("{v:?}")))
                    .collect::<Vec<_>>(),
            )
        })
        .collect()
}

fn full(db: &Hako, q: Query) -> Vec<(String, Vec<(String, String)>)> {
    db.query(q)
        .expect("query")
        .into_iter()
        .map(|(id, doc)| {
            (
                id,
                doc.fields
                    .iter()
                    .map(|(k, v)| (k.to_string(), format!("{v:?}")))
                    .collect::<Vec<_>>(),
            )
        })
        .collect()
}

fn agg(db: &Hako, q: Query) -> std::collections::BTreeMap<String, f64> {
    db.execute_aggregation(q).expect("agg").into_iter().collect()
}

fn assert_same(v5: &Hako, v8: &Hako, q: Query, label: &str) {
    let a = projected(v5, q.clone());
    let b = projected(v8, q.clone());
    assert_eq!(a, b, "projected mismatch for {label}");
    let a = full(v5, q.clone());
    let b = full(v8, q.clone());
    assert_eq!(a, b, "full-doc mismatch for {label}");
}

#[test]
fn query_shapes_match_between_v5_and_the_legacy_field_id_layout() {
    let d5 = dir("v5");
    let d8 = dir("v8");
    let v5 = open(&d5, false);
    let v8 = open(&d8, true);

    // The legacy store really holds the field-id bytes.
    let raw = v8.get_raw_bytes(COLL, "k00000").expect("raw").expect("present");
    assert_eq!(raw[1], 8, "the fixture store must use the legacy layout");

    // Single Eq on an unindexed field with projection + order + limit: the
    // projected residual lane (#369 phase 2 target).
    assert_same(&v5, &v8, Query::new(COLL).where_eq("name", Value::String("name-7".into()))
        .order_by("key", true).limit(100).select_fields(vec!["key".into(), "score".into()]), "single eq projected");
    assert_same(&v5, &v8, Query::new(COLL).where_eq("name", Value::String("name-7".into()))
        .order_by("key", true).limit(20).offset(50).select_fields(vec!["key".into(), "score".into()]), "single eq offset");
    assert_same(&v5, &v8, Query::new(COLL).where_eq("name", Value::String("name-7".into()))
        .order_by("key", false).limit(20).select_fields(vec!["key".into(), "score".into()]), "single eq desc");

    // Conjunction on indexed + unindexed fields.
    assert_same(&v5, &v8, Query::new(COLL)
        .where_eq("tenant", Value::String("t07".into()))
        .where_eq("active", Value::Bool(true))
        .order_by("score", false).limit(50)
        .select_fields(vec!["key".into(), "score".into()]), "conjunction");

    // Indexed single Eq.
    assert_same(&v5, &v8, Query::new(COLL).where_eq("score", Value::Int(42)).limit(30), "indexed score");

    // OR group: stays on the name-based path by design.
    assert_same(&v5, &v8, Query::new(COLL)
        .where_eq("tenant", Value::String("t03".into()))
        .or_where("tenant", Operator::Eq, Value::String("t04".into()))
        .order_by("key", true).limit(40)
        .select_fields(vec!["key".into(), "score".into()]), "or group");

    // Dotted path (not preverified, generic matcher).
    assert_same(&v5, &v8, Query::new(COLL).where_eq("profile.city", Value::String("c3".into())).limit(25), "dotted");

    // Ne is deliberately outside the byte-safe lane.
    assert_same(&v5, &v8, Query::new(COLL).where_filter("active", Operator::Ne, Value::Bool(false))
        .order_by("key", true).limit(40), "ne");

    // Empty result.
    assert_same(&v5, &v8, Query::new(COLL).where_eq("name", Value::String("missing".into())).limit(10), "empty");

    // Aggregation over a filtered set.
    let q = Query::new(COLL)
        .where_eq("tenant", Value::String("t05".into()))
        .aggregate(AggregateOp::Sum("score".into()));
    assert_eq!(agg(&v5, q.clone()), agg(&v8, q.clone()), "sum(score) mismatch");
    let q = Query::new(COLL).aggregate(AggregateOp::Count);
    assert_eq!(agg(&v5, q.clone()), agg(&v8, q.clone()), "count mismatch");

    drop(v5);
    drop(v8);
    let _ = std::fs::remove_dir_all(&d5);
    let _ = std::fs::remove_dir_all(&d8);
}

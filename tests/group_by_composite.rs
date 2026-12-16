//! #599 (#408 stage 3): the **composite index-only grouping** - `GROUP BY`
//! over a composite index's leading field, answered from the tree (no
//! document read).
//!
//! The stage-2 path (#595) groups over the documents: the plan's scan
//! yields the candidates, the matcher decides the rows, and every row is
//! read. A composite index carries its fields' values in the tree key
//! bytes, so a grouping whose group field **and** aggregate fields live in
//! one composite can be answered from the tree alone.
//!
//! The contracts:
//! * the composite path and the document path answer the **same groups**;
//! * the composite path fires only when the composite covers **every**
//!   document (a composite holds only the documents that carry every
//!   indexed field - a partial coverage would answer a different
//!   question);
//! * a shape the tree cannot decide (a filter, a Map in the group field, a
//!   missing field) falls back to the document path - never to a partial
//!   answer.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::index::composite::definition::SortDirection;
use hakodb::query::executor::executor::composite_grouping_runs;
use hakodb::query::filter::Operator;
use hakodb::query::query::{AggregateOp, GroupRow, Query};

const TENANTS: [&str; 4] = ["t01", "t02", "t03", "t04"];
const DOCS: usize = 40;

fn tenant_of(i: usize) -> &'static str {
    TENANTS[i % TENANTS.len()]
}

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-group-composite-{}-{}-{}",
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

/// The composite-grouping counter is **process-global**, and the tests
/// read it - so the tests must not run in parallel (another test's run
/// moves the counter under the assertion, #658).
static COUNTER_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The guard that serializes the tests reading the counter. The tests that
/// only *trigger* the path take it too: their runs move the counter as
/// well.
fn counter_guard() -> std::sync::MutexGuard<'static, ()> {
    COUNTER_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The seed: every document carries `tenant` and `score` (so the composite
/// covers the whole collection - the coverage guard), and `score` is the
/// document's index.
fn open(path: &std::path::Path, docs: usize) -> Hako {
    let cfg = HakoConfig {
        durability_mode: DurabilityMode::Manual,
        ..Default::default()
    };
    let db = Hako::open(path, cfg).expect("open");
    let mut batch = Vec::new();
    for i in 0..docs {
        let mut doc = HakoDoc::default();
        doc.insert("tenant", Value::String(tenant_of(i).into()));
        doc.insert("score", Value::Int(i as i64));
        batch.push(BatchMutation::Put {
            collection: "records".into(),
            doc_id: format!("r{i:04}"),
            doc,
        });
    }
    db.write_batch(batch).expect("seed");
    db
}

/// The composite `(tenant, score)`.
fn composite(db: &Hako) {
    db.create_composite_index(
        "records",
        vec![
            ("tenant".to_string(), SortDirection::Asc),
            ("score".to_string(), SortDirection::Asc),
        ],
    )
    .expect("composite");
    assert!(
        db.await_quiescent(std::time::Duration::from_secs(60)),
        "the index backfill did not settle"
    );
}

/// The grouped query: the count and the sum, over the composite's leading
/// field.
fn query() -> Query {
    let mut q = Query::new("records").group_by("tenant");
    q.aggregations = vec![AggregateOp::Count, AggregateOp::Sum("score".into())];
    q
}

fn grouped(db: &Hako, q: Query) -> Vec<GroupRow> {
    db.execute_grouped_aggregation(q).expect("grouped")
}

/// The groups' keys and counts, in the answer's order.
fn counted(rows: &[GroupRow]) -> Vec<(String, f64)> {
    rows.iter()
        .map(|r| {
            let (field, value) = &r.key[0];
            assert_eq!(field, "tenant");
            let key = match value {
                Value::String(s) => s.clone(),
                other => panic!("the group key must be the tenant string: {other:?}"),
            };
            (key, r.values["count"])
        })
        .collect()
}

/// The hand-computed per-tenant values: the tenant `k` owns the scores
/// `k`, `k+4`, `k+8`, ... (ten of them).
fn expected_sum(k: usize) -> f64 {
    (0..10).map(|j| (k + 4 * j) as f64).sum()
}

/// The composite path answers the groups - from the tree, with no document
/// read (the firing counter is the proof).
#[test]
fn the_composite_path_answers_the_groups() {
    let _guard = counter_guard();
    let d = dir("answers");
    let db = open(&d, DOCS);
    composite(&db);

    let before = composite_grouping_runs();
    let rows = grouped(&db, query());
    assert_eq!(
        composite_grouping_runs(),
        before + 1,
        "the composite path must answer this shape"
    );

    // The hand-computed groups.
    assert_eq!(
        counted(&rows),
        vec![
            ("t01".to_string(), 10.0),
            ("t02".to_string(), 10.0),
            ("t03".to_string(), 10.0),
            ("t04".to_string(), 10.0),
        ]
    );
    for (at, row) in rows.iter().enumerate() {
        assert_eq!(row.key[0].1, Value::String(TENANTS[at].into()));
        assert_eq!(row.values["count"], 10.0, "the count");
        assert_eq!(row.values["sum_score"], expected_sum(at), "the sum");
    }

    let _ = std::fs::remove_dir_all(&d);
}

/// The composite path and the document path answer the **same groups**.
/// The document path is the one with a filter (the tree cannot decide a
/// filter), and the filter keeps every row.
#[test]
fn the_composite_path_agrees_with_the_document_path() {
    let _guard = counter_guard();
    let d = dir("parity");
    let db = open(&d, DOCS);
    composite(&db);

    let before = composite_grouping_runs();
    let indexed = grouped(&db, query());
    assert_eq!(composite_grouping_runs(), before + 1, "the tree answered");

    let mut filtered = query();
    filtered = filtered.where_filter("score", Operator::Gte, Value::Int(0));
    let documents = grouped(&db, filtered);
    assert_eq!(
        composite_grouping_runs(),
        before + 1,
        "a filter must fall back to the documents"
    );

    assert_eq!(indexed, documents, "the two paths must agree");

    let _ = std::fs::remove_dir_all(&d);
}

/// A document **without** a composite field is not in the composite, so the
/// composite does not cover the collection: the path falls back to the
/// documents (the count must still include that document).
#[test]
fn a_document_without_a_composite_field_falls_back() {
    let _guard = counter_guard();
    let d = dir("coverage");
    let db = open(&d, DOCS);
    // One document without a `score`: the composite cannot hold it.
    let mut doc = HakoDoc::default();
    doc.insert("tenant", Value::String("t01".into()));
    db.put("records", "r-extra", &doc).expect("put");
    composite(&db);

    let before = composite_grouping_runs();
    let rows = grouped(&db, query());
    assert_eq!(
        composite_grouping_runs(),
        before,
        "a partial coverage must fall back to the documents"
    );

    // The count is the documents' count: the extra document is in `t01`.
    assert_eq!(
        counted(&rows),
        vec![
            ("t01".to_string(), 11.0),
            ("t02".to_string(), 10.0),
            ("t03".to_string(), 10.0),
            ("t04".to_string(), 10.0),
        ]
    );
    // The sum is unchanged: the extra document carries no score.
    assert_eq!(rows[0].values["sum_score"], expected_sum(0));

    let _ = std::fs::remove_dir_all(&d);
}

/// A Map in the group field is **not lossless** in the composite key (it
/// encodes as a bare type tag), so the path declines the shape - the
/// document path's JSON fallback groups the values apart.
#[test]
fn a_map_in_the_group_field_falls_back() {
    let _guard = counter_guard();
    let d = dir("map");
    let db = open(&d, DOCS);
    let mut doc = HakoDoc::default();
    doc.insert(
        "tenant",
        Value::Map(vec![(
            std::sync::Arc::from("city"),
            Value::String("jakarta".into()),
        )]),
    );
    doc.insert("score", Value::Int(999));
    db.put("records", "r-map", &doc).expect("put");
    composite(&db);

    let before = composite_grouping_runs();
    let rows = grouped(&db, query());
    assert_eq!(
        composite_grouping_runs(),
        before,
        "a Map in the group field must fall back to the documents"
    );
    // The document path groups the Map by its JSON form: its own group.
    assert_eq!(rows.len(), 5, "the Map is its own group: {rows:?}");

    let _ = std::fs::remove_dir_all(&d);
}

/// The group fields must be the composite's **leading** fields: the tree is
/// ordered by them, so the groups are contiguous and the group's value is
/// decoded once per group. A group field deeper in the composite falls back
/// to the documents.
#[test]
fn a_group_field_outside_the_leading_fields_falls_back() {
    let _guard = counter_guard();
    let d = dir("leading");
    let db = open(&d, DOCS);
    composite(&db);

    let before = composite_grouping_runs();
    let mut q = Query::new("records").group_by("score");
    q.aggregations = vec![AggregateOp::Count];
    let rows = grouped(&db, q);
    assert_eq!(
        composite_grouping_runs(),
        before,
        "a group field that is not the composite's leading field must fall back"
    );
    // The document path: every score is its own group.
    assert_eq!(rows.len(), DOCS, "{rows:?}");

    let _ = std::fs::remove_dir_all(&d);
}

/// Several group fields: the key is the tuple, and the composite's leading
/// fields carry it.
#[test]
fn several_group_fields() {
    let _guard = counter_guard();
    let d = dir("tuple");
    let db = open(&d, DOCS);
    composite(&db);

    let before = composite_grouping_runs();
    let mut q = Query::new("records").group_by("tenant").group_by("score");
    q.aggregations = vec![AggregateOp::Count];
    let rows = grouped(&db, q);
    assert_eq!(
        composite_grouping_runs(),
        before + 1,
        "the composite path must answer the tuple key"
    );
    // Every (tenant, score) pair is its own group.
    assert_eq!(rows.len(), DOCS, "{rows:?}");
    for row in &rows {
        assert_eq!(row.key.len(), 2);
        assert_eq!(row.key[0].0, "tenant");
        assert_eq!(row.key[1].0, "score");
        assert_eq!(row.values["count"], 1.0);
    }

    let _ = std::fs::remove_dir_all(&d);
}

/// A `ServerTimestamp` in the group field: the composite's key folds it
/// into the `Null` tag, so the key cannot tell it apart from a Null - the
/// path declines the shape (the document path keeps the value).
#[test]
fn a_server_timestamp_in_the_group_field_falls_back() {
    let _guard = counter_guard();
    let d = dir("st");
    let db = open(&d, DOCS);
    let mut doc = HakoDoc::default();
    doc.insert("tenant", Value::ServerTimestamp);
    doc.insert("score", Value::Int(999));
    db.put("records", "r-st", &doc).expect("put");
    composite(&db);

    let before = composite_grouping_runs();
    let rows = grouped(&db, query());
    assert_eq!(
        composite_grouping_runs(),
        before,
        "a ServerTimestamp in the group field must fall back to the documents"
    );
    // The document path: the ServerTimestamp is its own group.
    assert_eq!(rows.len(), 5, "{rows:?}");

    let _ = std::fs::remove_dir_all(&d);
}

/// The page still cuts over the **groups** (the shared page code).
#[test]
fn the_page_cuts_over_the_groups() {
    let _guard = counter_guard();
    let d = dir("page");
    let db = open(&d, DOCS);
    composite(&db);

    let mut q = query();
    q = q.limit(2).offset(1);
    let rows = grouped(&db, q);
    let keys: Vec<String> = counted(&rows).into_iter().map(|(k, _)| k).collect();
    assert_eq!(keys, vec!["t02", "t03"], "the page cuts over the groups");

    let _ = std::fs::remove_dir_all(&d);
}

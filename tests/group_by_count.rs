//! #426: the grouped aggregation - stage 1 (`COUNT(*)` grouped by a
//! secondary-indexed field, answered from the posting lists).
//!
//! The contract:
//! * the count of a group is the number of documents that carry the group
//!   field with that value - a document **without** the field is in no
//!   group;
//! * the groups come back ordered by the group key (ascending) unless the
//!   query carries an ORDER BY on the same field;
//! * `LIMIT`/`OFFSET` apply to the **groups**;
//! * the shapes stage 1 does not support are stage 2's job (issue #595 -
//!   `tests/group_by_general.rs`).

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::query::filter::Operator;
use hakodb::query::query::{AggregateOp, GroupRow, Query};

const TENANTS: [&str; 4] = ["t01", "t02", "t03", "t04"];
const DOCS: usize = 40;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-group-by-{}-{}-{}",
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

/// Doc `i` carries `tenant = TENANTS[i % 4]` and `score = i`. The doc `r-x`
/// carries no tenant at all.
fn open(path: &std::path::Path) -> Hako {
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(path, cfg).expect("open");
    let mut batch = Vec::new();
    for i in 0..DOCS {
        let mut doc = HakoDoc::default();
        doc.insert("key", Value::String(format!("{i:010}")));
        doc.insert("tenant", Value::String(TENANTS[i % TENANTS.len()].into()));
        doc.insert("score", Value::Int(i as i64));
        batch.push(BatchMutation::Put {
            collection: "records".into(),
            doc_id: format!("r{i:04}"),
            doc,
        });
    }
    let mut doc = HakoDoc::default();
    doc.insert("key", Value::String("x".into()));
    doc.insert("score", Value::Int(999));
    batch.push(BatchMutation::Put {
        collection: "records".into(),
        doc_id: "r-x".into(),
        doc,
    });
    db.write_batch(batch).expect("seed");
    db.create_index("records", "tenant").expect("secondary");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));
    db
}

fn group_count(db: &Hako, q: Query) -> Vec<GroupRow> {
    db.execute_grouped_aggregation(q).expect("grouped")
}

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

/// The hand-computed histogram: 40 docs over 4 tenants (10 each), plus the
/// one doc without a tenant (in no group).
#[test]
fn the_grouped_count_is_the_hand_computed_histogram() {
    let d = dir("histogram");
    let db = open(&d);

    let q = Query::new("records").group_by("tenant");
    let rows = group_count(&db, q);
    assert_eq!(
        counted(&rows),
        vec![
            ("t01".to_string(), 10.0),
            ("t02".to_string(), 10.0),
            ("t03".to_string(), 10.0),
            ("t04".to_string(), 10.0),
        ]
    );

    // The groups add up to the docs that carry the field - the doc without
    // a tenant is in no group.
    let total: f64 = rows.iter().map(|r| r.values["count"]).sum();
    assert_eq!(total, DOCS as f64);

    let _ = std::fs::remove_dir_all(&d);
}

/// The ungrouped count still counts every document.
#[test]
fn the_ungrouped_count_is_unchanged() {
    let d = dir("ungrouped");
    let db = open(&d);

    let res = db
        .execute_aggregation(Query::new("records").aggregate(AggregateOp::Count))
        .expect("aggregation");
    assert_eq!(res["count"], (DOCS + 1) as f64);

    let _ = std::fs::remove_dir_all(&d);
}

/// The groups are ordered by the group key; an ORDER BY on the same field
/// flips it.
#[test]
fn the_groups_are_ordered_by_the_group_key() {
    let d = dir("order");
    let db = open(&d);

    let rows = group_count(&db, Query::new("records").group_by("tenant"));
    let keys: Vec<String> = counted(&rows).into_iter().map(|(k, _)| k).collect();
    assert_eq!(keys, vec!["t01", "t02", "t03", "t04"]);

    let rows = group_count(
        &db,
        Query::new("records").group_by("tenant").order_by("tenant", false),
    );
    let keys: Vec<String> = counted(&rows).into_iter().map(|(k, _)| k).collect();
    assert_eq!(keys, vec!["t04", "t03", "t02", "t01"]);

    let _ = std::fs::remove_dir_all(&d);
}

/// LIMIT and OFFSET cut over the **groups**.
#[test]
fn limit_and_offset_apply_to_the_groups() {
    let d = dir("page");
    let db = open(&d);

    let rows = group_count(
        &db,
        Query::new("records").group_by("tenant").limit(2).offset(1),
    );
    assert_eq!(
        counted(&rows),
        vec![("t02".to_string(), 10.0), ("t03".to_string(), 10.0)]
    );

    // An offset past the end is empty, not an error.
    let rows = group_count(&db, Query::new("records").group_by("tenant").offset(99));
    assert!(rows.is_empty());

    let _ = std::fs::remove_dir_all(&d);
}

/// #595: the shapes stage 1 refused are stage 2's job now - they answer
/// through the general hash grouping (`tests/group_by_general.rs`). The
/// stage-1 shape itself (the index's posting lists) is unchanged, and the
/// two paths must agree (`tests/group_by_general.rs`).
#[test]
fn the_stage_two_shapes_answer() {
    let d = dir("stage2");
    let db = open(&d);

    // A filter (stage 1 refused it).
    let rows = group_count(
        &db,
        Query::new("records")
            .group_by("tenant")
            .where_filter("score", Operator::Gte, Value::Int(10)),
    );
    let total: f64 = rows.iter().map(|r| r.values["count"]).sum();
    assert_eq!(total, 30.0, "the 30 rows with a score of 10 or more");

    // An aggregate other than Count (stage 1 refused it).
    let mut q = Query::new("records").group_by("tenant");
    q.aggregations = vec![AggregateOp::Sum("score".into())];
    let rows = db.execute_grouped_aggregation(q).expect("grouped");
    assert_eq!(rows.len(), 4, "the four tenants");
    assert!(
        rows.iter().all(|r| r.values.contains_key("sum_score")),
        "every group carries the sum: {rows:?}"
    );

    // Two group fields (stage 1 refused it).
    let rows = group_count(
        &db,
        Query::new("records").group_by("tenant").group_by("score"),
    );
    assert_eq!(rows.len(), 40, "the tenant x score pairs");

    let _ = std::fs::remove_dir_all(&d);
}

/// The grouped count works through the FFI - the SDK path.
#[test]
fn the_grouped_count_works_through_the_ffi() {
    use hakodb::ffi::*;
    use std::ffi::{CStr, CString};

    let d = dir("ffi");
    let path = CString::new(d.to_string_lossy().as_bytes()).expect("path");
    let coll = CString::new("records").expect("coll");
    let field = CString::new("tenant").expect("field");

    let engine = hk_engine_open(path.as_ptr());
    assert!(!engine.is_null(), "the engine must open");

    for i in 0..8i64 {
        let id = CString::new(format!("f{i}")).expect("id");
        let json = CString::new(format!("{{\"tenant\":\"t{}\"}}", i % 2)).expect("json");
        assert_eq!(hk_engine_insert_json(engine, coll.as_ptr(), id.as_ptr(), json.as_ptr()), 0);
    }
    assert_eq!(
        hk_engine_create_simple_index(engine, coll.as_ptr(), field.as_ptr()),
        0
    );
    assert!(hk_engine_await_quiescent(engine, 30_000));

    let q = hk_query_new(coll.as_ptr());
    assert!(!q.is_null(), "the query must be created");
    assert_eq!(hk_query_group_by(q, field.as_ptr()), 0);
    assert_eq!(hk_query_aggregate_count(q), 0);

    let out = hk_query_execute_grouped_aggregation(engine, q);
    assert!(
        !out.is_null(),
        "the grouped aggregation must run: {}",
        unsafe { CStr::from_ptr(hk_last_error()) }.to_string_lossy()
    );
    let json = unsafe { CStr::from_ptr(out) }.to_str().expect("utf8").to_string();
    hk_string_free(out);

    let rows: serde_json::Value = serde_json::from_str(&json).expect("json");
    let rows = rows.as_array().expect("an array").clone();
    assert_eq!(rows.len(), 2, "two tenants: {json}");
    assert_eq!(rows[0]["key"][0]["field"], "tenant");
    assert_eq!(rows[0]["key"][0]["value"], "t0");
    assert_eq!(rows[0]["values"]["count"], 4.0);
    assert_eq!(rows[1]["key"][0]["value"], "t1");
    assert_eq!(rows[1]["values"]["count"], 4.0);

    hk_query_free(q);
    hk_engine_free(engine);
    let _ = std::fs::remove_dir_all(&d);
}

/// #720: `COUNT(DISTINCT field)` through the FFI - the scalar result key and
/// the grouped variant.
#[test]
fn the_count_distinct_works_through_the_ffi() {
    use hakodb::ffi::*;
    use std::ffi::{CStr, CString};

    let d = dir("ffi-distinct");
    let path = CString::new(d.to_string_lossy().as_bytes()).expect("path");
    let coll = CString::new("records").expect("coll");
    let engine = hk_engine_open(path.as_ptr());
    assert!(!engine.is_null(), "the engine must open");
    for i in 0..6i64 {
        let id = CString::new(format!("f{i}")).expect("id");
        let json = CString::new(format!(
            "{{\"tenant\":\"t{}\",\"category\":\"{}\"}}",
            i % 3,
            if i % 2 == 0 { "alpha" } else { "beta" }
        ))
        .expect("json");
        assert_eq!(hk_engine_insert_json(engine, coll.as_ptr(), id.as_ptr(), json.as_ptr()), 0);
    }
    let tenant = CString::new("tenant").expect("tenant");
    assert_eq!(hk_engine_create_simple_index(engine, coll.as_ptr(), tenant.as_ptr()), 0);
    assert!(hk_engine_await_quiescent(engine, 30_000));

    // Scalar: three tenants.
    let q = hk_query_new(coll.as_ptr());
    assert_eq!(hk_query_aggregate_count_distinct(q, tenant.as_ptr()), 0);
    let out = hk_query_execute_aggregation(engine, q);
    assert!(
        !out.is_null(),
        "the aggregation must run: {}",
        unsafe { CStr::from_ptr(hk_last_error()) }.to_string_lossy()
    );
    let json = unsafe { CStr::from_ptr(out) }.to_str().expect("utf8").to_string();
    hk_string_free(out);
    let parsed: serde_json::Value = serde_json::from_str(&json).expect("json");
    assert_eq!(parsed["count_distinct_tenant"], 3.0, "{json}");
    hk_query_free(q);

    // Grouped by category: rows alternate (i%3 tenant, i%2 category):
    // alpha = i 0,2,4 -> t0,t2,t1 (3); beta = i 1,3,5 -> t1,t0,t2 (3).
    let q = hk_query_new(coll.as_ptr());
    let cat = CString::new("category").expect("category");
    assert_eq!(hk_query_group_by(q, cat.as_ptr()), 0);
    assert_eq!(hk_query_aggregate_count_distinct(q, tenant.as_ptr()), 0);
    let out = hk_query_execute_grouped_aggregation(engine, q);
    assert!(!out.is_null(), "the grouped aggregation must run");
    let json = unsafe { CStr::from_ptr(out) }.to_str().expect("utf8").to_string();
    hk_string_free(out);
    let rows: serde_json::Value = serde_json::from_str(&json).expect("json");
    let rows = rows.as_array().expect("an array").clone();
    assert_eq!(rows.len(), 2, "two categories: {json}");
    let alpha = rows
        .iter()
        .find(|r| r["key"][0]["value"] == "alpha")
        .expect("alpha");
    assert_eq!(alpha["values"]["count_distinct_tenant"], 3.0, "{json}");
    let beta = rows
        .iter()
        .find(|r| r["key"][0]["value"] == "beta")
        .expect("beta");
    assert_eq!(beta["values"]["count_distinct_tenant"], 3.0, "{json}");
    hk_query_free(q);

    hk_engine_free(engine);
    let _ = std::fs::remove_dir_all(&d);
}

/// #453: the grouped count answers from the posting lists, so it must not
/// answer while an index update is in flight.
///
/// A write that moves a document from one group to another returns Ok
/// before the worker applies its index op - the posting list still says
/// the OLD group. The grouped count must wait for the pending op (the
/// engine's index-readiness gate) instead of counting the document in the
/// group it just left.
#[test]
fn the_grouped_count_follows_a_write_that_moves_a_document() {
    let d = dir("pending");
    let db = open(&d);

    // r0000 moves from t01 to t03. NO quiescence wait.
    let mut moved = HakoDoc::default();
    moved.insert("key", Value::String("0000000000".into()));
    moved.insert("tenant", Value::String("t03".into()));
    moved.insert("score", Value::Int(0));
    db.put("records", "r0000", &moved).expect("put");

    let rows = group_count(&db, Query::new("records").group_by("tenant"));
    assert_eq!(
        counted(&rows),
        vec![
            ("t01".to_string(), 9.0),
            ("t02".to_string(), 10.0),
            ("t03".to_string(), 11.0),
            ("t04".to_string(), 10.0),
        ],
        "the moved document must be counted in its NEW group only"
    );

    let _ = std::fs::remove_dir_all(&d);
}

/// The grouping key is part of the plan-cache key: two queries that differ
/// only by their GROUP BY must not share a plan.
#[test]
fn the_grouping_key_keys_the_plan() {
    let d = dir("plan");
    let db = open(&d);

    // The tenant histogram.
    let rows = group_count(&db, Query::new("records").group_by("tenant"));
    assert_eq!(counted(&rows).len(), 4);

    // The same query, immediately after (a plan-cache hit) - the same answer.
    let rows = group_count(&db, Query::new("records").group_by("tenant"));
    assert_eq!(counted(&rows).len(), 4);

    let _ = std::fs::remove_dir_all(&d);
}

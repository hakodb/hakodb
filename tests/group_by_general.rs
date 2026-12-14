//! #595 (#408 stage 2): the general hash grouping - `GROUP BY` with any
//! filter, any group field, any aggregate op.
//!
//! Stage 1 (issue #426) answers `COUNT(*)` grouped by a **secondary-indexed**
//! field from the posting lists. Stage 2 answers every other shape: the
//! groups come from a hash grouping over the rows the plan's scan yields.
//!
//! The contracts:
//! * the rows are the rows the query path would return (the same matcher);
//! * a document **without** the group field is in no group;
//! * the values map uses the flat aggregation's names (`count`, `sum_x`,
//!   `avg_x`, `min_x`, `max_x`); `min`/`max` stay absent when the group has
//!   no row carrying that field;
//! * the groups come back ordered by the group key (ascending) unless the
//!   ORDER BY names a group field;
//! * `LIMIT`/`OFFSET` cut over the **groups**; the cursor window cuts over
//!   the group key space;
//! * the stage-1 shape keeps its fast path, and the general path agrees
//!   with it row for row.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::query::filter::{Filter, Operator};
use hakodb::query::query::{AggregateOp, GroupRow, Query};

const TENANTS: [&str; 4] = ["t01", "t02", "t03", "t04"];
const REGIONS: [&str; 3] = ["east", "west", "north"];
const DOCS: usize = 40;

/// The seed's rules - the tests compute their expectations from them, so
/// the expectations cannot drift from the data.
fn tenant_of(i: usize) -> &'static str {
    TENANTS[i % TENANTS.len()]
}
fn region_of(i: usize) -> &'static str {
    REGIONS[i % REGIONS.len()]
}
fn score_of(i: usize) -> i64 {
    i as i64
}

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-group-general-{}-{}-{}",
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

/// Doc `i` carries `tenant`, `region` and `score`. The doc `r-x` carries a
/// score but **no tenant** - it is in no group.
fn open(path: &std::path::Path) -> Hako {
    let cfg = HakoConfig {
        durability_mode: DurabilityMode::Manual,
        ..Default::default()
    };
    let db = Hako::open(path, cfg).expect("open");
    let mut batch = Vec::new();
    for i in 0..DOCS {
        let mut doc = HakoDoc::default();
        doc.insert("tenant", Value::String(tenant_of(i).into()));
        doc.insert("region", Value::String(region_of(i).into()));
        doc.insert("score", Value::Int(score_of(i)));
        batch.push(BatchMutation::Put {
            collection: "records".into(),
            doc_id: format!("r{i:04}"),
            doc,
        });
    }
    let mut doc = HakoDoc::default();
    doc.insert("region", Value::String("east".into()));
    doc.insert("score", Value::Int(999));
    batch.push(BatchMutation::Put {
        collection: "records".into(),
        doc_id: "r-x".into(),
        doc,
    });
    db.write_batch(batch).expect("seed");
    // The secondary index on `tenant` - the stage-1 shape's fast path.
    db.create_index("records", "tenant").expect("secondary");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));
    db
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

/// The hand-computed histogram over the seed's rules: the rows the filter
/// keeps, per tenant.
fn expected_histogram(keep: impl Fn(i64) -> bool) -> Vec<(String, f64)> {
    let mut counts = vec![0.0; TENANTS.len()];
    for i in 0..DOCS {
        if keep(score_of(i)) {
            counts[i % TENANTS.len()] += 1.0;
        }
    }
    TENANTS
        .iter()
        .zip(counts)
        .filter(|(_, count)| *count > 0.0)
        .map(|(tenant, count)| (tenant.to_string(), count))
        .collect()
}

/// The filter cuts over the **rows**, so the groups count the rows the
/// filter keeps - the general path's first contract.
#[test]
fn the_filtered_histogram_counts_the_matching_rows() {
    let d = dir("filtered");
    let db = open(&d);

    let q = Query::new("records")
        .group_by("tenant")
        .where_filter("score", Operator::Gte, Value::Int(10));
    let rows = grouped(&db, q);
    assert_eq!(counted(&rows), expected_histogram(|s| s >= 10));

    // The same filter, a different bound.
    let q = Query::new("records")
        .group_by("tenant")
        .where_filter("score", Operator::Lt, Value::Int(10));
    let rows = grouped(&db, q);
    assert_eq!(counted(&rows), expected_histogram(|s| s < 10));

    let _ = std::fs::remove_dir_all(&d);
}

/// The OR groups and the NOT groups are decided by the same matcher, so the
/// groups count the rows the query path would return.
#[test]
fn the_or_and_not_groups_decide_the_rows() {
    let d = dir("matcher");
    let db = open(&d);

    // An OR group: the rows with the score 0 or the score 39.
    let mut q = Query::new("records").group_by("tenant");
    q.or_groups.push(vec![
        Filter {
            field: "score".into(),
            op: Operator::Eq,
            value: Value::Int(0),
        },
        Filter {
            field: "score".into(),
            op: Operator::Eq,
            value: Value::Int(39),
        },
    ]);
    let rows = grouped(&db, q);
    assert_eq!(
        counted(&rows),
        vec![("t01".to_string(), 1.0), ("t04".to_string(), 1.0)],
        "the OR group keeps the two rows"
    );

    // A NOT group: every row but the one with the score 0.
    let q = Query::new("records")
        .group_by("tenant")
        .where_not(vec![Filter {
            field: "score".into(),
            op: Operator::Eq,
            value: Value::Int(0),
        }]);
    let rows = grouped(&db, q);
    assert_eq!(
        counted(&rows),
        vec![
            ("t01".to_string(), 9.0),
            ("t02".to_string(), 10.0),
            ("t03".to_string(), 10.0),
            ("t04".to_string(), 10.0),
        ],
        "the NOT group drops the t01 row"
    );

    let _ = std::fs::remove_dir_all(&d);
}

/// The aggregates fold per group, with the flat aggregation's names.
#[test]
fn the_aggregates_fold_per_group() {
    let d = dir("aggregates");
    let db = open(&d);

    let mut q = Query::new("records").group_by("tenant");
    q.aggregations = vec![
        AggregateOp::Count,
        AggregateOp::Sum("score".into()),
        AggregateOp::Avg("score".into()),
        AggregateOp::Min("score".into()),
        AggregateOp::Max("score".into()),
    ];
    let rows = grouped(&db, q);

    // The hand-computed per-tenant values: the tenant `k` owns the scores
    // k, k+4, k+8, ... (ten of them).
    for (at, row) in rows.iter().enumerate() {
        let k = at as i64;
        let sum: f64 = (0..10).map(|j| (k + 4 * j) as f64).sum();
        assert_eq!(row.key[0].1, Value::String(TENANTS[at].into()));
        assert_eq!(row.values["count"], 10.0, "the count");
        assert_eq!(row.values["sum_score"], sum, "the sum");
        assert_eq!(row.values["avg_score"], sum / 10.0, "the average");
        assert_eq!(row.values["min_score"], k as f64, "the min");
        assert_eq!(row.values["max_score"], (k + 36) as f64, "the max");
    }

    let _ = std::fs::remove_dir_all(&d);
}

/// A group field **without** an index groups too (stage 1 refused it).
#[test]
fn the_unindexed_group_field_groups() {
    let d = dir("unindexed");
    let db = open(&d);

    let rows = grouped(&db, Query::new("records").group_by("region"));
    let regions: Vec<(String, f64)> = rows
        .iter()
        .map(|r| {
            let (field, value) = &r.key[0];
            assert_eq!(field, "region");
            match value {
                Value::String(s) => (s.clone(), r.values["count"]),
                other => panic!("the group key must be the region string: {other:?}"),
            }
        })
        .collect();
    // The hand-computed histogram: the 40 docs over the 3 regions, plus
    // the one doc without a tenant (it carries the region `east`).
    let mut expected: Vec<(String, f64)> = REGIONS
        .iter()
        .map(|region| {
            let mut count = (0..DOCS).filter(|i| region_of(*i) == *region).count() as f64;
            if *region == "east" {
                count += 1.0;
            }
            (region.to_string(), count)
        })
        .collect();
    expected.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(regions, expected);

    let _ = std::fs::remove_dir_all(&d);
}

/// Several GROUP BY fields: the key is the tuple.
#[test]
fn several_group_fields_group_by_the_tuple() {
    let d = dir("tuple");
    let db = open(&d);

    let rows = grouped(
        &db,
        Query::new("records").group_by("tenant").group_by("region"),
    );
    // The hand-computed pairs: the seed's rules.
    let mut expected: Vec<(String, String, f64)> = Vec::new();
    for i in 0..DOCS {
        let pair = (tenant_of(i).to_string(), region_of(i).to_string());
        match expected.iter_mut().find(|e| (e.0.clone(), e.1.clone()) == pair) {
            Some(e) => e.2 += 1.0,
            None => expected.push((pair.0, pair.1, 1.0)),
        }
    }
    expected.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    let got: Vec<(String, String, f64)> = rows
        .iter()
        .map(|r| {
            assert_eq!(r.key.len(), 2, "the key carries both fields");
            let tenant = match &r.key[0].1 {
                Value::String(s) => s.clone(),
                other => panic!("the tenant must be a string: {other:?}"),
            };
            let region = match &r.key[1].1 {
                Value::String(s) => s.clone(),
                other => panic!("the region must be a string: {other:?}"),
            };
            (tenant, region, r.values["count"])
        })
        .collect();
    assert_eq!(got, expected);

    let _ = std::fs::remove_dir_all(&d);
}

/// The groups come back ordered by the group key; the ORDER BY on the group
/// field flips it.
#[test]
fn the_groups_are_ordered_by_the_group_key() {
    let d = dir("order");
    let db = open(&d);

    let filter = |q: Query| {
        q.where_filter("score", Operator::Gte, Value::Int(0))
    };
    let rows = grouped(&db, filter(Query::new("records").group_by("tenant")));
    let keys: Vec<String> = counted(&rows).into_iter().map(|(k, _)| k).collect();
    assert_eq!(keys, vec!["t01", "t02", "t03", "t04"]);

    let rows = grouped(
        &db,
        filter(Query::new("records").group_by("tenant").order_by("tenant", false)),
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

    let filter = |q: Query| {
        q.where_filter("score", Operator::Gte, Value::Int(0))
    };
    let rows = grouped(
        &db,
        filter(Query::new("records").group_by("tenant").limit(2).offset(1)),
    );
    let keys: Vec<String> = counted(&rows).into_iter().map(|(k, _)| k).collect();
    assert_eq!(keys, vec!["t02", "t03"], "the page cuts over the groups");

    // An offset past the end is empty, not an error.
    let rows = grouped(
        &db,
        filter(Query::new("records").group_by("tenant").offset(99)),
    );
    assert!(rows.is_empty());

    let _ = std::fs::remove_dir_all(&d);
}

/// The cursor window cuts over the group key space.
#[test]
fn the_cursor_window_cuts_over_the_groups() {
    let d = dir("cursor");
    let db = open(&d);

    let mut q = Query::new("records")
        .group_by("tenant")
        .order_by("tenant", true)
        .where_filter("score", Operator::Gte, Value::Int(0));
    q.start_after = Some(vec![Value::String("t01".into())]);
    let rows = grouped(&db, q);
    let keys: Vec<String> = counted(&rows).into_iter().map(|(k, _)| k).collect();
    assert_eq!(keys, vec!["t02", "t03", "t04"], "the window starts after t01");

    let _ = std::fs::remove_dir_all(&d);
}

/// The stage-1 shape (the index's posting lists) and the general shape (the
/// hash grouping) must answer the same groups.
#[test]
fn the_general_path_agrees_with_the_index_path() {
    let d = dir("parity");
    let db = open(&d);

    // Stage 1: COUNT(*), one indexed group field, no filter - the index
    // answers it.
    let indexed = grouped(&db, Query::new("records").group_by("tenant"));
    // The general path: the same shape plus a filter that keeps every row.
    let general = grouped(
        &db,
        Query::new("records")
            .group_by("tenant")
            .where_filter("score", Operator::Gte, Value::Int(0)),
    );
    assert_eq!(counted(&indexed), counted(&general));

    let _ = std::fs::remove_dir_all(&d);
}

/// The pseudo-fields the filters and the ORDER BY know (`id`, `_time`) are
/// not document fields - the grouping must still see them.
#[test]
fn the_pseudo_fields_group() {
    let d = dir("pseudo");
    let db = open(&d);

    // Every document is its own group (the id is the document key).
    let rows = grouped(&db, Query::new("records").group_by("id"));
    assert_eq!(rows.len(), DOCS + 1, "one group per document");
    assert!(
        rows.iter().all(|r| r.values["count"] == 1.0),
        "every id group holds one document"
    );

    let _ = std::fs::remove_dir_all(&d);
}

/// The shapes that stay refused: no GROUP BY field, and an ORDER BY that
/// names a field that is not grouped.
#[test]
fn the_refused_shapes_fail_loudly() {
    let d = dir("refused");
    let db = open(&d);

    let err = db
        .execute_grouped_aggregation(Query::new("records"))
        .expect_err("no GROUP BY field must be refused");
    assert!(
        err.to_string().contains("no GROUP BY field"),
        "the error must say what is wrong: {err}"
    );

    let err = db
        .execute_grouped_aggregation(
            Query::new("records")
                .group_by("tenant")
                .order_by("score", true),
        )
        .expect_err("an ORDER BY on another field must be refused");
    assert!(
        err.to_string().contains("ORDER BY"),
        "the error must say what is wrong: {err}"
    );

    let _ = std::fs::remove_dir_all(&d);
}

/// The grouped aggregation works through the FFI - the SDK path.
#[test]
fn the_grouped_aggregation_works_through_the_ffi() {
    use hakodb::ffi::*;
    use std::ffi::{CStr, CString};

    let d = dir("ffi");
    let path = CString::new(d.to_string_lossy().as_bytes()).expect("path");
    let coll = CString::new("records").expect("coll");
    let tenant = CString::new("tenant").expect("tenant");
    let score = CString::new("score").expect("score");

    let engine = hk_engine_open(path.as_ptr());
    assert!(!engine.is_null(), "the engine must open");

    for i in 0..8i64 {
        let id = CString::new(format!("f{i}")).expect("id");
        let json = CString::new(format!(
            "{{\"tenant\":\"t{}\",\"score\":{}}}",
            i % 2,
            i
        ))
        .expect("json");
        assert_eq!(
            hk_engine_insert_json(engine, coll.as_ptr(), id.as_ptr(), json.as_ptr()),
            0
        );
    }
    assert_eq!(
        hk_engine_create_simple_index(engine, coll.as_ptr(), tenant.as_ptr()),
        0
    );
    assert!(hk_engine_await_quiescent(engine, 30_000));

    let q = hk_query_new(coll.as_ptr());
    assert!(!q.is_null(), "the query must be created");
    assert_eq!(hk_query_group_by(q, tenant.as_ptr()), 0);
    assert_eq!(hk_query_aggregate_sum(q, score.as_ptr()), 0);
    // The filter: only the even scores.
    assert_eq!(hk_query_where_eq_int(q, score.as_ptr(), 2), 0);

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
    assert_eq!(rows.len(), 1, "only the t0 group has the score 2: {json}");
    assert_eq!(rows[0]["key"][0]["field"], "tenant");
    assert_eq!(rows[0]["key"][0]["value"], "t0");
    assert_eq!(rows[0]["values"]["sum_score"], 2.0);

    hk_query_free(q);
    hk_engine_free(engine);
    let _ = std::fs::remove_dir_all(&d);
}

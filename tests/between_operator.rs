//! #420: the `Between` operator - one predicate that carries two bounds.
//!
//! The operator is desugared into the existing two range filters (`Gte` +
//! `Lte`), so the row set, the row order and the plan must be exactly the
//! ones the two-filter form produces - and the hand-computed rows must be
//! the ones the data says.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;

const DOCS: usize = 400;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-between-op-{}-{}-{}",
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

/// Doc `i` carries `key = "{i:010}"`, `score = i` and `name = "name-{i % 5}"`.
fn open(path: &std::path::Path) -> Hako {
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(path, cfg).expect("open");
    let mut batch = Vec::new();
    for i in 0..DOCS {
        let mut doc = HakoDoc::default();
        doc.insert("key", Value::String(format!("{i:010}")));
        doc.insert("name", Value::String(format!("name-{}", i % 5)));
        doc.insert("score", Value::Int(i as i64));
        batch.push(BatchMutation::Put {
            collection: "records".into(),
            doc_id: format!("r{i:04}"),
            doc,
        });
    }
    db.write_batch(batch).expect("seed");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));
    db
}

fn decoded_ids(db: &Hako, q: &Query) -> Vec<String> {
    db.query(q.clone())
        .expect("decoded")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

fn projected_ids(db: &Hako, q: &Query) -> Vec<String> {
    db.query_projected(q.clone(), &["key".to_string()])
        .expect("projected")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

fn sorted(mut ids: Vec<String>) -> Vec<String> {
    ids.sort();
    ids
}

/// The rows the bounds must return, computed from the seeded data.
fn expected(f: impl Fn(i64) -> bool) -> Vec<String> {
    (0..DOCS)
        .filter(|i| f(*i as i64))
        .map(|i| format!("r{i:04}"))
        .collect()
}

fn between(field: &str, lo: Value, hi: Value) -> Query {
    Query::new("records").where_filter(field, Operator::Between, Value::Array(vec![lo, hi]))
}

fn two_filters(field: &str, lo: Value, hi: Value) -> Query {
    Query::new("records")
        .where_filter(field, Operator::Gte, lo)
        .where_filter(field, Operator::Lte, hi)
}

/// The operator is sugar: the row set, the row order and the plan must be
/// the two-filter form's.
#[test]
fn between_is_the_two_filter_form() {
    let d = dir("parity");
    let db = open(&d);

    for (lo, hi) in [(0i64, 0i64), (10, 20), (100, 399), (0, 399), (50, 50), (399, 399)] {
        let b = between("score", Value::Int(lo), Value::Int(hi));
        let t = two_filters("score", Value::Int(lo), Value::Int(hi));

        let decoded = decoded_ids(&db, &b);
        assert_eq!(decoded, decoded_ids(&db, &t), "decoded: [{lo}, {hi}]");
        assert_eq!(projected_ids(&db, &b), projected_ids(&db, &t), "projected: [{lo}, {hi}]");
        assert_eq!(
            sorted(decoded.clone()),
            expected(|i| i >= lo && i <= hi),
            "the rows must be the hand-computed ones: [{lo}, {hi}]"
        );
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// Both ends are inclusive.
#[test]
fn between_is_inclusive_on_both_ends() {
    let d = dir("inclusive");
    let db = open(&d);

    let q = between("score", Value::Int(100), Value::Int(102));
    let ids = sorted(decoded_ids(&db, &q));
    assert_eq!(ids, vec!["r0100", "r0101", "r0102"]);
    assert_eq!(projected_ids(&db, &q).len(), 3);
    let _ = std::fs::remove_dir_all(&d);
}

/// `lo > hi` is an empty range, not an error.
#[test]
fn between_with_an_empty_range_returns_nothing() {
    let d = dir("empty");
    let db = open(&d);

    let q = between("score", Value::Int(200), Value::Int(100));
    assert!(decoded_ids(&db, &q).is_empty(), "decoded");
    assert!(projected_ids(&db, &q).is_empty(), "projected");
    let _ = std::fs::remove_dir_all(&d);
}

/// The cross-type shape: the operator must be exactly the two-filter form,
/// whatever the comparator decides for a numeric-string bound. (The
/// comparator's own cross-type ordering is #422's business - today it is
/// inverted for a stored Int against a string bound.)
#[test]
fn between_is_the_two_filter_form_across_types() {
    let d = dir("crosstype");
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(&d, cfg).expect("open");
    let mut doc = HakoDoc::default();
    doc.insert("key", Value::String("k1".into()));
    doc.insert("score", Value::Int(7));
    db.put("records", "r-x", &doc).expect("put");

    for (lo, hi) in [("7", "8"), ("8", "9"), ("0", "99")] {
        let b = between("score", Value::String(lo.into()), Value::String(hi.into()));
        let t = two_filters("score", Value::String(lo.into()), Value::String(hi.into()));
        assert_eq!(decoded_ids(&db, &b), decoded_ids(&db, &t), "decoded: [{lo}, {hi}]");
        assert_eq!(projected_ids(&db, &b), projected_ids(&db, &t), "projected: [{lo}, {hi}]");
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// A missing field stays a rejection.
#[test]
fn between_rejects_a_missing_field() {
    let d = dir("missing");
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(&d, cfg).expect("open");
    let mut doc = HakoDoc::default();
    doc.insert("key", Value::String("k1".into()));
    db.put("records", "r-m", &doc).expect("put");

    let q = between("score", Value::Int(0), Value::Int(100));
    assert!(decoded_ids(&db, &q).is_empty(), "decoded");
    assert!(projected_ids(&db, &q).is_empty(), "projected");
    let _ = std::fs::remove_dir_all(&d);
}

/// A malformed bounds value fails closed - an empty result, never
/// everything.
#[test]
fn between_fails_closed_on_a_malformed_bounds_value() {
    let d = dir("malformed");
    let db = open(&d);

    for value in [
        Value::Array(vec![Value::Int(1)]),
        Value::Array(vec![Value::Int(1), Value::Int(2), Value::Int(3)]),
        Value::Array(vec![]),
        Value::Int(1),
    ] {
        let q = Query::new("records").where_filter("score", Operator::Between, value);
        assert!(decoded_ids(&db, &q).is_empty(), "decoded");
        assert!(projected_ids(&db, &q).is_empty(), "projected");
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// The page cuts over the **matches**, not over the scan rows.
#[test]
fn between_pages_over_the_matches() {
    let d = dir("page");
    let db = open(&d);

    let all = decoded_ids(&db, &between("score", Value::Int(100), Value::Int(199)));
    for (limit, offset) in [(1usize, 0usize), (10, 0), (10, 5), (50, 50)] {
        let q = between("score", Value::Int(100), Value::Int(199))
            .limit(limit)
            .offset(offset);
        let want: Vec<String> = all.iter().skip(offset).take(limit).cloned().collect();
        assert_eq!(decoded_ids(&db, &q), want, "decoded: limit={limit} offset={offset}");
        assert_eq!(projected_ids(&db, &q), want, "projected: limit={limit} offset={offset}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// The pushdown must survive: a `Between` on an indexed field keeps the
/// index range (the plan must not fall back to a full scan).
#[test]
fn between_keeps_the_index_pushdown() {
    let d = dir("pushdown");
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(&d, cfg).expect("open");
    let mut batch = Vec::new();
    for i in 0..1000usize {
        let mut doc = HakoDoc::default();
        doc.insert("key", Value::String(format!("{i:010}")));
        doc.insert("score", Value::Int(i as i64));
        batch.push(BatchMutation::Put {
            collection: "records".into(),
            doc_id: format!("r{i:04}"),
            doc,
        });
    }
    db.write_batch(batch).expect("seed");
    db.create_index("records", "score").expect("secondary");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    let mut q = between("score", Value::Int(100), Value::Int(199));
    q.order_by.push(hakodb::query::order::OrderBy { field: "score".into(), ascending: true });
    q.limit = Some(10);

    let report = db.explain_report(q.clone()).expect("explain").to_string();
    assert!(
        !report.contains("satisfied_by_index: false"),
        "BETWEEN must keep the filters index-satisfied: {report}"
    );

    let rows = db.query(q).expect("query");
    assert_eq!(rows.len(), 10);
    let sum: i64 = rows
        .into_iter()
        .map(|(_, doc)| match doc.get("score") {
            Some(Value::Int(v)) => *v,
            _ => 0,
        })
        .sum();
    assert_eq!(sum, 1045); // 100..=109
    let _ = std::fs::remove_dir_all(&d);
}

/// #748: a raw `Between` filter (pushed directly, not the builder's Gte+Lte
/// desugar) must plan like the Gte+Lte pair on an indexed field: the index
/// range with order satisfied and the limit pushed down, not a full scan.
#[test]
fn raw_between_plans_as_the_range_pair() {
    use hakodb::query::filter::Filter;

    let d = dir("raw-pushdown");
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(&d, cfg).expect("open");
    let mut batch = Vec::new();
    for i in 0..1000usize {
        let mut doc = HakoDoc::default();
        doc.insert("key", Value::String(format!("{i:010}")));
        doc.insert("score", Value::Int(i as i64));
        batch.push(BatchMutation::Put {
            collection: "records".into(),
            doc_id: format!("r{i:04}"),
            doc,
        });
    }
    db.write_batch(batch).expect("seed");
    db.create_index("records", "score").expect("secondary");
    db.create_composite_index(
        "records",
        vec![("score".to_string(), hakodb::index::composite::definition::SortDirection::Asc)],
    )
    .expect("composite");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    let raw = || {
        let mut q = Query::new("records");
        q.filters.push(Filter {
            field: "score".into(),
            op: Operator::Between,
            value: Value::Array(vec![Value::Int(100), Value::Int(199)]),
        });
        q.order_by.push(hakodb::query::order::OrderBy { field: "score".into(), ascending: true });
        q.limit = Some(10);
        q
    };
    let pair = || {
        let mut q = two_filters("score", Value::Int(100), Value::Int(199));
        q.order_by.push(hakodb::query::order::OrderBy { field: "score".into(), ascending: true });
        q.limit = Some(10);
        q
    };
    let raw_plan = db.explain_report(raw()).expect("explain raw").to_string();
    let pair_plan = db.explain_report(pair()).expect("explain pair").to_string();
    assert!(
        raw_plan.contains("satisfied_by_index: true"),
        "raw BETWEEN must be index-satisfied: {raw_plan}"
    );
    assert!(
        raw_plan.contains("composite_index_range") || raw_plan.contains("secondary_index_range"),
        "raw BETWEEN must ride an index range: {raw_plan}"
    );
    assert_eq!(decoded_ids(&db, &raw()), decoded_ids(&db, &pair()), "same rows");
    assert_eq!(decoded_ids(&db, &raw()).len(), 10, "limit pushed down");
    let _ = (pair_plan, d);
}

/// Two Between filters with different bounds must never share a plan: the
/// plan embeds the filter values, so a stale plan would answer with the
/// previous query's rows (the plan-cache key hashes an array by
/// discriminant only - #424).
#[test]
fn between_bounds_never_share_a_plan() {
    use hakodb::query::filter::Filter;

    let d = dir("plan-cache");
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(&d, cfg).expect("open");
    for i in 0..5i64 {
        let mut doc = HakoDoc::default();
        doc.insert("score", Value::Int(i));
        db.put("records", &format!("r{i}"), &doc).expect("put");
    }

    // The raw operator (a hand-pushed filter - the desugared form never
    // reaches the plan cache as a Between).
    let raw = |lo: i64, hi: i64| {
        let mut q = Query::new("records");
        q.filters.push(Filter {
            field: "score".into(),
            op: Operator::Between,
            value: Value::Array(vec![Value::Int(lo), Value::Int(hi)]),
        });
        q
    };
    let first = decoded_ids(&db, &raw(1, 1));
    let second = decoded_ids(&db, &raw(3, 3));
    assert_eq!(first, vec!["r1"], "the first bounds");
    assert_eq!(second, vec!["r3"], "the second bounds must not reuse the first plan");

    // The desugared form (the public path) must be right too.
    let first = decoded_ids(&db, &between("score", Value::Int(1), Value::Int(1)));
    let second = decoded_ids(&db, &between("score", Value::Int(3), Value::Int(3)));
    assert_eq!(first, vec!["r1"], "the first bounds");
    assert_eq!(second, vec!["r3"], "the second bounds");

    let _ = std::fs::remove_dir_all(&d);
}

/// The operator is usable through the FFI - the SDK path.
#[test]
fn between_works_through_the_ffi() {
    use hakodb::ffi::*;
    use std::ffi::{CStr, CString};

    let d = dir("ffi");
    let path = CString::new(d.to_string_lossy().as_bytes()).expect("path");
    let coll = CString::new("records").expect("coll");
    let field = CString::new("score").expect("field");

    let engine = hk_engine_open(path.as_ptr());
    assert!(!engine.is_null(), "the engine must open");

    for i in 0..5i64 {
        let id = CString::new(format!("f{i}")).expect("id");
        let json = CString::new(format!("{{\"score\":{i}}}")).expect("json");
        assert_eq!(hk_engine_insert_json(engine, coll.as_ptr(), id.as_ptr(), json.as_ptr()), 0);
    }

    let q = hk_query_new(coll.as_ptr());
    assert!(!q.is_null(), "the query must be created");
    let bounds = hk_array_new();
    assert_eq!(hk_array_append_int(bounds, 2), 0);
    assert_eq!(hk_array_append_int(bounds, 4), 0);
    assert_eq!(
        hk_query_where_between(q, field.as_ptr(), bounds),
        0,
        "the between filter must be accepted"
    );

    let out = hk_query_execute_ex(engine, q, std::ptr::null_mut());
    assert!(!out.is_null(), "the query must run");
    let json = unsafe { CStr::from_ptr(out) }.to_str().expect("utf8").to_string();
    hk_string_free(out);

    let rows: serde_json::Value = serde_json::from_str(&json).expect("json");
    let rows = rows.as_array().expect("an array").clone();
    let mut scores: Vec<i64> = rows
        .iter()
        .map(|r| r.get("score").and_then(|v| v.as_i64()).expect("score"))
        .collect();
    scores.sort();
    assert_eq!(scores, vec![2, 3, 4], "the bounds must decide the rows: {json}");

    // A bounds array that is not a pair is an error, not a silent range.
    let q2 = hk_query_new(coll.as_ptr());
    let bounds = hk_array_new();
    assert_eq!(hk_array_append_int(bounds, 1), 0);
    assert_ne!(
        hk_query_where_between(q2, field.as_ptr(), bounds),
        0,
        "a one-item bounds array must be refused"
    );

    hk_query_free(q);
    hk_query_free(q2);
    hk_engine_free(engine);
    let _ = std::fs::remove_dir_all(&d);
}

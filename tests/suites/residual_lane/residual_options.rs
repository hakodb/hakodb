//! Query-option audit for the non-indexed (residual) path (#399).
//!
//! The audit found one broken option: a projection made the fused residual
//! lane decline, so the page was materialised from every candidate (8x on the
//! harness' `full_scan_projected` shape). That fix is pinned in
//! `scan_fused_equiv.rs`.
//!
//! This file pins the REMAINING options on the same path - the one the
//! SDK/FFI path uses - so a later lane change cannot silently drop one:
//! range filters, cursor bounds, multi-field ORDER BY, aggregation, the raw
//! egress and a projected page on an index-satisfied lane.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::query::filter::Operator;
use hakodb::query::query::{AggregateOp, Query};

const DOCS: usize = 300;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-residual-opts-{}-{}-{}",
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

/// `key`, `tenant` and `score` are indexed; `name` and `rating` are NOT, so
/// a filter on them is a residual filter (the index cannot decide it).
fn seed(tag: &str) -> Hako {
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(dir(tag), cfg).expect("open");
    let mut batch = Vec::new();
    for i in 0..DOCS {
        let mut d = HakoDoc::default();
        d.insert("key", Value::String(format!("{:010}", i)));
        d.insert("name", Value::String(format!("name-{}", i % 25)));
        d.insert("rating", Value::Int((i % 100) as i64));
        d.insert("tenant", Value::String(format!("t{}", i % 5)));
        d.insert("score", Value::Int(i as i64));
        batch.push(BatchMutation::Put {
            collection: "records".into(),
            doc_id: format!("{:010}", i),
            doc: d,
        });
    }
    db.write_batch(batch).expect("seed");
    for f in ["key", "tenant", "score"] {
        db.create_index("records", f).expect("index");
    }
    while !db.is_indexes_ready() {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    db.await_quiescent(std::time::Duration::from_secs(10));
    db
}

fn ids(rows: &[(String, HakoDoc)]) -> Vec<String> {
    rows.iter().map(|(id, _)| id.clone()).collect()
}

/// A range filter on an unindexed field: the fused lane declines it (only a
/// byte-safe `Eq` is pre-verifiable), so the pointer path decides it. The
/// page must still be cut over MATCHES, not over scanned rows.
#[test]
fn range_filter_on_an_unindexed_field_pages_over_matches() {
    let db = seed("range");

    let all = ids(
        &db.query(
            Query::new("records")
                .where_filter("rating", Operator::Gte, Value::Int(90))
                .order_by("key", true)
                .limit(1000),
        )
        .expect("all"),
    );
    // rating = i % 100 >= 90 -> 10 of every 100 docs.
    assert_eq!(all.len(), DOCS / 10, "reference count");
    assert!(all.windows(2).all(|w| w[0] < w[1]), "scan order");

    for (offset, limit) in [(0usize, 1usize), (0, 10), (5, 10), (20, 20)] {
        let got = ids(
            &db.query(
                Query::new("records")
                    .where_filter("rating", Operator::Gte, Value::Int(90))
                    .order_by("key", true)
                    .offset(offset)
                    .limit(limit),
            )
            .expect("page"),
        );
        let expected: Vec<String> = all.iter().skip(offset).take(limit).cloned().collect();
        assert_eq!(got, expected, "offset={offset} limit={limit}");
    }
}

/// Cursor bounds on the residual path: the lane declines them, the cursor
/// contract stays with the cursor lane.
#[test]
fn cursor_bounds_on_the_residual_path() {
    let db = seed("cursor");

    let all = ids(
        &db.query(
            Query::new("records")
                .where_filter("name", Operator::Eq, Value::String("name-7".into()))
                .order_by("key", true)
                .limit(1000),
        )
        .expect("all"),
    );
    assert_eq!(all.len(), DOCS / 25);

    let bound = all[2].clone();
    let got = ids(
        &db.query(
            Query::new("records")
                .where_filter("name", Operator::Eq, Value::String("name-7".into()))
                .order_by("key", true)
                .start_after(vec![Value::String(bound.clone())])
                .limit(100),
        )
        .expect("cursor"),
    );
    let expected: Vec<String> = all.iter().filter(|k| *k > &bound).cloned().collect();
    assert_eq!(got, expected);
}

/// Multi-field ORDER BY on the residual path: the scan cannot satisfy the
/// order, so the page must be sorted by (score desc, key asc) - not left in
/// scan order.
#[test]
fn multi_field_order_by_on_the_residual_path() {
    let db = seed("multiorder");

    let rows = db
        .query(
            Query::new("records")
                .where_filter("name", Operator::Eq, Value::String("name-7".into()))
                .order_by("score", false)
                .order_by("key", true)
                .limit(100),
        )
        .expect("multi");
    assert_eq!(rows.len(), DOCS / 25);

    let seen: Vec<(i64, String)> = rows
        .iter()
        .map(|(id, doc)| {
            let score = doc
                .get("score")
                .and_then(|v| match v {
                    Value::Int(i) => Some(*i),
                    _ => None,
                })
                .expect("score");
            (score, id.clone())
        })
        .collect();
    let mut sorted = seen.clone();
    sorted.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    assert_eq!(seen, sorted, "rows must be ordered by score desc, key asc");
}

/// Aggregation over an unindexed filter: the aggregate lane must count the
/// MATCHES, not the scanned rows.
#[test]
fn aggregation_over_an_unindexed_filter() {
    let db = seed("agg");

    let out = db
        .execute_aggregation(
            Query::new("records")
                .where_filter("name", Operator::Eq, Value::String("name-7".into()))
                .aggregate(AggregateOp::Count)
                .aggregate(AggregateOp::Sum("score".into())),
        )
        .expect("agg");
    assert_eq!(out.get("count"), Some(&(DOCS as f64 / 25.0)));

    let expected_sum: f64 = (0..DOCS)
        .filter(|i| i % 25 == 7)
        .map(|i| i as f64)
        .sum();
    assert_eq!(out.get("sum_score"), Some(&expected_sum));
}

/// The raw egress on the residual path: it returns the STORED bytes of the
/// matches only - the same rows the decoded query returns.
#[test]
fn raw_egress_on_the_residual_path() {
    let db = seed("raw");

    let decoded = ids(
        &db.query(
            Query::new("records")
                .where_filter("name", Operator::Eq, Value::String("name-7".into()))
                .order_by("key", true)
                .limit(10),
        )
        .expect("decoded"),
    );
    let raw = db
        .query_raw(
            Query::new("records")
                .where_filter("name", Operator::Eq, Value::String("name-7".into()))
                .order_by("key", true)
                .limit(10),
        )
        .expect("raw");
    assert_eq!(
        raw.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(),
        decoded
    );
    for (id, bytes) in &raw {
        let doc = HakoDoc::decode(bytes).expect("decode raw bytes");
        let name = doc.get("name").expect("name");
        assert_eq!(name, &Value::String("name-7".into()), "id={id}");
    }
}

/// A projected page on an index-satisfied lane: the projection is the
/// contract there too.
#[test]
fn projected_page_on_an_index_satisfied_lane() {
    let db = seed("projected-indexed");

    let got = db
        .query(
            Query::new("records")
                .where_filter("tenant", Operator::Eq, Value::String("t1".into()))
                .order_by("key", true)
                .limit(5)
                .select("key")
                .select("score"),
        )
        .expect("projected");
    assert_eq!(got.len(), 5);
    for (_, doc) in &got {
        let fields: Vec<&str> = doc.fields.iter().map(|(k, _)| k.as_ref()).collect();
        assert_eq!(fields, vec!["key", "score"], "projected fields");
    }
}

/// #399 P0 (measured, not shipped - see the issue): the field walk stops as
/// soon as every predicate is satisfied. This pins the two contracts such a
/// walk MUST keep: the row may only match when EVERY predicate matches, and
/// a later duplicate field may still satisfy one.
///
/// The stored field order is the sorted name order, so `a` comes first, `y`
/// second and `z` last: a walk that stops at the first satisfied predicate
/// would drop the row.
#[test]
fn all_predicates_must_match_and_a_later_duplicate_may_match() {
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(dir("early-exit"), cfg).expect("open");

    let mut doc = HakoDoc::default();
    doc.insert("a", Value::String("A".into()));
    doc.insert("y", Value::String("Y".into()));
    doc.insert("z", Value::String("Z".into()));
    db.write_batch(vec![BatchMutation::Put {
        collection: "records".into(),
        doc_id: "d1".into(),
        doc: doc.clone(),
    }])
    .expect("seed");

    // A duplicate field: the first occurrence misses, the second matches.
    let mut dup = HakoDoc::default();
    dup.insert("a", Value::String("A".into()));
    dup.fields.push(("y".into(), Value::String("wrong".into())));
    dup.fields.push(("y".into(), Value::String("Y".into())));
    dup.insert("z", Value::String("Z".into()));
    db.write_batch(vec![BatchMutation::Put {
        collection: "records".into(),
        doc_id: "d2".into(),
        doc: dup,
    }])
    .expect("seed");

    db.create_index("records", "z").expect("index");
    while !db.is_indexes_ready() {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    db.await_quiescent(std::time::Duration::from_secs(5));

    let both = Query::new("records")
        .where_filter("a", Operator::Eq, Value::String("A".into()))
        .where_filter("y", Operator::Eq, Value::String("Y".into()))
        .order_by("z", true)
        .limit(10);
    let got = ids(&db.query(both).expect("both"));
    assert_eq!(got, vec!["d1".to_string(), "d2".to_string()], "both predicates");

    // Only the first predicate: the row matches (the walk may stop early).
    let one = Query::new("records")
        .where_filter("a", Operator::Eq, Value::String("A".into()))
        .order_by("z", true)
        .limit(10);
    let got = ids(&db.query(one).expect("one"));
    assert_eq!(got, vec!["d1".to_string(), "d2".to_string()], "one predicate");

    // A predicate that no field satisfies: the row must not match.
    let none = Query::new("records")
        .where_filter("a", Operator::Eq, Value::String("A".into()))
        .where_filter("y", Operator::Eq, Value::String("nope".into()))
        .order_by("z", true)
        .limit(10);
    let got = ids(&db.query(none).expect("none"));
    assert!(got.is_empty(), "unsatisfied predicate");
}

//! Equivalence for the composite covering aggregation lane.
//!
//! A predicate prefix plus the aggregate field in one composite index must
//! produce exactly the same values as scanning and aggregating the documents.
//! Shapes outside the gate keep the historical paths.

use std::collections::HashMap;

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::query::filter::Operator;
use hakodb::query::query::{AggregateOp, Query};

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-agg-cover-{}-{}-{}",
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

fn open(path: &std::path::Path, composite: bool) -> Hako {
    let cfg = HakoConfig {
        durability_mode: DurabilityMode::Manual,
        ..Default::default()
    };
    let db = Hako::open(path, cfg).expect("open");
    let mut batch = Vec::new();
    for i in 0..600usize {
        let mut doc = HakoDoc::default();
        doc.insert("category", Value::String(format!("cat-{}", i % 5)));
        doc.insert("tenant", Value::String(format!("t{:02}", i % 12)));
        doc.insert("score", Value::Int((i % 97) as i64));
        batch.push(BatchMutation::Put {
            collection: "records".into(),
            doc_id: format!("r{i:04}"),
            doc,
        });
    }
    db.write_batch(batch).expect("seed");
    if composite {
        db.create_composite_index(
            "records",
            vec![
                ("category".into(), hakodb::index::composite::definition::SortDirection::Asc),
                ("tenant".into(), hakodb::index::composite::definition::SortDirection::Asc),
                ("score".into(), hakodb::index::composite::definition::SortDirection::Asc),
            ],
        )
        .expect("composite");
    }
    while !db.is_indexes_ready() {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));
    db
}

fn base_query() -> Query {
    Query::new("records")
        .where_filter("category", Operator::Eq, Value::String("cat-1".into()))
        .where_filter("tenant", Operator::Eq, Value::String("t02".into()))
        .limit(1000)
}

fn reference_numbers(db: &Hako, query: &Query) -> Vec<f64> {
    db.query(query.clone())
        .expect("query")
        .into_iter()
        .filter_map(|(_, doc)| match doc.get("score") {
            Some(Value::Int(v)) => Some(*v as f64),
            Some(Value::Float(v)) => Some(*v),
            _ => None,
        })
        .collect()
}

fn expected(op: &AggregateOp, nums: &[f64]) -> Option<f64> {
    match op {
        AggregateOp::Count => Some(nums.len() as f64),
        AggregateOp::Sum(_) => Some(nums.iter().sum()),
        AggregateOp::Avg(_) => {
            if nums.is_empty() { None } else { Some(nums.iter().sum::<f64>() / nums.len() as f64) }
        }
        AggregateOp::Min(_) => nums.iter().copied().min_by(|a, b| a.partial_cmp(b).unwrap()),
        AggregateOp::Max(_) => nums.iter().copied().max_by(|a, b| a.partial_cmp(b).unwrap()),
        AggregateOp::CountDistinct(_) => None,
    }
}

fn run(db: &Hako, op: AggregateOp) -> HashMap<String, f64> {
    let mut query = base_query();
    query = query.aggregate(op);
    db.execute_aggregation(query)
        .expect("aggregate")
        .into_iter()
        .collect()
}

fn run_ops(db: &Hako, ops: Vec<AggregateOp>) -> HashMap<String, f64> {
    let mut query = base_query();
    for op in ops {
        query = query.aggregate(op);
    }
    db.execute_aggregation(query)
        .expect("aggregate")
        .into_iter()
        .collect()
}

#[test]
fn covering_aggregation_matches_scan() {
    let d = dir("cover");
    let db = open(&d, true);
    let nums = reference_numbers(&db, &base_query());
    assert!(!nums.is_empty());

    for op in [
        AggregateOp::Count,
        AggregateOp::Sum("score".into()),
        AggregateOp::Avg("score".into()),
        AggregateOp::Min("score".into()),
        AggregateOp::Max("score".into()),
    ] {
        let got = run(&db, op.clone());
        let key = match &op {
            AggregateOp::Count => "count".to_string(),
            AggregateOp::Sum(f) => format!("sum_{f}"),
            AggregateOp::Avg(f) => format!("avg_{f}"),
            AggregateOp::Min(f) => format!("min_{f}"),
            AggregateOp::Max(f) => format!("max_{f}"),
            AggregateOp::CountDistinct(f) => format!("count_distinct_{f}"),
        };
        match expected(&op, &nums) {
            Some(want) => assert!((got.get(&key).copied().unwrap_or(f64::NAN) - want).abs() < 1e-9,
                "op={op:?} got={got:?} want={want}"),
            None => assert!(!got.contains_key(&key), "op={op:?} got={got:?}"),
        }
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn multi_op_covering_matches_reference() {
    let d = dir("multi");
    let db = open(&d, true);
    let nums = reference_numbers(&db, &base_query());
    assert!(!nums.is_empty());

    let combos: Vec<Vec<AggregateOp>> = vec![
        vec![AggregateOp::Count, AggregateOp::Sum("score".into())],
        vec![
            AggregateOp::Count,
            AggregateOp::Sum("score".into()),
            AggregateOp::Avg("score".into()),
            AggregateOp::Min("score".into()),
            AggregateOp::Max("score".into()),
        ],
    ];
    for ops in combos {
        let got = run_ops(&db, ops.clone());
        for op in &ops {
            let key = match op {
                AggregateOp::Count => "count".to_string(),
                AggregateOp::Sum(f) => format!("sum_{f}"),
                AggregateOp::Avg(f) => format!("avg_{f}"),
                AggregateOp::Min(f) => format!("min_{f}"),
                AggregateOp::Max(f) => format!("max_{f}"),
                AggregateOp::CountDistinct(f) => format!("count_distinct_{f}"),
            };
            let want = expected(op, &nums).expect("multi-op fixture has values");
            assert!((got.get(&key).copied().unwrap_or(f64::NAN) - want).abs() < 1e-9,
                "ops={ops:?} key={key} got={got:?} want={want}");
        }
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn non_covering_shape_is_unchanged() {
    let d = dir("declined");
    let db = open(&d, false);
    let nums = reference_numbers(&db, &base_query());
    let got = run(&db, AggregateOp::Sum("score".into()));
    let want: f64 = nums.iter().sum();
    assert!((got.get("sum_score").copied().unwrap_or(f64::NAN) - want).abs() < 1e-9);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn covering_aggregation_decodes_desc_target() {
    use hakodb::index::composite::definition::SortDirection;

    let d = dir("desc-target");
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(&d, cfg).expect("open");
    let mut batch = Vec::new();
    for i in 0..200usize {
        let mut doc = HakoDoc::default();
        doc.insert("category", Value::String(format!("cat-{}", i % 5)));
        doc.insert("tenant", Value::String(format!("t{:02}", i % 12)));
        doc.insert("score", Value::Int((i % 97) as i64));
        batch.push(BatchMutation::Put {
            collection: "records".into(),
            doc_id: format!("r{i:04}"),
            doc,
        });
    }
    db.write_batch(batch).expect("seed");
    db.create_composite_index(
        "records",
        vec![
            ("category".into(), SortDirection::Asc),
            ("tenant".into(), SortDirection::Asc),
            ("score".into(), SortDirection::Desc),
        ],
    ).expect("composite");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    let nums = reference_numbers(&db, &base_query());
    let got = run_ops(&db, vec![
        AggregateOp::Count,
        AggregateOp::Sum("score".into()),
        AggregateOp::Min("score".into()),
        AggregateOp::Max("score".into()),
    ]);
    assert_eq!(got.get("count").copied(), Some(nums.len() as f64));
    assert!((got["sum_score"] - nums.iter().sum::<f64>()).abs() < 1e-9);
    assert!((got["min_score"] - nums.iter().copied().min_by(|a, b| a.partial_cmp(b).unwrap()).unwrap()).abs() < 1e-9);
    assert!((got["max_score"] - nums.iter().copied().max_by(|a, b| a.partial_cmp(b).unwrap()).unwrap()).abs() < 1e-9);
    let _ = std::fs::remove_dir_all(&d);
}

// #721: SUM/AVG must be counted ONCE per document when several ops share
// the same field on the covering path. The covering lane needs secondary
// indexes on the Eq filter fields (Step A) plus the composite holding the
// aggregate field - build both, then compare against the document sweep.
#[test]
fn the_covering_path_counts_each_op_once_when_ops_share_a_field() {
    use hakodb::index::composite::definition::SortDirection;
    let d = dir("multi-same-field");
    let cfg = HakoConfig {
        durability_mode: DurabilityMode::Manual,
        ..Default::default()
    };
    let db = Hako::open(&d, cfg).expect("open");
    let mut batch = Vec::new();
    for i in 0..600usize {
        let mut doc = HakoDoc::default();
        doc.insert("category", Value::String(format!("cat-{}", i % 5)));
        doc.insert("tenant", Value::String(format!("t{:02}", i % 12)));
        doc.insert("score", Value::Int((i % 97) as i64));
        batch.push(BatchMutation::Put {
            collection: "records".into(),
            doc_id: format!("r{i:04}"),
            doc,
        });
    }
    db.write_batch(batch).expect("seed");
    db.create_index("records", "category").expect("idx category");
    db.create_index("records", "tenant").expect("idx tenant");
    db.create_composite_index(
        "records",
        vec![
            ("category".into(), SortDirection::Asc),
            ("tenant".into(), SortDirection::Asc),
            ("score".into(), SortDirection::Asc),
        ],
    )
    .expect("composite");
    while !db.is_indexes_ready() {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    let nums = reference_numbers(&db, &base_query());
    assert!(!nums.is_empty());

    // The document-sweep path is the truth: the same query with no covering
    // index in play (the sweep is what the slow path folds once per doc).
    let truth_sum: f64 = nums.iter().sum();
    let truth_avg = truth_sum / nums.len() as f64;
    let truth_min = nums.iter().copied().min_by(|a, b| a.partial_cmp(b).unwrap()).unwrap();
    let truth_max = nums.iter().copied().max_by(|a, b| a.partial_cmp(b).unwrap()).unwrap();

    for ops in [
        vec![AggregateOp::Count, AggregateOp::Sum("score".into())],
        vec![
            AggregateOp::Count,
            AggregateOp::Min("score".into()),
            AggregateOp::Max("score".into()),
        ],
        vec![
            AggregateOp::Count,
            AggregateOp::Sum("score".into()),
            AggregateOp::Min("score".into()),
            AggregateOp::Max("score".into()),
        ],
        vec![
            AggregateOp::Count,
            AggregateOp::Avg("score".into()),
            AggregateOp::Min("score".into()),
            AggregateOp::Max("score".into()),
        ],
    ] {
        let got = run_ops(&db, ops.clone());
        assert_eq!(got.get("count").copied(), Some(nums.len() as f64), "ops={ops:?}");
        if ops.iter().any(|o| matches!(o, AggregateOp::Sum(_))) {
            let sum = got.get("sum_score").copied().unwrap_or(f64::NAN);
            assert!((sum - truth_sum).abs() < 1e-6, "ops={ops:?} sum_score={sum} want={truth_sum}");
        }
        if ops.iter().any(|o| matches!(o, AggregateOp::Avg(_))) {
            let avg = got.get("avg_score").copied().unwrap_or(f64::NAN);
            assert!((avg - truth_avg).abs() < 1e-6, "ops={ops:?} avg_score={avg} want={truth_avg}");
        }
        if ops.iter().any(|o| matches!(o, AggregateOp::Min(_))) {
            let min = got.get("min_score").copied().unwrap_or(f64::NAN);
            assert!((min - truth_min).abs() < 1e-9, "ops={ops:?} min_score={min} want={truth_min}");
        }
        if ops.iter().any(|o| matches!(o, AggregateOp::Max(_))) {
            let max = got.get("max_score").copied().unwrap_or(f64::NAN);
            assert!((max - truth_max).abs() < 1e-9, "ops={ops:?} max_score={max} want={truth_max}");
        }
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// #779: a FILTERED composite index only holds its predicate's documents -
/// it must not answer the unfiltered COUNT/SUM for an Eq prefix (the old
/// gate required a secondary lookup first; the covering lane now runs
/// before it, so the guard is load-bearing).
#[test]
fn filtered_composite_does_not_answer_the_unfiltered_aggregation() {
    use hakodb::index::composite::definition::SortDirection;
    use hakodb::query::filter::{Filter, FilterGroup, FilterLogic};

    let d = dir("filtered");
    let cfg = HakoConfig {
        durability_mode: DurabilityMode::Manual,
        ..Default::default()
    };
    let db = Hako::open(&d, cfg).expect("open");
    let mut batch = Vec::new();
    for i in 0..300usize {
        let mut doc = HakoDoc::default();
        doc.insert("category", Value::String(format!("cat-{}", i % 5)));
        doc.insert("score", Value::Int((i % 97) as i64));
        batch.push(BatchMutation::Put {
            collection: "records".into(),
            doc_id: format!("r{i:04}"),
            doc,
        });
    }
    db.write_batch(batch).expect("seed");
    db.create_composite_index_ex(
        "records",
        vec![
            ("category".into(), SortDirection::Asc),
            ("score".into(), SortDirection::Asc),
        ],
        false,
        true,
        Some(FilterGroup {
            logic: FilterLogic::And,
            filters: vec![Filter {
                field: "category".into(),
                op: Operator::Eq,
                value: Value::String("cat-1".into()),
            }],
        }),
    )
    .expect("filtered composite");
    while !db.is_indexes_ready() {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    // Query a DIFFERENT category: the filtered tree holds no cat-0 rows.
    let q = Query::new("records")
        .where_filter("category", Operator::Eq, Value::String("cat-0".into()));
    let sweep = db.query(q.clone()).expect("sweep");
    let want_count = sweep.len() as f64;
    let want_sum: f64 = sweep
        .iter()
        .filter_map(|(_, doc)| match doc.get("score") {
            Some(Value::Int(v)) => Some(*v as f64),
            _ => None,
        })
        .sum();
    let mut agg_q = q;
    agg_q = agg_q.aggregate(AggregateOp::Count);
    agg_q = agg_q.aggregate(AggregateOp::Sum("score".into()));
    let got = db.execute_aggregation(agg_q).expect("aggregate");
    assert_eq!(got.get("count").copied(), Some(want_count), "count must match the sweep");
    assert!(
        (got.get("sum_score").copied().unwrap_or(f64::NAN) - want_sum).abs() < 1e-9,
        "sum must match the sweep"
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// #779: a sparse composite drops documents missing an indexed field; the
/// covering COUNT/SUM must see every document in the Eq prefix, so the lane
/// declines unless the tree covers the whole collection.
#[test]
fn sparse_composite_partial_coverage_declines_the_aggregation() {
    use hakodb::index::composite::definition::SortDirection;
    let d = dir("sparse-partial");
    let cfg = HakoConfig {
        durability_mode: DurabilityMode::Manual,
        ..Default::default()
    };
    let db = Hako::open(&d, cfg).expect("open");
    let mut batch = Vec::new();
    for i in 0..200usize {
        let mut doc = HakoDoc::default();
        doc.insert("category", Value::String("cat-1".into()));
        if i % 2 == 0 {
            doc.insert("score", Value::Int(i as i64));
        }
        batch.push(BatchMutation::Put {
            collection: "records".into(),
            doc_id: format!("r{i:04}"),
            doc,
        });
    }
    db.write_batch(batch).expect("seed");
    db.create_index("records", "category").expect("secondary");
    db.create_composite_index(
        "records",
        vec![
            ("category".into(), SortDirection::Asc),
            ("score".into(), SortDirection::Asc),
        ],
    )
    .expect("composite");
    while !db.is_indexes_ready() {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    let q = Query::new("records")
        .where_filter("category", Operator::Eq, Value::String("cat-1".into()));
    let want_count = db.query(q.clone()).expect("sweep").len() as f64;
    let want_sum: f64 = (0..200usize).step_by(2).map(|i| i as f64).sum();
    let mut agg_q = q;
    agg_q = agg_q.aggregate(AggregateOp::Count);
    agg_q = agg_q.aggregate(AggregateOp::Sum("score".into()));
    let got = db.execute_aggregation(agg_q).expect("aggregate");
    assert_eq!(got.get("count").copied(), Some(want_count), "count sees docs missing score");
    assert!(
        (got.get("sum_score").copied().unwrap_or(f64::NAN) - want_sum).abs() < 1e-9,
        "sum sees every score"
    );
    let _ = std::fs::remove_dir_all(&d);
}

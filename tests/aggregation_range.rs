//! #543 (study #407 G3): the index-only aggregation over a **range**
//! filter on the aggregate's own field.
//!
//! The index's posting lists are the buckets: a `Gte` filter on `n`
//! selects the buckets whose key is in the range, and `Sum`/`Avg`/
//! `Min`/`Max` over `n` folds exactly those buckets - no document is read.
//!
//! The contract the tests pin: the indexed answer is the **scan's**
//! answer. The scan is the reference (it is the semantic comparison), and
//! the index may only answer when it can prove the same row set.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use hashbrown::HashMap;

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::query::filter::Operator;
use hakodb::query::query::{AggregateOp, Query};

fn cfg() -> HakoConfig {
    HakoConfig {
        durability_mode: DurabilityMode::Manual,
        ..Default::default()
    }
}

fn open(label: &str) -> (PathBuf, Hako) {
    let dir = std::env::temp_dir().join(format!(
        "hako-agg-range-{label}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let db = Hako::open(&dir, cfg()).expect("open");
    (dir, db)
}

fn wait_indexes(db: &Hako) {
    let t0 = Instant::now();
    while db.quiescence_status().index_backfills > 0 {
        assert!(
            t0.elapsed() < Duration::from_secs(60),
            "index backfill never drains"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn agg(db: &Hako, q: Query) -> HashMap<String, f64> {
    db.execute_aggregation(q).expect("aggregate")
}

/// The docs: `n` = 0..count, plus the extra fields a case needs.
fn seed(db: &Hako, collection: &str, count: i64) {
    let batch: Vec<_> = (0..count)
        .map(|i| {
            let mut d = HakoDoc::default();
            d.insert("n", Value::Int(i));
            BatchMutation::Put {
                collection: collection.into(),
                doc_id: format!("d{i:05}"),
                doc: d,
            }
        })
        .collect();
    db.write_batch(batch).expect("seed");
}

/// The same collection, one database with the index and one without: the
/// scan (no index) is the reference.
fn pair(count: i64) -> (PathBuf, Hako, PathBuf, Hako) {
    let (dir_scan, scan) = open("scan");
    let (dir_idx, idx) = open("idx");
    seed(&scan, "c", count);
    seed(&idx, "c", count);
    (dir_scan, scan, dir_idx, idx)
}

/// The range aggregate over the indexed database and over the scan one:
/// they must agree.
#[test]
fn a_sum_over_a_range_filter_is_the_scan_s_answer() {
    let (dir_scan, scan, dir_idx, idx) = pair(100);
    idx.create_index("c", "n").expect("index");
    wait_indexes(&idx);

    for (op, bound) in [
        (Operator::Gte, Value::Int(50)),
        (Operator::Gt, Value::Int(50)),
        (Operator::Lt, Value::Int(50)),
        (Operator::Lte, Value::Int(50)),
    ] {
        let q = |db_op: AggregateOp| {
            Query::new("c")
                .where_filter("n", op, bound.clone())
                .aggregate(db_op)
        };
        for db_op in [
            AggregateOp::Count,
            AggregateOp::Sum("n".into()),
            AggregateOp::Avg("n".into()),
            AggregateOp::Min("n".into()),
            AggregateOp::Max("n".into()),
        ] {
            let indexed = agg(&idx, q(db_op.clone()));
            let truth = agg(&scan, q(db_op.clone()));
            assert_eq!(
                indexed, truth,
                "the indexed answer must be the scan's answer ({op:?} {db_op:?})"
            );
        }
    }
    let _ = (dir_scan, dir_idx);
}

/// The range filter's own semantics: the count is the rows in the range.
#[test]
fn a_count_over_a_range_filter_counts_the_range() {
    let (dir_scan, scan, dir_idx, idx) = pair(100);
    idx.create_index("c", "n").expect("index");
    wait_indexes(&idx);

    let q = || {
        Query::new("c")
            .where_filter("n", Operator::Gte, Value::Int(50))
            .aggregate(AggregateOp::Count)
    };
    assert_eq!(agg(&idx, q())["count"], 50.0);
    assert_eq!(agg(&scan, q())["count"], 50.0);
    let _ = (dir_scan, dir_idx);
}

/// The safety rule: the index's key domain is type-tagged, but the scan's
/// truth is the semantic comparison, which bridges the types. A field
/// that holds both a number and a numeric string must NOT be answered
/// from the index - the string row matches the range (the numeric
/// bridge) and the index's range would miss it.
#[test]
fn a_mixed_type_field_falls_back_to_the_scan() {
    let (dir_scan, scan, dir_idx, idx) = pair(100);

    // One extra row whose `n` is a numeric STRING: the semantic compare
    // says it is in the range (`"70" >= 50`).
    for db in [&scan, &idx] {
        let mut d = HakoDoc::default();
        d.insert("n", Value::String("70".into()));
        db.put_owned("c", "stray", d).expect("put");
    }
    idx.create_index("c", "n").expect("index");
    wait_indexes(&idx);

    let q = || {
        Query::new("c")
            .where_filter("n", Operator::Gte, Value::Int(50))
            .aggregate(AggregateOp::Count)
    };
    let indexed = agg(&idx, q());
    let truth = agg(&scan, q());
    assert_eq!(
        indexed, truth,
        "the mixed-type field must not be answered from the index's range"
    );
    // The scan's truth: the string row matches the range.
    assert_eq!(truth["count"], 51.0);
    let _ = (dir_scan, dir_idx);
}

/// The `Sum` over a mixed-type field: the string row matches the filter
/// but contributes no number (the numeric read skips it) - the two paths
/// must still agree.
#[test]
fn a_sum_over_a_mixed_type_field_falls_back_to_the_scan() {
    let (dir_scan, scan, dir_idx, idx) = pair(100);
    for db in [&scan, &idx] {
        let mut d = HakoDoc::default();
        d.insert("n", Value::String("70".into()));
        db.put_owned("c", "stray", d).expect("put");
    }
    idx.create_index("c", "n").expect("index");
    wait_indexes(&idx);

    let q = || {
        Query::new("c")
            .where_filter("n", Operator::Gte, Value::Int(50))
            .aggregate(AggregateOp::Sum("n".into()))
    };
    assert_eq!(agg(&idx, q()), agg(&scan, q()));
    let _ = (dir_scan, dir_idx);
}

/// A range filter on ANOTHER field than the aggregate is not this lane's
/// shape: the answer must still be the scan's.
#[test]
fn a_range_filter_on_another_field_is_the_scan_s_answer() {
    let (dir_scan, scan, dir_idx, idx) = pair(100);
    for db in [&scan, &idx] {
        let batch: Vec<_> = (0..100)
            .map(|i| {
                let mut d = HakoDoc::default();
                d.insert("n", Value::Int(i));
                d.insert("m", Value::Int(i * 2));
                BatchMutation::Put {
                    collection: "c".into(),
                    doc_id: format!("m{i:05}"),
                    doc: d,
                }
            })
            .collect();
        db.write_batch(batch).expect("seed");
    }
    idx.create_index("c", "m").expect("index");
    wait_indexes(&idx);

    let q = || {
        Query::new("c")
            .where_filter("m", Operator::Gte, Value::Int(100))
            .aggregate(AggregateOp::Count)
    };
    assert_eq!(agg(&idx, q()), agg(&scan, q()));
    let _ = (dir_scan, dir_idx);
}

/// A Float field is NOT the index-only lane: the index's Float order is
/// the IEEE **total** order (NaN above every number, `-0.0` below `0.0`)
/// while the scan's is the **partial** order (`-0.0 == 0.0`, NaN matches
/// nothing). The answer must be the scan's - and the scan's count pins
/// the semantic truth the index's range would miss.
#[test]
fn a_float_field_falls_back_to_the_scan() {
    let (dir_scan, scan, dir_idx, idx) = pair(0);
    for db in [&scan, &idx] {
        let batch: Vec<_> = [0.0f64, -0.0, 70.0]
            .into_iter()
            .enumerate()
            .map(|(i, v)| {
                let mut d = HakoDoc::default();
                d.insert("n", Value::Float(v));
                BatchMutation::Put {
                    collection: "c".into(),
                    doc_id: format!("f{i}"),
                    doc: d,
                }
            })
            .collect();
        db.write_batch(batch).expect("seed");
    }
    idx.create_index("c", "n").expect("index");
    wait_indexes(&idx);

    let q = || {
        Query::new("c")
            .where_filter("n", Operator::Gte, Value::Float(0.0))
            .aggregate(AggregateOp::Count)
    };
    // The semantic truth: `-0.0 >= 0.0` (they are equal), so all three
    // rows are in the range - the index's total order would drop `-0.0`.
    assert_eq!(agg(&scan, q())["count"], 3.0);
    assert_eq!(agg(&idx, q()), agg(&scan, q()));
    let _ = (dir_scan, dir_idx);
}

/// A paged query is not the lane's shape: the sweep answers a PAGE (the
/// limit cuts the match set), the index's range is the whole range.
#[test]
fn a_limited_range_aggregation_is_the_scan_s_answer() {
    let (dir_scan, scan, dir_idx, idx) = pair(100);
    idx.create_index("c", "n").expect("index");
    wait_indexes(&idx);

    let q = || {
        let mut q = Query::new("c")
            .where_filter("n", Operator::Gte, Value::Int(50))
            .aggregate(AggregateOp::Count);
        q.limit = Some(3);
        q
    };
    assert_eq!(agg(&idx, q()), agg(&scan, q()));
    let _ = (dir_scan, dir_idx);
}

//! #570: the aggregation fast path must not answer from ONE exact key when
//! the indexed field holds the numeric **String** spelling of the filter's
//! value.
//!
//! The fast path probes the filter's own key (e.g. `Int(5)`) and folds that
//! posting list, while the semantic compare parses a numeric String: a
//! stored `String("5")` matches an `Eq Int(5)` filter - and the ordinary
//! query lane finds it (the union probes every canonical alternative). The
//! aggregate must be the sweep's aggregate.
//!
//! The clean shape (an index that holds one spelling) must keep the fast
//! path.

use std::path::PathBuf;
use std::time::Duration;

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::query::filter::Operator;
use hakodb::query::query::{AggregateOp, Query};

fn cfg() -> HakoConfig {
    HakoConfig {
        durability_mode: DurabilityMode::Manual,
        ..Default::default()
    }
}

fn open(tag: &str) -> (PathBuf, Hako) {
    let dir = std::env::temp_dir().join(format!(
        "hako-570-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let db = Hako::open(&dir, cfg()).expect("open");
    (dir, db)
}

/// The mixed field: an `Int(5)` and the same number as a `String("5")`.
/// The clean field: only Ints.
fn seed(db: &Hako, mixed: bool) {
    let rows: Vec<(&str, Value)> = if mixed {
        vec![
            ("i5", Value::Int(5)),
            ("s5", Value::String("5".into())),
            ("i9", Value::Int(9)),
        ]
    } else {
        vec![("i5", Value::Int(5)), ("i9", Value::Int(9))]
    };
    for (id, score) in rows {
        let mut d = HakoDoc::default();
        d.insert("score", score);
        db.put("recs", id, &d).expect("put");
    }
}

fn engine(tag: &str, mixed: bool, indexed: bool) -> (PathBuf, Hako) {
    let (dir, db) = open(tag);
    seed(&db, mixed);
    if indexed {
        db.create_index("recs", "score").expect("index");
        assert!(
            db.await_quiescent(Duration::from_secs(60)),
            "the engine never went quiescent"
        );
    }
    (dir, db)
}

fn eq(value: Value) -> Query {
    Query::new("recs").where_filter("score", Operator::Eq, value)
}

fn count(db: &Hako, value: Value) -> f64 {
    db.execute_aggregation(eq(value).aggregate(AggregateOp::Count))
        .expect("aggregate")
        .get("count")
        .copied()
        .unwrap_or(-1.0)
}

fn sum(db: &Hako, value: Value) -> f64 {
    db.execute_aggregation(eq(value).aggregate(AggregateOp::Sum("score".into())))
        .expect("aggregate")
        .get("sum_score")
        .copied()
        .unwrap_or(-1.0)
}

fn min(db: &Hako, value: Value) -> f64 {
    db.execute_aggregation(eq(value).aggregate(AggregateOp::Min("score".into())))
        .expect("aggregate")
        .get("min_score")
        .copied()
        .unwrap_or(-1.0)
}

/// The mixed field: the aggregate must be the sweep's aggregate, for both
/// spellings of the filter.
#[test]
fn the_aggregate_over_a_numeric_string_field_matches_the_sweep() {
    let (dm, mixed_db) = engine("mixed", true, true);
    let (ds, scan_db) = engine("scan", true, false);

    for value in [Value::Int(5), Value::String("5".into())] {
        assert_eq!(
            count(&scan_db, value.clone()),
            2.0,
            "the sweep's truth: the Int(5) and the String(\"5\") rows match"
        );
        assert_eq!(
            count(&mixed_db, value.clone()),
            count(&scan_db, value.clone()),
            "the indexed COUNT must match the sweep's for {:?}",
            value
        );
        assert_eq!(
            sum(&mixed_db, value.clone()),
            sum(&scan_db, value.clone()),
            "the indexed SUM must match the sweep's for {:?}",
            value
        );
        assert_eq!(
            min(&mixed_db, value.clone()),
            min(&scan_db, value.clone()),
            "the indexed MIN must match the sweep's for {:?}",
            value
        );
        // The truth: both rows match, but only the Int one carries a
        // number, so the sum and the min are the Int's.
        assert_eq!(sum(&scan_db, value.clone()), 5.0, "the sweep's truth");
        assert_eq!(min(&scan_db, value.clone()), 5.0, "the sweep's truth");
    }

    let _ = std::fs::remove_dir_all(&dm);
    let _ = std::fs::remove_dir_all(&ds);
}

/// The clean shape: an index that holds one spelling keeps the fast path
/// and the same answer.
#[test]
fn the_clean_numeric_field_keeps_the_fast_path() {
    let (dc, clean_db) = engine("clean", false, true);
    let (ds, scan_db) = engine("clean-scan", false, false);

    assert_eq!(count(&scan_db, Value::Int(5)), 1.0, "the sweep's truth");
    assert_eq!(
        count(&clean_db, Value::Int(5)),
        1.0,
        "an Int-only field must keep the fast path's answer"
    );
    assert_eq!(sum(&clean_db, Value::Int(5)), 5.0);

    let _ = std::fs::remove_dir_all(&dc);
    let _ = std::fs::remove_dir_all(&ds);
}

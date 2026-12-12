//! #555: the aggregation fast path must **decline** an `elemMatch`.
//!
//! The index-only aggregation answers from the index's posting lists: the
//! `Eq` filters' intersection is the row set, and the aggregate folds it.
//! An `elemMatch` is a **matcher pass** - the index cannot answer it (the
//! element check runs on the candidates the scan yields), so the fast path
//! must not run with one.
//!
//! The guard refused an OR group (#503) and a NOT group (#503), but not an
//! `elemMatch`: the `COUNT` arm then took the `plan.filters.is_empty()`
//! branch - `storage.count_prefix("")`, the **collection's** live count -
//! and the `SUM`/`MIN`/`MAX` arms folded the index's buckets, ignoring the
//! element check.
//!
//! The contract the tests pin: the aggregate is the **matching rows'**
//! aggregate - the same rows the query lane answers.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use hashbrown::HashMap;

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::query::filter::{Filter, Operator};
use hakodb::query::query::{AggregateOp, Query};

const ROWS: i64 = 10;

fn cfg() -> HakoConfig {
    HakoConfig {
        durability_mode: DurabilityMode::Manual,
        ..Default::default()
    }
}

fn open(tag: &str) -> (PathBuf, Hako) {
    let dir = std::env::temp_dir().join(format!(
        "hako-agg-elemmatch-{tag}-{}-{}",
        std::process::id(),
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
        assert!(t0.elapsed() < Duration::from_secs(60), "index backfill never drains");
        std::thread::sleep(Duration::from_millis(5));
    }
    // The index-only aggregation refuses to answer while an index update is
    // in flight (`index_update_in_flight`) - the queue must be drained, or
    // the fast path would decline for the wrong reason.
    assert!(
        db.await_quiescent(Duration::from_secs(60)),
        "the index queue never drained"
    );
}

/// Ten documents: `score = i` and `tags = [{ v: Bool(i is even) }]`.
fn seed(db: &Hako) {
    let batch: Vec<_> = (0..ROWS)
        .map(|i| {
            let mut d = HakoDoc::default();
            d.insert("score", Value::Int(i));
            d.insert(
                "tags",
                Value::Array(vec![Value::Map(vec![(
                    "v".into(),
                    Value::Bool(i % 2 == 0),
                )])]),
            );
            BatchMutation::Put {
                collection: "c".into(),
                doc_id: format!("d{i:02}"),
                doc: d,
            }
        })
        .collect();
    db.write_batch(batch).expect("seed");
}

/// The query: the rows whose `tags` array holds an element with `v == true`.
fn matching(q: Query) -> Query {
    q.elem_match(
        "tags",
        vec![Filter { field: "v".into(), op: Operator::Eq, value: Value::Bool(true) }],
    )
}

fn agg(db: &Hako, q: Query) -> HashMap<String, f64> {
    db.execute_aggregation(q).expect("aggregate")
}

/// The truth: the rows the **query** lane answers (the matcher is the
/// semantic truth).
fn truth_ids(db: &Hako) -> Vec<String> {
    db.query(matching(Query::new("c")))
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

/// The `COUNT` of an `elemMatch` is the matching rows' count - not the
/// collection's live count.
#[test]
fn the_count_of_an_elem_match_is_the_matching_rows_count() {
    let (dir, db) = open("count");
    seed(&db);
    wait_indexes(&db);

    let ids = truth_ids(&db);
    assert_eq!(ids.len(), 5, "half the rows carry the element");

    let res = agg(&db, matching(Query::new("c")).aggregate(AggregateOp::Count));
    assert_eq!(
        res.get("count").copied(),
        Some(ids.len() as f64),
        "the COUNT must be the matching rows' count"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The same with a **secondary index** on the aggregate's field: the fast
/// path would fold the index's buckets, and it must not run with an
/// `elemMatch`.
#[test]
fn the_sum_of_an_elem_match_is_the_matching_rows_sum() {
    let (dir, db) = open("sum");
    seed(&db);
    db.create_index("c", "score").expect("index");
    wait_indexes(&db);

    let ids = truth_ids(&db);
    let want: f64 = ids
        .iter()
        .map(|id| id.trim_start_matches('d').parse::<f64>().unwrap())
        .sum();

    let res = agg(
        &db,
        matching(Query::new("c")).aggregate(AggregateOp::Sum("score".into())),
    );
    assert_eq!(
        res.get("sum_score").copied(),
        Some(want),
        "the SUM must be the matching rows' sum"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// An `elemMatch` **and** an ordinary filter: the aggregate is the
/// intersection's aggregate.
#[test]
fn an_elem_match_with_a_filter_aggregates_the_intersection() {
    let (dir, db) = open("both");
    seed(&db);
    db.create_index("c", "score").expect("index");
    wait_indexes(&db);
    let q = || {
        matching(Query::new("c").where_filter("score", Operator::Eq, Value::Int(7)))
    };
    let ids = db.query(q()).expect("query").into_iter().map(|(id, _)| id).collect::<Vec<_>>();
    assert!(ids.is_empty(), "the row 7 carries v = false: no row matches both");

    let res = agg(&db, q().aggregate(AggregateOp::Count));
    assert_eq!(
        res.get("count").copied(),
        Some(ids.len() as f64),
        "the COUNT must be the intersection's count"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

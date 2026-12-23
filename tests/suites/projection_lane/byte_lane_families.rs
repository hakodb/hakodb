//! #580 (#407 G8): the byte lane admits the four families the byte key
//! alone cannot decide - the **dotted path**, **`id`**, **`_time`** and the
//! **`Float`** value.
//!
//! Each family has its own deciding pass (the Map descent, the header
//! metadata, the semantic comparator), so the predicate keeps an **empty
//! slot** and the matcher decides it. Before this round the lane refused the
//! whole list and every candidate was materialised and decoded.
//!
//! The lane is an optimization: its page must be row-for-row what the
//! materialising lane answers. The reference here is the **truth computed in
//! Rust** from the seeded rows - the engine's own lanes are not the
//! reference. The page's ORDER matters: the plan is an index scan on `seq`
//! plus the residual matcher, and the posting list is walked in ascending
//! `seq` - which is the ascending doc id.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::query::executor::executor::residual_parallel_runs;
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

const COLL: &str = "recs";
const ROWS: usize = 600;
const HALF: usize = ROWS / 2;

/// The firing counter is process-wide - serialize the tests that read it.
fn serial() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-g8-{}-{}-{}",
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

fn id(i: usize) -> String {
    format!("r{i:06}")
}

/// `profile.city` is "Bandung" on every third row. `score` is a Float
/// (1.5 / 2.5). `ratio` holds the two Float traps: a `-0.0` (the byte form
/// differs from `0.0` although the values are equal) and an `Int(7)` (the
/// numeric cross-type rule: `7 == 7.0`).
fn doc(i: usize) -> HakoDoc {
    let mut d = HakoDoc::default();
    d.insert("seq", Value::String(id(i)));
    d.insert(
        "profile",
        Value::Map(vec![(
            Arc::from("city"),
            Value::String(if i.is_multiple_of(3) { "Bandung" } else { "Jakarta" }.into()),
        )]),
    );
    d.insert("score", Value::Float(if i.is_multiple_of(3) { 1.5 } else { 2.5 }));
    let ratio = match i {
        0 => Value::Float(-0.0),
        1 => Value::Float(0.0),
        2 => Value::Int(7),
        _ => Value::Float(9.0),
    };
    d.insert("ratio", ratio);
    d
}

/// Two batches: the engine stamps `_time` per batch (the write clock, in
/// micros), so the two halves carry different stamps. The clock's
/// granularity is coarse (15.6 ms on Windows), so the batches are spaced.
fn seed(tag: &str) -> Hako {
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    cfg.background_maintenance = false;
    let db = Hako::open(dir(tag), cfg).expect("open");
    for half in 0..2 {
        let batch: Vec<_> = (half * HALF..(half + 1) * HALF)
            .map(|i| BatchMutation::Put {
                collection: COLL.to_string(),
                doc_id: id(i),
                doc: doc(i),
            })
            .collect();
        db.write_batch(batch).expect("seed");
        std::thread::sleep(Duration::from_millis(40));
    }
    db.create_index(COLL, "seq").expect("index");
    while !db.is_indexes_ready() {
        std::thread::sleep(Duration::from_millis(10));
    }
    db.await_quiescent(Duration::from_secs(30));
    db
}

fn ids(db: &Hako, q: Query) -> Vec<String> {
    db.query(q)
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

fn page(db: &Hako, q: Query, offset: usize, limit: usize) -> Vec<String> {
    ids(db, q.offset(offset).limit(limit))
}

/// The shape every family shares: the family filter is the **only**
/// conjunct (so the lane's eligibility rests on it) and the order rides the
/// `seq` index, whose posting list is the ascending doc id.
fn shape() -> Query {
    Query::new(COLL).order_by("seq", true)
}

/// The truth: the rows the shape matches, in ascending id, sliced by the page.
fn truth<F: Fn(usize) -> bool>(matches: F, offset: usize, limit: usize) -> Vec<String> {
    let all: Vec<String> = (0..ROWS).filter(|i| matches(*i)).map(id).collect();
    all.into_iter().skip(offset).take(limit).collect()
}

/// The dotted path: the matcher descends the Map - the byte compare cannot
/// see it, the descent decides it.
#[test]
fn the_dotted_path_page_matches_the_truth() {
    let db = seed("dotted");
    let q = shape().where_filter(
        "profile.city",
        Operator::Eq,
        Value::String("Bandung".into()),
    );
    for (offset, limit) in [(0usize, 10usize), (0, 50), (5, 10), (100, 25), (0, 1000)] {
        assert_eq!(
            page(&db, q.clone(), offset, limit),
            truth(|i| i % 3 == 0, offset, limit),
            "dotted: offset={offset} limit={limit}"
        );
    }
}

/// `id` lives in the document header: the metadata check decides it, no
/// decode.
#[test]
fn the_id_filter_page_matches_the_truth() {
    let db = seed("id");
    let q = shape().where_filter("id", Operator::Eq, Value::String(id(5)));
    assert_eq!(page(&db, q.clone(), 0, 10), vec![id(5)]);
    assert_eq!(page(&db, q, 0, 10), truth(|i| i == 5, 0, 10));
}

/// `_time` lives in the document header too.
#[test]
fn the_time_filter_page_matches_the_truth() {
    let db = seed("time");
    // The two halves carry different stamps - read them back.
    let rows = db.query(shape().limit(1000)).expect("read back");
    let stamps: Vec<i64> = rows.iter().map(|(_, d)| d._time).collect();
    let first = stamps[0];
    let second = stamps[HALF];
    assert_ne!(first, second, "the two batches must carry different stamps");

    let q = shape().where_filter("_time", Operator::Eq, Value::Int(first));
    for (offset, limit) in [(0usize, 10usize), (0, 100), (7, 13), (0, 1000)] {
        assert_eq!(
            page(&db, q.clone(), offset, limit),
            truth(|i| stamps[i] == first, offset, limit),
            "_time: offset={offset} limit={limit}"
        );
    }

    // The other half answers the other stamp - the filter is not a no-op.
    let q = shape().where_filter("_time", Operator::Eq, Value::Int(second));
    assert_eq!(
        page(&db, q, 0, 1000),
        truth(|i| stamps[i] == second, 0, 1000)
    );
}

/// The `Float` value: no canonical byte form, so the semantic comparator
/// decides it (from the raw bytes).
#[test]
fn the_float_filter_page_matches_the_truth() {
    let db = seed("float");
    let q = shape().where_filter("score", Operator::Eq, Value::Float(1.5));
    for (offset, limit) in [(0usize, 10usize), (0, 50), (3, 10), (0, 1000)] {
        assert_eq!(
            page(&db, q.clone(), offset, limit),
            truth(|i| i % 3 == 0, offset, limit),
            "float: offset={offset} limit={limit}"
        );
    }
}

/// The Float traps: `-0.0 != 0.0` (#702: the total order, the byte forms
/// differ) and the numeric cross-type rule (`Int(7) == 7.0`). A byte verdict
/// decides the zeros the same way and must still bridge the Int row.
#[test]
fn the_float_filter_keeps_the_zero_alias_and_the_cross_type_row() {
    let db = seed("floatalias");
    let q = shape().where_filter("ratio", Operator::Eq, Value::Float(0.0));
    assert_eq!(
        page(&db, q, 0, 10),
        vec![id(1)],
        "-0.0 and 0.0 are different total-order values"
    );
    let q = shape().where_filter("ratio", Operator::Eq, Value::Float(-0.0));
    assert_eq!(page(&db, q, 0, 10), vec![id(0)], "-0.0 matches itself");

    let q = shape().where_filter("ratio", Operator::Eq, Value::Float(7.0));
    assert_eq!(
        page(&db, q, 0, 10),
        vec![id(2)],
        "the stored Int(7) equals the filter 7.0"
    );
}

/// The engagement proof: the lane's parallel-chunk counter moves only when
/// the fused walk filters a chunk - the materialising path never touches it.
#[test]
fn the_four_families_ride_the_fused_residual_lane() {
    let _guard = serial();
    let db = seed("engage");
    let shapes: Vec<(&str, Query)> = vec![
        (
            "dotted",
            shape().where_filter(
                "profile.city",
                Operator::Eq,
                Value::String("Bandung".into()),
            ),
        ),
        (
            "id",
            shape().where_filter("id", Operator::Eq, Value::String(id(5))),
        ),
        (
            "time",
            shape().where_filter("_time", Operator::Eq, Value::Int(1)),
        ),
        (
            "float",
            shape().where_filter("score", Operator::Eq, Value::Float(1.5)),
        ),
    ];
    for (name, q) in shapes {
        let before = residual_parallel_runs();
        let _ = ids(&db, q);
        assert!(
            residual_parallel_runs() > before,
            "the {name} family must ride the fused residual lane"
        );
    }
}

//! #579 (#407 G7): the OR groups, the elemMatch clauses and the NOT
//! groups ride the **fused residual lane** - the engagement proof.
//!
//! The equivalence (the page must be row-for-row what the materialising
//! lane answers) is pinned in `tests/fused_matcher_shapes.rs`. This file
//! pins the other half: the lane actually runs for those shapes. The
//! residual lane's parallel-chunk counter moves only when the fused walk
//! filters a chunk - the materialising path never touches it.

use hakodb::config::HakoConfig;
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::query::executor::executor::residual_parallel_runs;
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;

const COLL: &str = "records";
const ROWS: usize = 2000;

/// The firing counter is process-wide - serialize the tests that read it.
fn serial() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-g7-engage-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&p);
    p
}

/// Every row carries `tenant = "t07"`; only every 500th row carries
/// `x = "yes"`, so the first chunks of the walk hold no match at all -
/// the lane sizes the next chunk from the observed (zero) rate and
/// filters it in parallel.
fn open(tag: &str) -> Hako {
    let db = Hako::open(
        dir(tag),
        HakoConfig {
            background_maintenance: false,
            ..Default::default()
        },
    )
    .expect("open");
    let batch: Vec<_> = (0..ROWS)
        .map(|i| {
            let mut d = HakoDoc::default();
            d.insert("tenant", Value::String("t07".into()));
            d.insert(
                "x",
                Value::String(if i % 500 == 0 { "yes" } else { "no" }.into()),
            );
            BatchMutation::Put {
                collection: COLL.to_string(),
                doc_id: format!("k{i:05}"),
                doc: d,
            }
        })
        .collect();
    db.write_batch(batch).expect("seed");
    db.create_index(COLL, "tenant").expect("index");
    assert!(db.await_quiescent(Duration::from_secs(30)));
    db
}

fn ids(db: &Hako, q: Query) -> Vec<String> {
    db.query(q)
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

#[test]
fn the_or_group_rides_the_fused_residual_lane() {
    let _guard = serial();
    let db = open("or");
    let q = Query::new(COLL)
        .where_filter("tenant", Operator::Eq, Value::String("t07".into()))
        .or_where("x", Operator::Eq, Value::String("yes".into()))
        .limit(10);
    let before = residual_parallel_runs();
    let got = ids(&db, q);
    assert!(
        residual_parallel_runs() > before,
        "the fused residual lane must filter the candidates in parallel"
    );
    assert_eq!(
        got,
        vec!["k00000", "k00500", "k01000", "k01500"],
        "the page holds every match"
    );
}

#[test]
fn the_not_group_rides_the_fused_residual_lane() {
    let _guard = serial();
    let db = open("not");
    let q = Query::new(COLL)
        .where_filter("tenant", Operator::Eq, Value::String("t07".into()))
        .where_not(vec![hakodb::query::filter::Filter {
            field: "x".into(),
            op: Operator::Eq,
            value: Value::String("no".into()),
        }])
        .limit(10);
    let before = residual_parallel_runs();
    let got = ids(&db, q);
    assert!(
        residual_parallel_runs() > before,
        "the fused residual lane must filter the candidates in parallel"
    );
    assert_eq!(
        got,
        vec!["k00000", "k00500", "k01000", "k01500"],
        "the page holds every row the NOT keeps"
    );
}

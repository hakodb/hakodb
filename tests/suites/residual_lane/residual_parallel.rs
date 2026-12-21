//! The parallel residual lane must return the same page as the sequential one.
//!
//! #399 P2: the residual lane filters its candidates in parallel chunks. The
//! chunk order is the walk order, so the page must be row-for-row identical to
//! the sequential lane's - the same ids, in the same order, for the same
//! offset/limit. This test runs the same data through a one-worker engine (the
//! sequential lane) and a four-worker engine (the parallel lane) and compares.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::query::executor::executor::residual_parallel_runs;
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-residual-par-{}-{}-{}",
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

/// 2000 docs, half of them matching the residual filter, keyed in order.
/// The filter field (`name`) is unindexed: the query rides the residual lane.
fn seed(tag: &str, workers: usize) -> Hako {
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    cfg.query_workers = workers;
    let db = Hako::open(dir(tag), cfg).expect("open");
    let mut batch = Vec::new();
    for i in 0..2000usize {
        let mut d = HakoDoc::default();
        d.insert("key", Value::String(format!("{:010}", i)));
        d.insert("name", Value::String(format!("name-{}", i % 2)));
        d.insert("score", Value::Int(i as i64));
        batch.push(BatchMutation::Put {
            collection: "records".into(),
            doc_id: format!("{:010}", i),
            doc: d,
        });
    }
    db.write_batch(batch).expect("seed");
    db.create_index("records", "key").expect("index");
    while !db.is_indexes_ready() {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    db.await_quiescent(std::time::Duration::from_secs(10));
    db
}

fn ids(db: &Hako, offset: usize, limit: usize, projected: bool) -> Vec<String> {
    let mut q = Query::new("records")
        .where_filter("name", Operator::Eq, Value::String("name-1".into()))
        .order_by("key", true)
        .offset(offset)
        .limit(limit);
    if projected {
        q = q.select("key").select("score");
    }
    db.query(q)
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

#[test]
fn parallel_residual_page_matches_the_sequential_lane() {
    // The four-worker engine opens first: the rayon pool is process-global and
    // is sized by the first engine's worker count.
    let par = seed("par", 4);
    let seq = seed("seq", 1);

    // The pages span one chunk, several chunks and the whole scan.
    let pages = [
        (0usize, 10usize),
        (0, 100),
        (0, 400),
        (0, 1000),
        (300, 200),
        (700, 100),
        (999, 1),
    ];

    let before = residual_parallel_runs();
    let expected: Vec<(Vec<String>, Vec<String>)> = pages
        .iter()
        .map(|(offset, limit)| {
            (
                ids(&seq, *offset, *limit, false),
                ids(&seq, *offset, *limit, true),
            )
        })
        .collect();
    assert_eq!(
        residual_parallel_runs(),
        before,
        "the one-worker lane must stay sequential"
    );

    for ((offset, limit), (expected_ids, expected_proj)) in pages.iter().zip(expected) {
        let got = ids(&par, *offset, *limit, false);
        assert_eq!(got, expected_ids, "offset={offset} limit={limit}");
        assert_eq!(got.len(), (*limit).min(1000 - *offset), "page size");

        let got_proj = ids(&par, *offset, *limit, true);
        assert_eq!(got_proj, expected_proj, "projected offset={offset} limit={limit}");
    }
    assert!(
        residual_parallel_runs() > before,
        "the four-worker lane must have filtered a chunk in parallel"
    );
}

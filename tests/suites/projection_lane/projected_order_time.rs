//! #412: a projected query ordered by `_time` must return the rows in time
//! order - the same order the decoded path returns.
//!
//! The projected lane's final sort compared the **id** for `_time` (a
//! placeholder), so the projected path - the SDK/FFI path - returned the rows
//! in id order while the decoded path returned them in time order. With a
//! LIMIT the wrong *rows* came back, not just the wrong order.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-proj-time-{}-{}-{}",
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

/// Writes the ids in a known order, each with its own `_time` (the write
/// order), so the expected time order is the reverse of the id order.
fn open(path: &std::path::Path) -> Hako {
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(path, cfg).expect("open");
    let mut batch = Vec::new();
    for id in ["z", "m", "a"] {
        let mut doc = HakoDoc::default();
        doc.insert("name", Value::String(id.into()));
        batch.push(BatchMutation::Put {
            collection: "t".into(),
            doc_id: id.into(),
            doc,
        });
        db.write_batch(batch.clone()).expect("write");
        batch.clear();
        // A distinct timestamp per write: the engine stamps `_time` per write.
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    db
}

fn ids(db: &Hako, q: &Query) -> Vec<String> {
    db.query(q.clone())
        .expect("decoded")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

fn projected_ids(db: &Hako, q: &Query) -> Vec<String> {
    db.query_projected(q.clone(), &["name".to_string()])
        .expect("projected")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

#[test]
fn projected_order_by_time_matches_the_decoded_path() {
    let d = dir("asc");
    let db = open(&d);

    let q = Query::new("t").order_by("_time", true);
    let decoded = ids(&db, &q);
    let projected = projected_ids(&db, &q);
    assert_eq!(projected, decoded, "the projected lane must sort by _time");
    assert_eq!(
        decoded,
        vec!["z".to_string(), "m".to_string(), "a".to_string()],
        "the write order is the time order"
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn projected_order_by_time_descending_matches_the_decoded_path() {
    let d = dir("desc");
    let db = open(&d);

    let q = Query::new("t").order_by("_time", false);
    assert_eq!(projected_ids(&db, &q), ids(&db, &q));
    let _ = std::fs::remove_dir_all(&d);
}

/// With a LIMIT at least as large as the candidate set the TOPN branch does
/// not fire, so the broken sort decided the page - the wrong *rows* came back.
#[test]
fn projected_order_by_time_with_a_limit_picks_the_same_rows() {
    let d = dir("limit");
    let db = open(&d);

    let q = Query::new("t").order_by("_time", true).limit(3);
    assert_eq!(projected_ids(&db, &q), ids(&db, &q));

    let q = Query::new("t").order_by("_time", true).limit(2);
    assert_eq!(projected_ids(&db, &q), ids(&db, &q));
    let _ = std::fs::remove_dir_all(&d);
}

/// The parallel path: more than 250 candidates decode in rayon tasks, and
/// the sort then runs over the task results.
#[test]
fn projected_order_by_time_matches_the_decoded_path_in_parallel() {
    let d = dir("parallel");
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(&d, cfg).expect("open");
    let mut batch = Vec::new();
    for i in 0..300usize {
        let mut doc = HakoDoc::default();
        doc.insert("name", Value::String(format!("n{i:04}")));
        doc.insert("score", Value::Int(i as i64));
        batch.push(BatchMutation::Put {
            collection: "t".into(),
            doc_id: format!("d{i:04}"),
            doc,
        });
    }
    db.write_batch(batch).expect("seed");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    let q = Query::new("t").order_by("_time", true);
    let decoded = ids(&db, &q);
    let projected = projected_ids(&db, &q);
    assert_eq!(projected, decoded);
    // The ids were written in one batch, so the times are the write order -
    // but the batch stamps one timestamp for the whole batch, so the sort is
    // a tie and the scan order decides. What matters is that both lanes
    // agree, row for row.
    assert_eq!(projected.len(), 300);
    let _ = std::fs::remove_dir_all(&d);
}

/// A filter plus an ORDER BY `_time`: the filter decides the rows, the time
/// decides their order.
#[test]
fn projected_order_by_time_with_a_filter_matches_the_decoded_path() {
    let d = dir("filter");
    let db = open(&d);
    db.create_index("t", "name").expect("index");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    let q = Query::new("t")
        .where_filter("name", Operator::Eq, Value::String("m".into()))
        .order_by("_time", true);
    assert_eq!(projected_ids(&db, &q), ids(&db, &q));
    let _ = std::fs::remove_dir_all(&d);
}

/// The caller may ask for `_time` itself: then it is part of the projection
/// and must survive the prune.
#[test]
fn projected_order_by_time_can_be_projected_itself() {
    let d = dir("self");
    let db = open(&d);

    let q = Query::new("t").order_by("_time", true);
    let rows = db.query_projected(q, &["_time".to_string()]).expect("projected");
    assert_eq!(rows.len(), 3);
    for (_, fields) in &rows {
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].0, "_time");
        assert!(matches!(fields[0].1, Value::Int(_)));
    }
    // The order is still the time order.
    let times: Vec<i64> = rows
        .iter()
        .map(|(_, f)| match f[0].1 {
            Value::Int(t) => t,
            _ => unreachable!(),
        })
        .collect();
    assert!(times.windows(2).all(|w| w[0] <= w[1]), "{times:?}");
    let _ = std::fs::remove_dir_all(&d);
}

/// The `_time` field must still be prunable: the caller did not ask for it.
#[test]
fn the_order_by_field_is_not_leaked_into_the_projection() {
    let d = dir("prune");
    let db = open(&d);

    let q = Query::new("t").order_by("_time", true);
    let rows = db.query_projected(q, &["name".to_string()]).expect("projected");
    for (_, fields) in &rows {
        assert!(
            fields.iter().all(|(k, _)| k == "name"),
            "the projection must carry only the requested field"
        );
    }
    let _ = std::fs::remove_dir_all(&d);
}

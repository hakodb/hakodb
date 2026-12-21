//! #567: a secondary index over a **blob-backed** field must not answer a
//! `Binary`/`String`/`In` filter on its own.
//!
//! A stored out-of-line blob is indexed under its **link** (the offset),
//! not under the value's own key: the index key for a blob field is a
//! type-11 link key. A `Binary` filter probes a type-5 key and a
//! `String` filter a type-4 key - neither can see the type-11 entry, so
//! the index lookup is empty while the sweep (which resolves the blob per
//! the filter's type) finds the row.
//!
//! For a big enough collection the planner picks the index scan and
//! marks the filter as satisfied by the index, so the empty index result
//! is never re-swept: the two lanes disagree.
//!
//! The fix: the index that holds blob keys cannot claim an exact-key
//! probe for a `String`/`Binary` value - the claim fails closed and the
//! sweep answers the shape.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;
use std::time::Duration;

/// More than `50 x worker_count` rows (the planner's index heuristic:
/// `collection_rows / worker_count` must exceed 50) - the default worker
/// count is 4, so 512 rows is well past the line.
const FILLER: usize = 512;

/// The blob threshold in the test config.
const THRESHOLD: usize = 64;

/// The blob's bytes: valid UTF-8, so both the `Binary` and the `String`
/// filter can match it (the sweep resolves the blob per the filter's
/// type). The payload is above the threshold, so it is side-loaded to a
/// blob.
fn blob_bytes() -> Vec<u8> {
    "the blob payload - valid utf8 - "
        .repeat(20)
        .into_bytes()
}

fn tmp(label: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("hakodb-567-{label}-{}", std::process::id()))
}

fn open(dir: &std::path::Path) -> Hako {
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    // A small threshold: the payload above it is side-loaded to a blob.
    cfg.value_blob_threshold_bytes = THRESHOLD;
    Hako::open(dir, cfg).expect("open")
}

/// The filler rows (no blob field) plus one blob-backed document.
fn seed(db: &Hako) {
    for i in 0..FILLER {
        let mut doc = HakoDoc::default();
        doc.insert("n", Value::Int(i as i64));
        db.put("recs", &format!("f{i}"), &doc).expect("put");
    }
    let mut doc = HakoDoc::default();
    doc.insert("token", Value::Binary(blob_bytes()));
    db.put("recs", "blob1", &doc).expect("put");
    assert!(
        db.await_quiescent(Duration::from_secs(60)),
        "the engine never went quiescent"
    );
}

fn ids(db: &Hako, q: Query) -> Vec<String> {
    let mut out: Vec<String> = db
        .query(q)
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    out.sort();
    out
}

fn eq_token(value: Value) -> Query {
    Query::new("recs").where_filter("token", Operator::Eq, value)
}

/// The `Binary` filter: the index's type-5 probe cannot see the type-11
/// link key, so the index lane used to answer **no rows** while the sweep
/// answered the row.
#[test]
fn the_binary_filter_agrees_with_the_sweep() {
    let dir = tmp("binary");
    let db = open(&dir);
    seed(&db);
    db.create_index("recs", "token").expect("index");
    assert!(db.await_quiescent(Duration::from_secs(60)));

    let filter = Value::Binary(blob_bytes());
    assert_eq!(
        ids(&db, eq_token(filter.clone())),
        vec!["blob1".to_string()],
        "the index lane must answer the row the sweep answers"
    );
    // The sweep's answer (the same shape, no index): the reference.
    let sweep = open(&tmp("binary-sweep"));
    seed(&sweep);
    assert_eq!(
        ids(&sweep, eq_token(filter)),
        ids(&db, eq_token(Value::Binary(blob_bytes()))),
        "the index lane and the sweep must agree"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The `String` filter: the sweep resolves the blob as text (the bytes are
/// valid UTF-8), so the row matches - and the index's type-4 probe cannot
/// see it either.
#[test]
fn the_string_filter_agrees_with_the_sweep() {
    let dir = tmp("string");
    let db = open(&dir);
    seed(&db);
    db.create_index("recs", "token").expect("index");
    assert!(db.await_quiescent(Duration::from_secs(60)));

    let text = String::from_utf8(blob_bytes()).expect("utf8");
    assert_eq!(
        ids(&db, eq_token(Value::String(text.clone()))),
        vec!["blob1".to_string()],
        "the index lane must answer the row the sweep answers"
    );
    let sweep = open(&tmp("string-sweep"));
    seed(&sweep);
    assert_eq!(
        ids(&sweep, eq_token(Value::String(text))),
        ids(&db, eq_token(Value::String(String::from_utf8(blob_bytes()).expect("utf8")))),
        "the index lane and the sweep must agree"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The `In` shape: the planner builds a union of the exact-key lookups -
/// every one of them empty.
#[test]
fn the_in_shape_agrees_with_the_sweep() {
    let dir = tmp("in");
    let db = open(&dir);
    seed(&db);
    db.create_index("recs", "token").expect("index");
    assert!(db.await_quiescent(Duration::from_secs(60)));

    let query = Query::new("recs").where_filter(
        "token",
        Operator::In,
        Value::Array(vec![Value::Binary(blob_bytes()), Value::Binary(b"other".to_vec())]),
    );
    assert_eq!(
        ids(&db, query.clone()),
        vec!["blob1".to_string()],
        "the index lane must answer the row the sweep answers"
    );
    let sweep = open(&tmp("in-sweep"));
    seed(&sweep);
    assert_eq!(
        ids(&sweep, query),
        ids(&db, Query::new("recs").where_filter(
            "token",
            Operator::In,
            Value::Array(vec![Value::Binary(blob_bytes()), Value::Binary(b"other".to_vec())]),
        )),
        "the index lane and the sweep must agree"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The inline case is unchanged: an inline `String` field with a
/// `Binary` filter stays a non-match (the sweep's rule) - the fix must
/// not turn every String/Binary filter into a match.
#[test]
fn the_inline_string_field_with_a_binary_filter_stays_a_non_match() {
    let dir = tmp("inline");
    let db = open(&dir);
    let mut doc = HakoDoc::default();
    doc.insert("token", Value::String("plain".into()));
    db.put("recs", "inline1", &doc).expect("put");
    assert!(db.await_quiescent(Duration::from_secs(60)));
    db.create_index("recs", "token").expect("index");
    assert!(db.await_quiescent(Duration::from_secs(60)));

    assert!(
        ids(&db, eq_token(Value::Binary(b"plain".to_vec()))).is_empty(),
        "an inline String must not match a Binary filter"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

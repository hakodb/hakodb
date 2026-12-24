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
use hakodb::index::composite::definition::SortDirection;
use hakodb::query::plan::ScanType;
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

// ---------------------------------------------------------------------------
// #662: the same fail-closed rule for a COMPOSITE index over a blob-backed
// field. The composite tree key carries a bare BlobLink tag (11) for the
// blob row, while a `String`/`Binary` probe/range is built with the value's
// own tags (4/5). A backfilled tree used to inflate the blob to its inline
// String/Binary first, so a create-after-seed index stored the value's own
// tag and only hid the type mismatch for the other filter type - both
// orders must agree with the sweep.
// ---------------------------------------------------------------------------

fn composite_index(db: &Hako) {
    db.create_composite_index(
        "recs",
        vec![("token".to_string(), SortDirection::Asc)],
    )
    .expect("composite index");
}

fn open_seeded_with_composite(label: &str, index_first: bool) -> (Hako, std::path::PathBuf) {
    let dir = tmp(label);
    let db = open(&dir);
    if index_first {
        composite_index(&db);
    }
    seed(&db);
    if !index_first {
        composite_index(&db);
    }
    assert!(db.await_quiescent(Duration::from_secs(60)));
    (db, dir)
}

fn text_bytes() -> String {
    String::from_utf8(blob_bytes()).expect("utf8")
}

fn sweep_ref(label: &str) -> (Hako, std::path::PathBuf) {
    let dir = tmp(label);
    let db = open(&dir);
    seed(&db);
    (db, dir)
}

fn assert_blob_queries_fail_closed(index_first: bool) {
    let label = if index_first { "first" } else { "after" };
    let (db, dir) = open_seeded_with_composite(&format!("composite-blob-{label}"), index_first);
    let (sweep, sweep_dir) = sweep_ref(&format!("composite-blob-{label}-sweep"));
    let blob_text = text_bytes();
    let blob_bin = Value::Binary(blob_bytes());

    let queries = vec![
        eq_token(blob_bin.clone()),
        eq_token(Value::String(blob_text.clone())),
        Query::new("recs").where_filter(
            "token",
            Operator::In,
            Value::Array(vec![blob_bin.clone(), Value::Binary(b"other".to_vec())]),
        ),
        Query::new("recs").where_filter(
            "token",
            Operator::Gt,
            Value::String("z".into()),
        ),
        Query::new("recs").where_filter(
            "token",
            Operator::Lt,
            Value::String("z".into()),
        ),
        Query::new("recs").where_filter(
            "token",
            Operator::Gte,
            Value::Binary(b"z".to_vec()),
        ),
        Query::new("recs").where_filter(
            "token",
            Operator::Ne,
            Value::String(blob_text.clone()),
        ),
    ];

    for q in queries {
        let plan = db.explain(q.clone()).expect("explain");
        assert!(
            matches!(plan.scan, ScanType::FullCollection),
            "a blob-holding composite must not claim a String/Binary filter ({label}), plan {:?} for {:?}",
            plan.scan,
            q
        );
        assert_eq!(
            ids(&db, q.clone()),
            ids(&sweep, q.clone()),
            "composite index must agree with the sweep ({label}) for {:?}",
            q
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&sweep_dir);
}

#[test]
fn composite_blob_filter_agrees_when_index_is_built_after_seed() {
    assert_blob_queries_fail_closed(false);
}

#[test]
fn composite_blob_filter_agrees_when_index_exists_before_seed() {
    assert_blob_queries_fail_closed(true);
}

/// The control: a composite over an inline field holds no blob key, so the
/// index plan stays in place and answers the row.
#[test]
fn composite_inline_control_keeps_the_index_plan() {
    let dir = tmp("composite-inline");
    let db = open(&dir);
    for i in 0..FILLER {
        let mut doc = HakoDoc::default();
        doc.insert("n", Value::Int(i as i64));
        doc.insert("token", Value::String(format!("tok{i:06}")));
        db.put("recs", &format!("f{i}"), &doc).expect("put");
    }
    assert!(db.await_quiescent(Duration::from_secs(60)));
    composite_index(&db);
    assert!(db.await_quiescent(Duration::from_secs(60)));

    let q = Query::new("recs").where_filter("token", Operator::Eq, Value::String("tok000123".into()));
    let plan = db.explain(q.clone()).expect("explain");
    assert!(
        matches!(
            plan.scan,
            ScanType::CompositeIndex { .. } | ScanType::CompositeIndexRange { .. }
        ),
        "an inline composite must still serve the filter, got {:?}",
        plan.scan
    );
    assert_eq!(ids(&db, q), vec!["f123".to_string()]);
    let _ = std::fs::remove_dir_all(&dir);
}
/// #662: a composite plan cached before the tree first held a blob key must
/// be re-planned once the blob lands. The range form is the one the
/// ambiguous-class precheck does not sweep (a plain String bound is not a
/// bridged bound), so the cache recheck is what expires the cached claim.
fn seed_inline_tokens(db: &Hako) {
    for i in 0..FILLER {
        let mut doc = HakoDoc::default();
        doc.insert("n", Value::Int(i as i64));
        doc.insert("token", Value::String(format!("m{i:06}")));
        db.put("recs", &format!("f{i}"), &doc).expect("put");
    }
}

#[test]
fn composite_blob_range_plan_cache_rechecks() {
    let dir = tmp("composite-blob-cache");
    let db = open(&dir);
    seed_inline_tokens(&db);
    assert!(db.await_quiescent(Duration::from_secs(60)));
    composite_index(&db);
    assert!(db.await_quiescent(Duration::from_secs(60)));

    let q = Query::new("recs").where_filter("token", Operator::Gt, Value::String("m".into()));
    assert!(
        matches!(
            db.explain(q.clone()).expect("explain").scan,
            ScanType::CompositeIndexRange { .. }
        ),
        "the inline composite range plan should be cached"
    );
    assert_eq!(ids(&db, q.clone()).len(), FILLER);

    // A blob-backed row lands after the plan was cached. Its bytes sort
    // BELOW the bound ("aaa..." < "m"), but the off-heap blob is indexed
    // under tag 11, which sorts above the String tag - the cached String
    // range claim would wrongly include it (and a String bound above the
    // blob would wrongly exclude it).
    let below_bound = "a".repeat(THRESHOLD * 4);
    let mut blob = HakoDoc::default();
    blob.insert("token", Value::String(below_bound.clone()));
    db.put("recs", "blob1", &blob).expect("put blob");
    assert!(db.await_quiescent(Duration::from_secs(60)));

    let plan = db.explain(q.clone()).expect("explain");
    assert!(
        matches!(plan.scan, ScanType::FullCollection),
        "the cached composite range claim must expire once a blob key lands, got {:?}",
        plan.scan
    );
    let got = ids(&db, q.clone());
    assert!(
        !got.contains(&"blob1".to_string()),
        "the sweep must exclude the blob row below the bound after the cache recheck, got {got:?}"
    );

    // The reference: a fresh collection with the same documents, no index.
    let sweep_dir = tmp("composite-blob-cache-sweep");
    let sweep = open(&sweep_dir);
    seed_inline_tokens(&sweep);
    let mut blob = HakoDoc::default();
    blob.insert("token", Value::String(below_bound));
    sweep.put("recs", "blob1", &blob).expect("put blob");
    assert!(sweep.await_quiescent(Duration::from_secs(60)));
    assert_eq!(got, ids(&sweep, q));

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&sweep_dir);
}

/// Cold persistence: the composite tree and its blob-key tag survive a
/// reopen (snapshot/load path rebuilds the derived flag; the index.log
/// replay sets it via `insert_entry`).
#[test]
fn composite_blob_filter_agrees_after_reopen() {
    let dir = tmp("composite-blob-reopen");
    {
        let db = open(&dir);
        composite_index(&db);
        seed(&db);
        assert!(db.await_quiescent(Duration::from_secs(60)));
        let blob_bin = Value::Binary(blob_bytes());
        let q = eq_token(blob_bin);
        assert_eq!(ids(&db, q), vec!["blob1".to_string()]);
    }

    let db = open(&dir);
    assert!(db.await_quiescent(Duration::from_secs(60)));
    assert!(db.is_indexes_ready());
    let blob_bin = Value::Binary(blob_bytes());
    let q = eq_token(blob_bin);
    let plan = db.explain(q.clone()).expect("explain");
    assert!(
        matches!(plan.scan, ScanType::FullCollection),
        "a reopened blob-holding composite must keep failing closed, got {:?}",
        plan.scan
    );
    assert_eq!(ids(&db, q), vec!["blob1".to_string()]);
    let _ = std::fs::remove_dir_all(&dir);
}

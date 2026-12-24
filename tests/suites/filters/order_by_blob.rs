//! #661: ORDER BY over a blob-backed field must sort by the field's value
//! (its resolved bytes), not by the stored `Value::BlobLink` offset/tag.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::index::composite::definition::SortDirection;
use hakodb::query::plan::ScanType;
use hakodb::query::query::Query;
use std::time::Duration;

const THRESHOLD: usize = 64;
const FILLER: usize = 300;

fn tmp(label: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "hakodb-661-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn open(dir: &std::path::Path) -> Hako {
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    cfg.value_blob_threshold_bytes = THRESHOLD;
    Hako::open(dir, cfg).expect("open")
}

/// A payload long enough to side-load as a blob, with a distinct first byte.
fn payload(ch: char) -> String {
    ch.to_string().repeat(THRESHOLD * 4)
}

/// Inline fillers (tokens "m000000"-"m000299") plus three blob rows whose
/// values order aaa < mmm < zzz while their ids and write order do not.
fn seed(db: &Hako) {
    for i in 0..FILLER {
        let mut doc = HakoDoc::default();
        doc.insert("token", Value::String(format!("m{i:06}")));
        db.put("recs", &format!("f{i:03}"), &doc).expect("put");
    }
    for (id, ch) in [("zrow", 'z'), ("mfacebook", 'm'), ("arow", 'a')] {
        let mut doc = HakoDoc::default();
        doc.insert("token", Value::String(payload(ch)));
        db.put("recs", id, &doc).expect("put blob");
    }
    assert!(db.await_quiescent(Duration::from_secs(60)));
}

fn ids(db: &Hako, q: Query) -> Vec<String> {
    db.query(q)
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

fn ordered(db: &Hako, q: Query) -> Vec<String> {
    ids(db, q)
}

/// Full sort (no LIMIT -> the >250-row large path) sorts by the blob value.
#[test]
fn sweep_full_sort_orders_blob_by_value() {
    let dir = tmp("sweep-full");
    let db = open(&dir);
    seed(&db);
    let got = ordered(&db, Query::new("recs").order_by("token", true));
    assert_eq!(got.len(), FILLER + 3);
    let a = got.iter().position(|id| id == "arow").unwrap();
    let z = got.iter().position(|id| id == "zrow").unwrap();
    assert!(a < z, "ascending: aaa blob must sort before zzz blob, got a={a} z={z}");
    // Every blob row sits after the inline "m00..." fillers and before/among "m..." by value.
    let m = got.iter().position(|id| id == "mfacebook").unwrap();
    assert!(a < m && m < z, "aaa < mmm < zzz must hold, got a={a} m={m} z={z}");
    let desc = ordered(&db, Query::new("recs").order_by("token", false));
    let a = desc.iter().position(|id| id == "arow").unwrap();
    let z = desc.iter().position(|id| id == "zrow").unwrap();
    assert!(z < a, "descending: zzz blob must sort before aaa blob");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The TopN lane (LIMIT < rows) sorts the blob value the same way.
#[test]
fn topn_orders_blob_by_value() {
    let dir = tmp("topn");
    let db = open(&dir);
    seed(&db);
    let got = ordered(&db, Query::new("recs").order_by("token", true).limit(3));
    assert_eq!(got.len(), 3);
    assert_eq!(
        got.first().map(String::as_str),
        Some("arow"),
        "TopN ascending: the aaa blob leads and the zzz blob is not in the page, got {got:?}"
    );
    let desc = ordered(&db, Query::new("recs").order_by("token", false).limit(3));
    assert!(
        !desc.contains(&"arow".to_string()) && desc.contains(&"zrow".to_string()),
        "TopN descending: the zzz blob leads and the aaa blob is not in the page, got {desc:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `defer_blobs(true)` still orders by the resolved value (the returned
/// document keeps its BlobLink placeholder).
#[test]
fn defer_blobs_still_orders_by_value() {
    let dir = tmp("defer");
    let db = open(&dir);
    for (id, ch) in [("zid", 'z'), ("mid", 'm'), ("aid", 'a')] {
        let mut doc = HakoDoc::default();
        doc.insert("token", Value::String(payload(ch)));
        db.put("recs", id, &doc).expect("put blob");
    }
    assert!(db.await_quiescent(Duration::from_secs(60)));
    let rows = db
        .query(Query::new("recs").order_by("token", true).limit(2).defer_blobs(true))
        .expect("query");
    assert_eq!(rows.len(), 2);
    let got: Vec<&str> = rows.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(got, vec!["aid", "mid"], "deferred query sorts by the blob value");
    assert!(
        matches!(rows[0].1.get("token"), Some(Value::BlobLink { .. })),
        "deferred output keeps its BlobLink placeholder"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A secondary index holding a blob key must not claim the ORDER BY; the
/// sweep sorts by value and the plan falls back.
#[test]
fn secondary_index_blob_order_by_fails_closed() {
    let dir = tmp("secondary");
    let db = open(&dir);
    seed(&db);
    db.create_index("recs", "token").expect("index");
    assert!(db.await_quiescent(Duration::from_secs(60)));
    let q = Query::new("recs").order_by("token", true).limit(2);
    let plan = db.explain(q.clone()).expect("explain");
    assert!(
        matches!(plan.scan, ScanType::FullCollection),
        "a blob-keyed secondary index must not serve ORDER BY, got {:?}",
        plan.scan
    );
    let got = ordered(&db, q);
    assert_eq!(got.len(), 2);
    assert!(
        !got.contains(&"zrow".to_string()),
        "zzz blob must not be in the first ascending page, got {got:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A composite index holding a blob key must not claim the ORDER BY either.
#[test]
fn composite_index_blob_order_by_fails_closed() {
    let dir = tmp("composite");
    let db = open(&dir);
    seed(&db);
    db.create_composite_index(
        "recs",
        vec![("token".to_string(), SortDirection::Asc)],
    )
    .expect("composite");
    assert!(db.await_quiescent(Duration::from_secs(60)));
    let q = Query::new("recs").order_by("token", true).limit(2);
    let plan = db.explain(q.clone()).expect("explain");
    assert!(
        matches!(plan.scan, ScanType::FullCollection),
        "a blob-holding composite must not serve ORDER BY, got {:?}",
        plan.scan
    );
    let got = ordered(&db, q);
    assert!(
        !got.contains(&"zrow".to_string()),
        "zzz blob must not be in the first ascending page, got {got:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

fn seed_three_blobs(db: &Hako) {
    for (id, ch) in [("zrow", 'z'), ("mid", 'm'), ("arow", 'a')] {
        let mut doc = HakoDoc::default();
        doc.insert("token", Value::String(payload(ch)));
        db.put("recs", id, &doc).expect("put blob");
    }
    assert!(db.await_quiescent(Duration::from_secs(60)));
}

/// Projected lane and cursor window both use the resolved sort key.
#[test]
fn projected_and_cursor_order_blob_by_value() {
    let dir = tmp("projected");
    let db = open(&dir);
    seed_three_blobs(&db);
    let q = Query::new("recs").order_by("token", true).limit(2);
    let page = db
        .query_projected(q, &["token".to_string()])
        .expect("projected");
    let got: Vec<&str> = page.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(
        got,
        vec!["arow", "mid"],
        "projected ascending page must order the blobs by value"
    );

    // Cursor window: start_at the "mmm" anchor -> rows >= mmm only.
    let mut cq = Query::new("recs").order_by("token", true);
    cq.start_at = Some(vec![Value::String(payload('m'))]);
    let got = ids(&db, cq);
    assert_eq!(
        got,
        vec!["mid".to_string(), "zrow".to_string()],
        "the aaa blob is below the mmm anchor and must be filtered out"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Control: an inline secondary index keeps its ORDER BY plan.
#[test]
fn inline_secondary_index_keeps_order_by_plan() {
    let dir = tmp("inline");
    let db = open(&dir);
    for i in 0..50 {
        let mut doc = HakoDoc::default();
        doc.insert("token", Value::String(format!("t{:03}", i)));
        db.put("recs", &format!("d{i:03}"), &doc).expect("put");
    }
    assert!(db.await_quiescent(Duration::from_secs(60)));
    db.create_index("recs", "token").expect("index");
    assert!(db.await_quiescent(Duration::from_secs(60)));
    let q = Query::new("recs").order_by("token", true).limit(5);
    let plan = db.explain(q.clone()).expect("explain");
    assert!(
        matches!(plan.scan, ScanType::SecondaryIndexRange { .. }),
        "an inline secondary index keeps the ORDER BY plan, got {:?}",
        plan.scan
    );
    assert_eq!(ids(&db, q).len(), 5);
    let _ = std::fs::remove_dir_all(&dir);
}

/// #661 plan-cache recheck: an inline secondary ORDER BY plan cached before
/// a blob-backed row lands must expire (the index now holds a blob key).
#[test]
fn order_by_plan_cache_expires_when_a_blob_key_lands() {
    let dir = tmp("cache");
    let db = open(&dir);
    for i in 0..50 {
        let mut doc = HakoDoc::default();
        doc.insert("token", Value::String(format!("t{:03}", i)));
        db.put("recs", &format!("d{i:03}"), &doc).expect("put");
    }
    assert!(db.await_quiescent(Duration::from_secs(60)));
    db.create_index("recs", "token").expect("index");
    assert!(db.await_quiescent(Duration::from_secs(60)));
    let q = Query::new("recs").order_by("token", true).limit(2);
    let plan = db.explain(q.clone()).expect("explain");
    assert!(matches!(plan.scan, ScanType::SecondaryIndexRange { .. }));

    let mut blob = HakoDoc::default();
    blob.insert("token", Value::String(payload('a')));
    db.put("recs", "blob", &blob).expect("put blob");
    assert!(db.await_quiescent(Duration::from_secs(60)));
    let plan = db.explain(q.clone()).expect("explain");
    assert!(
        matches!(plan.scan, ScanType::FullCollection),
        "the cached ORDER BY claim must expire once a blob key lands, got {:?}",
        plan.scan
    );
    let got = ids(&db, q);
    assert_eq!(got.first().map(String::as_str), Some("blob"));
    let _ = std::fs::remove_dir_all(&dir);
}
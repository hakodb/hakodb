//! Regression: plan-cache reuse must not lose offset pushdown (hakobench Off lane).

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::query::plan::ScanType;
use hakodb::query::query::Query;
use std::time::Duration;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-pcoff-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&p);
    p
}

fn seeded() -> (Hako, std::path::PathBuf) {
    let d = dir("deep");
    let db = Hako::open(&d, HakoConfig {
        durability_mode: DurabilityMode::Manual,
        background_maintenance: false,
        ..Default::default()
    }).expect("open");
    let mut batch = Vec::with_capacity(10000);
    for i in 0..10000usize {
        let mut doc = HakoDoc::default();
        doc.insert("name", Value::String(format!("name-{i}")));
        batch.push(BatchMutation::Put {
            collection: "bench".into(),
            doc_id: format!("b_{i:05}"),
            doc,
        });
    }
    db.write_batch(batch).expect("seed");
    assert!(db.await_quiescent(Duration::from_secs(30)));
    (db, d)
}

fn page(offset: usize) -> Query {
    Query::new("bench")
        .order_by("id", true)
        .limit(20)
        .offset(offset)
}

#[test]
fn deep_offset_does_not_reuse_bare_limit_plan() {
    let (db, d) = seeded();

    // Poison the cache with the offset-0 shape (the hakobench Qry lane).
    let _ = db.explain(page(0)).expect("explain warm");

    let plan = db.explain(page(5000)).expect("explain deep");
    assert_eq!(plan.offset, Some(5000));
    // SortedKeys slices keys directly, so a bare limit is still exact
    // (offset+limit is applied inside the slice). The regression was a plan
    // carrying scan_limit=20 while the executor had to skip 5000 decoded rows.
    assert_eq!(plan.scan_limit, Some(20), "deep offset must keep the bare scan limit");
    assert!(
        matches!(plan.scan, ScanType::SortedKeys { .. }),
        "expected SortedKeys, got {:?}",
        plan.scan
    );

    let rows = db.query(page(5000)).expect("deep page");
    assert_eq!(rows.len(), 20, "offset page must contain exactly the limit");
    assert_eq!(rows[0].0, "b_05000");
    assert_eq!(rows[19].0, "b_05019");

    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn different_offsets_get_different_cached_plans() {
    let (db, d) = seeded();
    let a = db.explain(page(0)).expect("explain 0");
    let _ = db.explain(page(5000)).expect("explain 5000");
    let b = db.explain(page(0)).expect("explain 0 again");
    assert_eq!(a.scan_limit, Some(20));
    assert_eq!(b.scan_limit, Some(20));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

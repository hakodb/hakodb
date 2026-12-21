//! #582: an OR group is a matcher pass - the scan yields CANDIDATES, so a
//! candidate budget may not ride it.
//!
//! The composite-EQ route pushed the page budget into the scan when the
//! ORDER BY was satisfied by the composite, without asking whether the
//! plan's filters were DONE. With an OR group they are not: the OR group
//! decides the matches, so the budget cut the page over the candidates and
//! the page came back short (1 row instead of 10).

use std::path::PathBuf;
use std::time::Duration;

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::index::composite::definition::SortDirection;
use hakodb::query::filter::Operator;
use hakodb::query::plan::ScanType;
use hakodb::query::query::Query;

fn dir(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "hako-582-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

/// The page must hold `limit` MATCHES, and the plan must not carry a
/// candidate budget while a matcher pass rides it.
#[test]
fn an_or_group_may_not_truncate_the_candidates() {
    let path = dir("or");
    let cfg = HakoConfig {
        durability_mode: DurabilityMode::Manual,
        ..Default::default()
    };
    let db = Hako::open(&path, cfg).expect("open");
    for i in 0..300 {
        let mut doc = HakoDoc::default();
        doc.insert("tenant", Value::String("t07".into()));
        doc.insert("score", Value::Int(i));
        // only every 15th row carries the OR-group value
        doc.insert(
            "x",
            Value::String(if i % 15 == 0 { "yes".into() } else { "no".into() }),
        );
        db.put("recs", &format!("r{i:04}"), &doc).expect("put");
    }
    db.create_composite_index(
        "recs",
        vec![
            ("tenant".into(), SortDirection::Asc),
            ("score".into(), SortDirection::Asc),
        ],
    )
    .expect("the composite");
    assert!(db.await_quiescent(Duration::from_secs(60)), "not quiescent");

    let q = Query::new("recs")
        .where_filter("tenant", Operator::Eq, Value::String("t07".into()))
        .or_where("x", Operator::Eq, Value::String("yes".into()))
        .order_by("score", true)
        .limit(10);

    // the plan rides the composite prefix, and it carries NO candidate
    // budget: the OR group decides the matches.
    let plan = db.explain(q.clone()).expect("explain");
    assert!(
        matches!(plan.scan, ScanType::CompositeIndex { .. }),
        "the composite prefix must serve the scan, got {:?}",
        plan.scan
    );
    assert_eq!(
        plan.scan_limit, None,
        "a matcher pass must not carry a candidate budget"
    );

    let rows = db.query(q).expect("query");
    let ids: Vec<String> = rows.iter().map(|(id, _)| id.clone()).collect();
    assert_eq!(
        rows.len(),
        10,
        "the page must hold 10 matches, got {:?}",
        ids
    );
    assert_eq!(ids[0], "r0000");
    assert_eq!(ids[9], "r0135");

    let _ = std::fs::remove_dir_all(&path);
}

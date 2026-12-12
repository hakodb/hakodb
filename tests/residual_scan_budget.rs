//! #578 (#407 G6): a candidate budget may only ride a scan whose every
//! candidate is a **match**.
//!
//! The planner pushes a page budget into the scan when it believes every
//! candidate the scan yields is a match (the index answered the filters).
//! A **residual** matcher (a filter the index cannot answer) makes the scan
//! yield *candidates*, so a pushed budget would cut the page over the
//! CANDIDATES: the page comes up short (the wrong-page bug #554 fixed on the
//! composite prefix-order route).
//!
//! The invariant: a plan that carries a residual matcher must not push a
//! budget into a scan the fused residual lane can drive - so the fused lane
//! (the cheap lane: it walks the candidates and decodes the winners only)
//! serves the shape instead of the materialising path.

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
        "hako-578-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

/// The scan kinds the fused residual lane can drive (the executor's
/// `residual_scan_supported`).
fn residual_capable(scan: &ScanType) -> bool {
    matches!(
        scan,
        ScanType::FullCollection
            | ScanType::SortedKeys { .. }
            | ScanType::SecondaryIndex { .. }
            | ScanType::SecondaryIndexRange { .. }
            | ScanType::CompositeIndex { .. }
            | ScanType::CompositeIndexRange { .. }
    )
}

fn seed(db: &Hako) {
    for i in 0..300 {
        let mut doc = HakoDoc::default();
        doc.insert("tenant", Value::String(if i % 2 == 0 { "t07" } else { "t08" }.into()));
        doc.insert("score", Value::Int(i));
        doc.insert("tag", Value::String(format!("tag{}", i % 4)));
        doc.insert("extra", Value::Int(i % 7));
        db.put("recs", &format!("r{i:04}"), &doc).expect("put");
    }
    db.create_index("recs", "score").expect("the score index");
    db.create_composite_index(
        "recs",
        vec![
            ("tenant".into(), SortDirection::Asc),
            ("score".into(), SortDirection::Asc),
        ],
    )
    .expect("the composite");
    assert!(db.await_quiescent(Duration::from_secs(60)), "not quiescent");
}

/// Every plan that carries a residual matcher must leave the scan's budget
/// alone: the fused lane may then serve the page.
#[test]
fn a_residual_matcher_never_carries_a_scan_budget() {
    let path = dir("budget");
    let cfg = HakoConfig {
        durability_mode: DurabilityMode::Manual,
        ..Default::default()
    };
    let db = Hako::open(&path, cfg).expect("open");
    seed(&db);

    let shapes: Vec<(&str, Query)> = vec![
        (
            "the secondary range + an unindexed filter",
            Query::new("recs")
                .where_filter("score", Operator::Gte, Value::Int(10))
                .where_filter("extra", Operator::Eq, Value::Int(3))
                .order_by("score", true)
                .limit(10),
        ),
        (
            "the composite prefix + an unindexed filter",
            Query::new("recs")
                .where_filter("tenant", Operator::Eq, Value::String("t07".into()))
                .where_filter("extra", Operator::Eq, Value::Int(3))
                .order_by("score", true)
                .limit(10),
        ),
        (
            "the composite prefix + a range on the order field",
            Query::new("recs")
                .where_filter("tenant", Operator::Eq, Value::String("t07".into()))
                .where_filter("score", Operator::Gte, Value::Int(10))
                .where_filter("extra", Operator::Eq, Value::Int(3))
                .order_by("score", true)
                .limit(10),
        ),
        (
            "the secondary point + an unindexed filter",
            Query::new("recs")
                .where_filter("tag", Operator::Eq, Value::String("tag1".into()))
                .where_filter("extra", Operator::Eq, Value::Int(3))
                .limit(10),
        ),
        (
            "an id-order scan + an unindexed filter",
            Query::new("recs")
                .where_filter("extra", Operator::Eq, Value::Int(3))
                .order_by("id", true)
                .limit(10),
        ),
        (
            "an id-order scan + an unindexed filter + an offset",
            Query::new("recs")
                .where_filter("extra", Operator::Eq, Value::Int(3))
                .order_by("id", true)
                .offset(100)
                .limit(10),
        ),
        (
            "the secondary range + an unindexed filter + an offset",
            Query::new("recs")
                .where_filter("score", Operator::Gte, Value::Int(10))
                .where_filter("extra", Operator::Eq, Value::Int(3))
                .order_by("score", true)
                .offset(20)
                .limit(10),
        ),
    ];

    for (what, q) in shapes {
        let plan = db.explain(q.clone()).expect("explain");
        assert!(
            !(residual_capable(&plan.scan) && !plan.filters_satisfied_by_index
                && plan.scan_limit.is_some()),
            "{}: a residual matcher must not carry a scan budget (the scan is {:?}, the budget is {:?})",
            what,
            plan.scan,
            plan.scan_limit
        );
    }

    let _ = std::fs::remove_dir_all(&path);
}

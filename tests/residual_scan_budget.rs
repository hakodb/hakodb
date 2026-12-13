//! #578 (#407 G6): a candidate budget may only ride a scan whose every
//! candidate is a **match**.
//!
//! The planner pushes a page budget into the scan when it believes every
//! candidate the scan yields is a match (the index answered the filters). A
//! **residual** matcher (a filter the index cannot answer) makes the scan
//! yield *candidates*, so a pushed budget would cut the page over the
//! CANDIDATES: the page comes up short (the wrong-page bug #554 fixed on the
//! composite prefix-order route, #582 on the composite-EQ route).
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

fn seed(db: &Hako) {
    for i in 0..300 {
        let mut doc = HakoDoc::default();
        doc.insert("tenant", Value::String(if i % 2 == 0 { "t07" } else { "t08" }.into()));
        doc.insert("score", Value::Int(i));
        doc.insert("tag", Value::String(format!("tag{}", i % 4)));
        // a String residual: the numeric classes fail closed to the sweep
        // (the #526 class), so the shape would not ride an index at all.
        doc.insert("extra", Value::String(format!("e{}", i % 7)));
        db.put("recs", &format!("r{i:04}"), &doc).expect("put");
    }
    db.create_index("recs", "score").expect("the score index");
    db.create_index("recs", "tag").expect("the tag index");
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
                .where_filter("extra", Operator::Eq, Value::String("e3".into()))
                .order_by("score", true)
                .limit(10),
        ),
        (
            "the secondary range + an unindexed filter + an offset",
            Query::new("recs")
                .where_filter("score", Operator::Gte, Value::Int(10))
                .where_filter("extra", Operator::Eq, Value::String("e3".into()))
                .order_by("score", true)
                .offset(20)
                .limit(10),
        ),
        (
            "the secondary point + an unindexed filter",
            Query::new("recs")
                .where_filter("tag", Operator::Eq, Value::String("tag1".into()))
                .where_filter("extra", Operator::Eq, Value::String("e3".into()))
                .limit(10),
        ),
        (
            "the composite prefix + an unindexed filter",
            Query::new("recs")
                .where_filter("tenant", Operator::Eq, Value::String("t07".into()))
                .where_filter("extra", Operator::Eq, Value::String("e3".into()))
                .order_by("score", true)
                .limit(10),
        ),
        (
            "the composite prefix + a range on the order field",
            Query::new("recs")
                .where_filter("tenant", Operator::Eq, Value::String("t07".into()))
                .where_filter("score", Operator::Gte, Value::Int(10))
                .where_filter("extra", Operator::Eq, Value::String("e3".into()))
                .order_by("score", true)
                .limit(10),
        ),
        (
            "the composite point + an OR group",
            Query::new("recs")
                .where_filter("tenant", Operator::Eq, Value::String("t07".into()))
                .or_where("extra", Operator::Eq, Value::String("e3".into()))
                .order_by("score", true)
                .limit(10),
        ),
    ];

    for (what, q) in shapes {
        let plan = db.explain(q).expect("explain");
        assert!(
            !matches!(plan.scan, ScanType::FullCollection),
            "{}: the shape must ride an index route (the scan is {:?})",
            what,
            plan.scan
        );
        assert!(
            !plan.filters_satisfied_by_index,
            "{}: the shape must carry a residual matcher",
            what
        );
        assert_eq!(
            plan.scan_limit, None,
            "{}: a residual matcher must not carry a candidate budget (the scan is {:?})",
            what,
            plan.scan
        );
    }

    let _ = std::fs::remove_dir_all(&path);
}

/// The G6 shape: the composite point scan + a residual filter. The plan
/// pushes a candidate budget when the ORDER BY is satisfied by the
/// composite - but the residual filter is not index-satisfied, so the
/// budget must not ride the scan: the fused lane may then serve the page.
#[test]
fn the_composite_point_scan_with_a_residual_filter_carries_no_budget() {
    let path = dir("point");
    let cfg = HakoConfig {
        durability_mode: DurabilityMode::Manual,
        ..Default::default()
    };
    let db = Hako::open(&path, cfg).expect("open");
    for i in 0..300 {
        let mut doc = HakoDoc::default();
        doc.insert("tenant", Value::String("t07".into()));
        // a String score: the numeric classes fail closed to the sweep (the
        // #526 class), so the shape would not ride an index at all.
        doc.insert("score", Value::String(format!("s{:02}", i % 10)));
        doc.insert("city", Value::String(format!("c{i:08}")));
        db.put("recs", &format!("r{i:04}"), &doc).expect("put");
    }
    db.create_composite_index(
        "recs",
        vec![
            ("tenant".into(), SortDirection::Asc),
            ("score".into(), SortDirection::Asc),
            ("city".into(), SortDirection::Asc),
        ],
    )
    .expect("the composite");
    assert!(db.await_quiescent(Duration::from_secs(60)), "not quiescent");

    let q = Query::new("recs")
        .where_filter("tenant", Operator::Eq, Value::String("t07".into()))
        .where_filter(
            "score",
            Operator::In,
            Value::Array(vec![Value::String("s00".into())]),
        )
        .order_by("city", true)
        .limit(10);
    let plan = db.explain(q.clone()).expect("explain");
    assert!(
        matches!(plan.scan, ScanType::CompositeIndex { .. }),
        "the composite prefix must serve the scan, got {:?}",
        plan.scan
    );
    assert!(
        !plan.filters_satisfied_by_index,
        "the residual filter is not index-satisfied"
    );
    assert_eq!(
        plan.scan_limit, None,
        "a residual matcher must not carry a candidate budget"
    );

    let rows = db.query(q).expect("query");
    assert_eq!(rows.len(), 10, "the page must hold 10 matches");

    let _ = std::fs::remove_dir_all(&path);
}

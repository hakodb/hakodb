//! #407 G4: a cursor page with a residual filter.
//!
//! The fused residual lane cuts the page over the **matches** and stops at
//! the limit. It used to decline every plan that carried cursor bounds -
//! but the veto is only needed when the PLAN still carries the window (the
//! legacy pipeline applies it in PHASE 6). The index paths that bake the
//! bounds into their walk clear it, so for those the scan is already
//! bounded and the fused lane may run.
//!
//! The answers must not move: the page is what the sweep answers.

use std::path::PathBuf;
use std::time::Duration;

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::query::filter::{Filter, Operator};
use hakodb::query::order::OrderBy;
use hakodb::query::query::Query;

const ROWS: i64 = 1000;

fn open(label: &str) -> (PathBuf, Hako) {
    let dir = std::env::temp_dir().join(format!(
        "hako-cursor-fused-{label}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let db = Hako::open(
        &dir,
        HakoConfig {
            durability_mode: DurabilityMode::Manual,
            background_maintenance: false,
            ..Default::default()
        },
    )
    .expect("open");
    (dir, db)
}

/// The same rows, with and without the index on the ORDER BY field.
fn seeded(label: &str, indexed: bool) -> (PathBuf, Hako) {
    let (dir, db) = open(label);
    for i in 0..ROWS {
        let mut d = HakoDoc::default();
        d.insert("score", Value::Int(i));
        d.insert(
            "tag",
            Value::String(if i % 2 == 0 { "even".to_string() } else { "odd".to_string() }),
        );
        db.put_owned("recs", &format!("d{i:04}"), d).expect("put");
    }
    if indexed {
        db.create_index("recs", "score").expect("index");
    }
    assert!(db.await_quiescent(Duration::from_secs(30)));
    (dir, db)
}

/// The G4 shape: an indexed ORDER BY, a residual filter the scan cannot
/// answer, and a cursor anchor.
fn cursor_page(anchor: i64, ascending: bool, limit: usize) -> Query {
    let mut q = Query::new("recs");
    q.order_by.push(OrderBy {
        field: "score".into(),
        ascending,
    });
    q.filters.push(Filter {
        field: "tag".into(),
        op: Operator::Eq,
        value: Value::String("even".into()),
    });
    q.start_at = Some(vec![Value::Int(anchor)]);
    q.limit = Some(limit);
    q
}

fn ids(rows: Vec<(String, HakoDoc)>) -> Vec<String> {
    rows.into_iter().map(|(id, _)| id).collect()
}

/// The indexed cursor page must answer exactly what the sweep answers.
///
/// The **ascending** case only: the descending cursor over an index has
/// its own bug (#550 - the planner ignores the ORDER BY's direction when
/// it merges the cursor's bounds into the range). That bug is in the
/// plan's range, not in the lane - the fused lane and the legacy
/// pipeline answer the same rows for it, which is what this PR must not
/// change.
#[test]
fn a_cursor_page_with_a_residual_filter_matches_the_sweep() {
    let (di, indexed) = seeded("indexed", true);
    let (dp, plain) = seeded("plain", false);
    for anchor in [0i64, 1, 500, 999] {
        let page = ids(indexed.query(cursor_page(anchor, true, 20)).expect("query"));
        let sweep = ids(plain.query(cursor_page(anchor, true, 20)).expect("query"));
        assert_eq!(
            page, sweep,
            "the cursor page at {anchor} must match the sweep"
        );
    }
    let _ = std::fs::remove_dir_all(&di);
    let _ = std::fs::remove_dir_all(&dp);
}

/// The page starts AT the anchor (the anchor's own row is in the page when
/// it matches) and the order follows the ORDER BY.
#[test]
fn the_cursor_page_starts_at_the_anchor() {
    let (dir, db) = seeded("anchor", true);
    let page = ids(db.query(cursor_page(500, true, 5)).expect("query"));
    assert_eq!(page, vec!["d0500", "d0502", "d0504", "d0506", "d0508"]);
    let _ = std::fs::remove_dir_all(&dir);
}

//! The grouped-aggregation path's cursor window (#487).
//!
//! The grouped executor answers `COUNT(*)` grouped by a secondary-indexed
//! field from the posting lists - it never walks the index scan the
//! planner baked the cursor bounds into, so a cursor page was the first
//! page again.
//!
//! The rule is the index paths' rule (#480/#482): the cursor names a POINT
//! in the ORDER BY key space and the rows that share it (the tie group)
//! follow it. An EXCLUSIVE bound (`start_after` / `end_before`) skips that
//! whole group, an INCLUSIVE one (`start_at` / `end_at`) keeps it. The
//! groups' ORDER BY field IS the GROUP BY field.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::query::query::{GroupRow, Query};
use std::path::PathBuf;
use std::time::Duration;

fn open_db(name: &str) -> (PathBuf, Hako) {
    let dir = std::env::temp_dir().join(format!(
        "hakodb-grouped-cursor-{}-{}",
        name,
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");
    (dir, db)
}

/// Four documents over three tenants (the tenant `c` has two documents).
fn seed(db: &Hako) {
    db.create_index("records", "tenant").expect("secondary");
    for (id, tenant) in [("r1", "a"), ("r2", "b"), ("r3", "c"), ("r4", "c")] {
        let mut doc = HakoDoc::default();
        doc.insert("tenant", Value::String(tenant.into()));
        db.put("records", id, &doc).expect("put");
    }
    assert!(db.await_quiescent(Duration::from_secs(60)), "quiescent");
}

/// The grouped query: the groups by the tenant, ordered by the tenant.
fn grouped(ascending: bool) -> Query {
    Query::new("records")
        .group_by("tenant")
        .order_by("tenant", ascending)
        .limit(10)
}

/// The group keys, in the answer's order.
fn keys(db: &Hako, q: Query) -> Vec<String> {
    db.execute_grouped_aggregation(q)
        .expect("grouped")
        .iter()
        .map(|g: &GroupRow| match &g.key[0].1 {
            Value::String(s) => s.clone(),
            other => panic!("the group key must be the tenant string: {other:?}"),
        })
        .collect()
}

/// The grouped path applies the window: the page starts after the anchor.
#[test]
fn the_grouped_path_applies_the_window() {
    let (dir, db) = open_db("window");
    seed(&db);

    assert_eq!(keys(&db, grouped(true)), vec!["a", "b", "c"], "the groups");

    let mut q = grouped(true);
    q.start_after = Some(vec![Value::String("a".into())]);
    assert_eq!(keys(&db, q), vec!["b", "c"], "the window starts after a");

    let mut q = grouped(true);
    q.start_after = Some(vec![Value::String("b".into())]);
    assert_eq!(keys(&db, q), vec!["c"], "the window starts after b");

    let _ = std::fs::remove_dir_all(&dir);
}

/// The inclusive lower bound keeps the anchor's group.
#[test]
fn the_inclusive_bound_keeps_the_anchor() {
    let (dir, db) = open_db("inclusive");
    seed(&db);

    let mut q = grouped(true);
    q.start_at = Some(vec![Value::String("b".into())]);
    assert_eq!(keys(&db, q), vec!["b", "c"], "the inclusive bound keeps b");

    let _ = std::fs::remove_dir_all(&dir);
}

/// The descending groups answer the same window.
#[test]
fn the_descending_groups_answer_the_same_window() {
    let (dir, db) = open_db("desc");
    seed(&db);
    assert_eq!(keys(&db, grouped(false)), vec!["c", "b", "a"], "the groups");

    let mut q = grouped(false);
    q.start_after = Some(vec![Value::String("b".into())]);
    assert_eq!(keys(&db, q), vec!["a"], "after b in the descending order");

    let _ = std::fs::remove_dir_all(&dir);
}

/// The upper bounds cut the groups.
#[test]
fn the_end_bounds_cut_the_groups() {
    let (dir, db) = open_db("end");
    seed(&db);

    let mut q = grouped(true);
    q.end_at = Some(vec![Value::String("b".into())]);
    assert_eq!(keys(&db, q), vec!["a", "b"], "the inclusive upper bound");

    let mut q = grouped(true);
    q.end_before = Some(vec![Value::String("b".into())]);
    assert_eq!(keys(&db, q), vec!["a"], "the exclusive upper bound");

    let _ = std::fs::remove_dir_all(&dir);
}

/// The pages partition the groups: no group repeats and none is lost.
#[test]
fn the_pages_partition_the_groups() {
    let (dir, db) = open_db("pages");
    seed(&db);

    let mut q = grouped(true);
    q.limit = Some(1);
    let page1 = keys(&db, q);
    assert_eq!(page1, vec!["a"], "the first page");

    let mut q = grouped(true);
    q.limit = Some(1);
    q.start_after = Some(vec![Value::String("a".into())]);
    let page2 = keys(&db, q);
    assert_eq!(page2, vec!["b"], "the page after a");

    let mut q = grouped(true);
    q.limit = Some(1);
    q.start_after = Some(vec![Value::String("b".into())]);
    let page3 = keys(&db, q);
    assert_eq!(page3, vec!["c"], "the page after b");

    let mut all = page1.clone();
    all.extend(page2.clone());
    all.extend(page3.clone());
    assert_eq!(all, vec!["a", "b", "c"], "the pages cover the groups once");

    let _ = std::fs::remove_dir_all(&dir);
}

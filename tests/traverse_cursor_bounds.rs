//! The traverse path's cursor window (#486).
//!
//! The traverse executor runs its own BFS/Dijkstra walk and sorts the
//! hits - it never walks the index scan the planner baked the cursor
//! bounds into. Without the window the answer is the FIRST page again
//! (every page repeats the anchor's rows).
//!
//! The rule is the index paths' rule (#480/#482): the cursor names a POINT
//! in the ORDER BY key space and the rows that share it (the tie group)
//! follow it. An EXCLUSIVE bound (`start_after` / `end_before`) skips that
//! whole group, an INCLUSIVE one (`start_at` / `end_at`) keeps it.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::index::traverse::TraverseDir;
use hakodb::query::builder::traverse_filter;
use hakodb::query::query::Query;
use std::path::PathBuf;
use std::time::Duration;

fn open_db(name: &str) -> (PathBuf, Hako) {
    let dir = std::env::temp_dir().join(format!(
        "hakodb-traverse-cursor-{}-{}",
        name,
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");
    (dir, db)
}

/// The chain a -> b -> c -> d -> e. The walk from `a` hits b, c, d, e;
/// `c` and `d` share the group `g3` (the tie group).
fn seed(db: &Hako) {
    db.create_traverse_index("docs").expect("traverse index");
    for (id, next, grp) in [
        ("a", Some("b"), "g1"),
        ("b", Some("c"), "g2"),
        ("c", Some("d"), "g3"),
        ("d", Some("e"), "g3"),
        ("e", None, "g4"),
    ] {
        let mut doc = HakoDoc::default();
        if let Some(next) = next {
            doc.insert(
                "link",
                Value::Reference {
                    collection: "docs".into(),
                    doc_id: next.into(),
                },
            );
        }
        doc.insert("grp", Value::String(grp.into()));
        db.put("docs", id, &doc).expect("put");
    }
    assert!(db.await_quiescent(Duration::from_secs(60)), "quiescent");
}

/// The walk query, ordered by the group (the default direction).
fn trav(ascending: bool) -> Query {
    let f = traverse_filter("docs", "a", TraverseDir::Outgoing, None, 5);
    Query::new("docs")
        .where_filter(&f.field, f.op, f.value)
        .order_by("grp", ascending)
        .limit(10)
}

/// The walk query ordered by the group and the id (a unique tuple).
fn trav_unique(ascending: bool) -> Query {
    let f = traverse_filter("docs", "a", TraverseDir::Outgoing, None, 5);
    Query::new("docs")
        .where_filter(&f.field, f.op, f.value)
        .order_by("grp", ascending)
        .order_by("id", ascending)
        .limit(10)
}

fn ids(db: &Hako, q: Query) -> Vec<String> {
    db.query(q).expect("query").into_iter().map(|(id, _)| id).collect()
}

/// The walk itself: b(g2), c(g3), d(g3), e(g4).
#[test]
fn the_walk_is_the_seeded_set() {
    let (dir, db) = open_db("walk");
    seed(&db);
    assert_eq!(ids(&db, trav(true)), vec!["b", "c", "d", "e"]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The exclusive lower bound skips the anchor's whole tie group.
#[test]
fn the_exclusive_bound_skips_the_anchor_tie_group() {
    let (dir, db) = open_db("exclusive");
    seed(&db);

    let mut q = trav(true);
    q.start_after = Some(vec![Value::String("g2".into())]);
    assert_eq!(ids(&db, q), vec!["c", "d", "e"], "the window starts after g2");

    let mut q = trav(true);
    q.start_after = Some(vec![Value::String("g3".into())]);
    assert_eq!(ids(&db, q), vec!["e"], "the whole g3 tie group is skipped");

    let _ = std::fs::remove_dir_all(&dir);
}

/// The inclusive lower bound keeps the anchor's tie group.
#[test]
fn the_inclusive_bound_keeps_the_anchor_tie_group() {
    let (dir, db) = open_db("inclusive");
    seed(&db);

    let mut q = trav(true);
    q.start_at = Some(vec![Value::String("g3".into())]);
    assert_eq!(
        ids(&db, q),
        vec!["c", "d", "e"],
        "the inclusive bound keeps the tie group"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The descending walk answers the same window.
#[test]
fn the_descending_walk_answers_the_same_window() {
    let (dir, db) = open_db("desc");
    seed(&db);
    // The tie group (c, d) keeps the walk's order: the sort is stable.
    assert_eq!(ids(&db, trav(false)), vec!["e", "c", "d", "b"]);

    let mut q = trav(false);
    q.start_after = Some(vec![Value::String("g3".into())]);
    assert_eq!(
        ids(&db, q),
        vec!["b"],
        "after g3 in the descending order"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The upper bounds cut the walk.
#[test]
fn the_end_bounds_cut_the_walk() {
    let (dir, db) = open_db("end");
    seed(&db);

    let mut q = trav(true);
    q.end_at = Some(vec![Value::String("g3".into())]);
    assert_eq!(
        ids(&db, q),
        vec!["b", "c", "d"],
        "the inclusive upper bound keeps the tie group"
    );

    let mut q = trav(true);
    q.end_before = Some(vec![Value::String("g3".into())]);
    assert_eq!(
        ids(&db, q),
        vec!["b"],
        "the exclusive upper bound skips the tie group"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The pages partition the walk: no row repeats and none is lost. The
/// page-sized walk cap must not drop the rows the window keeps.
#[test]
fn the_pages_partition_the_walk() {
    let (dir, db) = open_db("pages");
    seed(&db);

    let mut q = trav_unique(true);
    q.limit = Some(2);
    let page1 = ids(&db, q);
    assert_eq!(page1, vec!["b", "c"], "the first page");

    let mut q = trav_unique(true);
    q.limit = Some(2);
    q.start_after = Some(vec![
        Value::String("g3".into()),
        Value::String("c".into()),
    ]);
    let page2 = ids(&db, q);
    assert_eq!(page2, vec!["d", "e"], "the page after the anchor row");

    let mut all = page1.clone();
    all.extend(page2.clone());
    assert_eq!(all, vec!["b", "c", "d", "e"], "the pages cover the walk once");

    let _ = std::fs::remove_dir_all(&dir);
}

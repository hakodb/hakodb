//! The traverse path's ORDER BY must rank the WHOLE hit set (#488).
//!
//! The walk is capped at the page size (`limit + offset`), so the sort
//! only ever saw the page-sized **prefix** of the walk: the ORDER BY
//! ranked the wrong row set (the rows the walk never reached were not in
//! the answer).
//!
//! The cap is right when the output order IS the walk order (no ORDER BY:
//! the BFS order is the answer). With an ORDER BY the sort needs every
//! hit - the same rule the cursor path follows (#486: a cursor page walks
//! the whole reachable set, because the window filters the sorted set).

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
        "hakodb-traverse-order-{}-{}",
        name,
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");
    (dir, db)
}

/// The chain a -> b -> c -> d -> e. The walk from `a` hits b, c, d, e -
/// in the walk order the groups are g9, g1, g2, g3, so the sorted order
/// and the walk order differ.
fn seed(db: &Hako) {
    db.create_traverse_index("docs").expect("traverse index");
    for (id, next, grp) in [
        ("a", Some("b"), "g0"),
        ("b", Some("c"), "g9"),
        ("c", Some("d"), "g1"),
        ("d", Some("e"), "g2"),
        ("e", None, "g3"),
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
fn trav(ascending: bool, limit: usize) -> Query {
    let f = traverse_filter("docs", "a", TraverseDir::Outgoing, None, 5);
    Query::new("docs")
        .where_filter(&f.field, f.op, f.value)
        .order_by("grp", ascending)
        .limit(limit)
}

/// The walk query without an ORDER BY (the BFS order is the answer).
fn trav_unordered(limit: usize) -> Query {
    let f = traverse_filter("docs", "a", TraverseDir::Outgoing, None, 5);
    Query::new("docs")
        .where_filter(&f.field, f.op, f.value)
        .limit(limit)
}

fn ids(db: &Hako, q: Query) -> Vec<String> {
    db.query(q).expect("query").into_iter().map(|(id, _)| id).collect()
}

/// The ORDER BY ranks every hit, not the page-sized prefix of the walk.
#[test]
fn the_order_by_ranks_the_whole_walk() {
    let (dir, db) = open_db("order");
    seed(&db);

    // The walk hits b(g9), c(g1), d(g2), e(g3): the ascending order is
    // c, d, e, b and the descending order is b, e, d, c.
    assert_eq!(
        ids(&db, trav(true, 2)),
        vec!["c", "d"],
        "the ascending page is the two smallest groups of the WHOLE walk"
    );
    assert_eq!(
        ids(&db, trav(false, 2)),
        vec!["b", "e"],
        "the descending page is the two largest groups of the WHOLE walk"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The unordered walk keeps its page: the BFS order is the answer and the
/// cap is the page size.
#[test]
fn the_unordered_walk_keeps_its_page() {
    let (dir, db) = open_db("unordered");
    seed(&db);

    assert_eq!(
        ids(&db, trav_unordered(2)),
        vec!["b", "c"],
        "the first two hits in the walk order"
    );
    assert_eq!(
        ids(&db, trav_unordered(10)),
        vec!["b", "c", "d", "e"],
        "every hit"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The cursor window's answer does not move (#486): the cursor page is the
/// rows after the anchor in the ORDER BY of the whole walk.
#[test]
fn the_cursor_window_does_not_move() {
    let (dir, db) = open_db("cursor");
    seed(&db);

    let mut q = trav(true, 2);
    q.start_after = Some(vec![Value::String("g1".into())]);
    assert_eq!(
        ids(&db, q),
        vec!["d", "e"],
        "the page after the anchor in the ascending order"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

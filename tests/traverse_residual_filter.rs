//! The traverse path's residual filter must not cut the page short (#494).
//!
//! The walk is capped at `limit + offset` **candidates**, but the residual
//! filter (a filter on a field other than the traverse marker) runs
//! **after** the walk. The cap therefore counted the wrong thing: the
//! page was cut over the candidates and then most of them were dropped,
//! so the page came up short - and with an OFFSET the skip landed in
//! the middle of a truncated set, so rows were lost between the pages.
//!
//! The scan path's contract is the same: a residual filter walks the
//! whole set and cuts the page **after** the filter.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::index::traverse::TraverseDir;
use hakodb::query::builder::traverse_filter;
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;
use std::path::PathBuf;
use std::time::Duration;

/// The chain n00 -> n01 -> ... -> n11.
const NODES: usize = 12;

fn open_db(name: &str) -> (PathBuf, Hako) {
    let dir = std::env::temp_dir().join(format!(
        "hakodb-traverse-residual-{}-{}",
        name,
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");
    (dir, db)
}

/// The chain, with the tag "keep" on every odd node (6 hits in the walk:
/// n01, n03, n05, n07, n09, n11).
fn seed(db: &Hako) {
    db.create_traverse_index("g").expect("traverse index");
    for i in 0..NODES {
        let mut doc = HakoDoc::default();
        if i + 1 < NODES {
            doc.insert(
                "link",
                Value::Reference {
                    collection: "g".into(),
                    doc_id: format!("n{:02}", i + 1),
                },
            );
        }
        doc.insert(
            "tag",
            Value::String(if i % 2 == 1 { "keep".into() } else { "drop".into() }),
        );
        db.put_owned("g", &format!("n{i:02}"), doc).expect("put");
    }
    assert!(db.await_quiescent(Duration::from_secs(60)), "quiescent");
}

/// The walk query with the residual filter.
fn trav(limit: usize, offset: usize) -> Query {
    let f = traverse_filter("g", "n00", TraverseDir::Outgoing, None, NODES);
    Query::new("g")
        .where_filter(&f.field, f.op, f.value)
        .where_filter("tag", Operator::Eq, Value::String("keep".into()))
        .limit(limit)
        .offset(offset)
}

/// The same walk without the residual filter.
fn trav_unfiltered(limit: usize) -> Query {
    let f = traverse_filter("g", "n00", TraverseDir::Outgoing, None, NODES);
    Query::new("g")
        .where_filter(&f.field, f.op, f.value)
        .limit(limit)
}

fn ids(db: &Hako, q: Query) -> Vec<String> {
    db.query(q).expect("query").into_iter().map(|(id, _)| id).collect()
}

/// The page holds the rows it was asked for: the residual filter must not
/// shorten it.
#[test]
fn the_residual_filter_page_is_full() {
    let (dir, db) = open_db("page");
    seed(&db);

    assert_eq!(
        ids(&db, trav(3, 0)),
        vec!["n01", "n03", "n05"],
        "the page holds three matching rows, not the three walked candidates"
    );
    assert_eq!(
        ids(&db, trav(6, 0)),
        vec!["n01", "n03", "n05", "n07", "n09", "n11"],
        "every matching row in the walk"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The pages partition the walk: the OFFSET skips rows, not candidates.
#[test]
fn the_offset_skips_no_rows() {
    let (dir, db) = open_db("offset");
    seed(&db);

    assert_eq!(
        ids(&db, trav(2, 1)),
        vec!["n03", "n05"],
        "the second page continues after the first page's rows"
    );
    assert_eq!(
        ids(&db, trav(2, 4)),
        vec!["n09", "n11"],
        "the last page is not empty while matching rows are left"
    );
    assert!(
        ids(&db, trav(2, 6)).is_empty(),
        "past the last match the walk is empty"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The unfiltered walk keeps its page: the BFS order IS the answer and
/// there is nothing to match, so the cap stays where it belongs.
#[test]
fn the_unfiltered_walk_keeps_its_page() {
    let (dir, db) = open_db("unfiltered");
    seed(&db);

    assert_eq!(
        ids(&db, trav_unfiltered(3)),
        vec!["n01", "n02", "n03"],
        "the first three hits in the walk order"
    );
    assert_eq!(
        ids(&db, trav_unfiltered(20)),
        vec!["n01", "n02", "n03", "n04", "n05", "n06", "n07", "n08", "n09", "n10", "n11"],
        "every hit"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

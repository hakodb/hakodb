//! The traverse path's ORDER BY must read a DOTTED path (#496).
//!
//! The traverse path read the ORDER BY value with a flat field lookup
//! (`doc.get`), while the decoded path (`doc.get_path`), the projected
//! path (`projected_order_value`) and the composite index read the
//! path. A dotted ORDER BY therefore sorted by nothing on the traverse
//! path: every row's value was `None`, every row compared equal and
//! the page kept the walk order.
//!
//! The cursor window has the same shape - it lives in the ORDER BY key
//! space, so it read `Value::Null` for every row and an exclusive
//! bound dropped the whole page.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::index::traverse::TraverseDir;
use hakodb::query::builder::traverse_filter;
use hakodb::query::query::Query;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

const NODES: usize = 12;

fn open_db(name: &str) -> (PathBuf, Hako) {
    let dir = std::env::temp_dir().join(format!(
        "hakodb-traverse-dotted-{}-{}",
        name,
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");
    (dir, db)
}

/// The nested age: a scattered permutation, so the sorted order and the
/// walk order differ.
fn age_of(i: usize) -> i64 {
    ((i * 5) % 7) as i64
}

/// The chain n00 -> n01 -> ... -> n11. The walk from `n00` hits
/// n01..n11.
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
            "profile",
            Value::Map(vec![(Arc::from("age"), Value::Int(age_of(i)))]),
        );
        db.put_owned("g", &format!("n{i:02}"), doc).expect("put");
    }
    assert!(db.await_quiescent(Duration::from_secs(60)), "quiescent");
}

/// The walk query, ordered by the nested age.
fn trav(order_field: &str, ascending: bool, limit: usize) -> Query {
    let f = traverse_filter("g", "n00", TraverseDir::Outgoing, None, NODES);
    Query::new("g")
        .where_filter(&f.field, f.op, f.value)
        .order_by(order_field, ascending)
        .limit(limit)
}

fn ids(db: &Hako, q: Query) -> Vec<String> {
    db.query(q).expect("query").into_iter().map(|(id, _)| id).collect()
}

/// The rows sorted by the nested age (the walk hits n01..n11). The sort
/// is stable, so a tie group keeps the walk order in both directions.
fn sorted_by_age(ascending: bool) -> Vec<String> {
    let mut rows: Vec<(i64, String)> = (1..NODES)
        .map(|i| (age_of(i), format!("n{i:02}")))
        .collect();
    rows.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    if ascending {
        return rows.into_iter().map(|(_, id)| id).collect();
    }
    // The descending sort reverses the GROUPS, not the rows inside a
    // group (the sort is stable).
    let groups: Vec<Vec<String>> = rows
        .chunk_by(|a, b| a.0 == b.0)
        .map(|g| g.iter().map(|(_, id)| id.clone()).collect())
        .collect();
    groups.into_iter().rev().flatten().collect()
}

/// A dotted ORDER BY ranks the WHOLE walk, not the walk order.
#[test]
fn the_dotted_order_by_ranks_the_walk() {
    let (dir, db) = open_db("order");
    seed(&db);

    let expect = sorted_by_age(true);
    assert_eq!(
        ids(&db, trav("profile.age", true, NODES)),
        expect,
        "the ascending page is the whole walk sorted by the nested age"
    );

    let expect_desc = sorted_by_age(false);
    assert_eq!(
        ids(&db, trav("profile.age", false, NODES)),
        expect_desc,
        "the descending page is the whole walk sorted by the nested age"
    );

    // The page is cut from the sorted set.
    assert_eq!(
        ids(&db, trav("profile.age", true, 3)),
        expect[..3].to_vec(),
        "the first three rows of the sorted walk"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The cursor window reads the same dotted value the sort does.
#[test]
fn the_dotted_cursor_window_reads_the_path() {
    let (dir, db) = open_db("cursor");
    seed(&db);

    let expect = sorted_by_age(true);

    // The anchor: the first row's nested age.
    let anchor = expect[0].clone();
    let age: i64 = age_of(anchor[1..].parse::<usize>().unwrap());
    let mut q = trav("profile.age", true, 3);
    q.start_after = Some(vec![Value::Int(age)]);
    let want: Vec<String> = expect
        .iter()
        .filter(|id| {
            age_of(id[1..].parse::<usize>().unwrap()) > age
        })
        .take(3)
        .cloned()
        .collect();
    assert_eq!(
        ids(&db, q),
        want,
        "the exclusive bound skips the anchor's tie group and keeps the rest"
    );

    // The inclusive bound keeps the anchor's tie group.
    let mut q = trav("profile.age", true, 3);
    q.start_at = Some(vec![Value::Int(age)]);
    let want: Vec<String> = expect
        .iter()
        .filter(|id| age_of(id[1..].parse::<usize>().unwrap()) >= age)
        .take(3)
        .cloned()
        .collect();
    assert_eq!(
        ids(&db, q),
        want,
        "the inclusive bound keeps the anchor's tie group"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The flat ORDER BY is unchanged (the dotted lookup keeps a flat
/// field's behavior).
#[test]
fn the_flat_order_by_is_unchanged() {
    let (dir, db) = open_db("flat");
    seed(&db);

    // The walk order.
    let walk: Vec<String> = (1..NODES).map(|i| format!("n{i:02}")).collect();
    assert_eq!(ids(&db, trav("id", true, NODES)), walk);

    let _ = std::fs::remove_dir_all(&dir);
}

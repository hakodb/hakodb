//! #545: the plan cache must not collide on an **array-valued cursor
//! anchor**.
//!
//! The plan cache's key hashes the cursor anchors with the shallow
//! `hash_value`, which hashes a `Value::Array` by its discriminant only:
//! two different array anchors got the same key, and the second query ran
//! the first query's plan - with the first query's cursor window - so it
//! answered the wrong page.

use std::path::PathBuf;
use std::time::Duration;

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::query::order::OrderBy;
use hakodb::query::query::Query;

fn open(label: &str) -> (PathBuf, Hako) {
    let dir = std::env::temp_dir().join(format!(
        "hako-cursor-array-{label}-{}",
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

/// The two pages must come from their OWN anchors.
#[test]
fn an_array_valued_cursor_anchor_pages_from_its_own_anchor() {
    let (dir, db) = open("anchor");
    for (id, v) in [("a", 1i64), ("b", 2), ("c", 3)] {
        let mut d = HakoDoc::default();
        d.insert("arr", Value::Array(vec![Value::Int(v)]));
        d.insert("tag", Value::String("t".into()));
        db.put_owned("recs", id, d).expect("put");
    }
    // The index makes the collection's plans CACHEABLE (an unindexed
    // collection never caches a plan, so the collision cannot show).
    db.create_index("recs", "tag").expect("index");
    assert!(db.await_quiescent(Duration::from_secs(30)));

    let q = |v: i64| {
        let mut q = Query::new("recs");
        q.order_by.push(OrderBy {
            field: "arr".into(),
            ascending: true,
        });
        q.start_at = Some(vec![Value::Array(vec![Value::Int(v)])]);
        q.limit = Some(10);
        q
    };
    let ids = |rows: Vec<(String, HakoDoc)>| {
        rows.into_iter().map(|(id, _)| id).collect::<Vec<String>>()
    };

    // The page after the anchor [2] keeps the anchor's tie group: the rows
    // [2] and [3].
    assert_eq!(ids(db.query(q(2)).expect("query")), vec!["b", "c"]);

    // The page after the anchor [1] keeps every row - the second query
    // must NOT reuse the first query's plan (and its window).
    assert_eq!(ids(db.query(q(1)).expect("query")), vec!["a", "b", "c"]);

    // The same anchor again still hits the cached plan (the key stays a
    // pure function of the query shape).
    assert_eq!(ids(db.query(q(1)).expect("query")), vec!["a", "b", "c"]);

    let _ = std::fs::remove_dir_all(&dir);
}

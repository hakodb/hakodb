//! The scan path's cursor window (#482).
//!
//! The index paths bake the cursor bounds into their walk. A scan that
//! cannot (the ORDER BY is not served by an index) must apply the window
//! itself - otherwise the window is ignored and every page is the FIRST
//! page again.
//!
//! The rule is the index paths' rule: the cursor names a POINT in the
//! order and the documents that share it (the tie group) follow it. An
//! EXCLUSIVE bound (`start_after` / `end_before`) skips that whole group,
//! an INCLUSIVE one (`start_at` / `end_at`) keeps it.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::index::composite::definition::SortDirection;
use hakodb::query::query::Query;
use std::path::PathBuf;
use std::time::Duration;

const N: usize = 24;

fn open_db(name: &str) -> (PathBuf, Hako) {
    let dir = std::env::temp_dir().join(format!("hakodb-scan-cursor-{}-{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");
    (dir, db)
}

/// `cat` cycles over 4 values, `name` is unique: every tuple is unique.
fn seed(db: &Hako, collection: &str) {
    for i in 0..N {
        let mut doc = HakoDoc::default();
        doc.insert("cat", Value::String(format!("c{}", i % 4)));
        doc.insert("name", Value::String(format!("n{i:02}")));
        db.put(collection, &format!("d{i:02}"), &doc).expect("put");
    }
}

/// The same documents, but three of them share one tuple (`c0`,`n00`).
fn seed_with_ties(db: &Hako, collection: &str) {
    seed(db, collection);
    for (id, cat) in [("t0", "c0"), ("t1", "c0"), ("t2", "c0")] {
        let mut doc = HakoDoc::default();
        doc.insert("cat", Value::String(cat.into()));
        doc.insert("name", Value::String("n00".into()));
        db.put(collection, id, &doc).expect("put");
    }
}

fn ids(db: &Hako, q: Query) -> Vec<String> {
    db.query(q).expect("query").into_iter().map(|(id, _)| id).collect()
}

/// The ORDER BY values of the rows, in the answer's order. The ids inside a
/// tie group follow the scan's order (the parallel scan has no tiebreak),
/// so the VALUES are the comparable thing.
fn tuples(db: &Hako, q: Query) -> Vec<(String, String)> {
    db.query(q)
        .expect("query")
        .into_iter()
        .map(|(_, doc)| {
            (
                doc.get("cat").cloned().expect("cat").to_json().to_string(),
                doc.get("name").cloned().expect("name").to_json().to_string(),
            )
        })
        .collect()
}

fn order_by_cat_name(collection: &str, ascending: bool) -> Query {
    Query::new(collection)
        .order_by("cat", ascending)
        .order_by("name", ascending)
        .limit(N + 16)
}

fn composite(db: &Hako, collection: &str, desc: bool) {
    let direction = if desc { SortDirection::Desc } else { SortDirection::Asc };
    db.create_composite_index(
        collection,
        vec![
            ("cat".to_string(), direction.clone()),
            ("name".to_string(), direction),
        ],
    )
    .expect("composite");
    assert!(db.await_quiescent(Duration::from_secs(60)), "quiescent");
}

/// The scan path applies the window: the page starts after the anchor's
/// whole tie group, not at the first row again.
#[test]
fn the_scan_path_applies_the_window() {
    let (dir, db) = open_db("scan");
    seed(&db, "scan");

    let full = tuples(&db, order_by_cat_name("scan", true));
    assert_eq!(full.len(), N, "the seeded rows");

    let mut q = order_by_cat_name("scan", true);
    q.start_after = Some(vec![Value::String("c0".into()), Value::String("n00".into())]);
    let after = tuples(&db, q);

    // The anchor's group is one row here (every tuple is unique), so the
    // window is everything after it.
    let expected: Vec<(String, String)> = full
        .iter()
        .skip_while(|(cat, name)| cat != "\"c0\"" || name != "\"n00\"")
        .skip(1)
        .cloned()
        .collect();
    assert_eq!(after, expected, "the window starts after the anchor");
    assert_eq!(after.len(), N - 1, "the anchor does not repeat");
    assert_ne!(after.first(), full.first(), "the page is not the first page");

    let _ = std::fs::remove_dir_all(&dir);
}

/// The index must not change the answer: the same window on an indexed
/// collection answers the same rows as on an unindexed one.
#[test]
fn the_index_does_not_change_the_answer() {
    let (dir, db) = open_db("parity");
    seed(&db, "scan");
    seed(&db, "indexed");
    composite(&db, "indexed", false);

    let anchor = vec![Value::String("c0".into()), Value::String("n00".into())];
    let page = |collection: &str| {
        let mut q = order_by_cat_name(collection, true);
        q.start_after = Some(anchor.clone());
        tuples(&db, q)
    };
    assert_eq!(page("scan"), page("indexed"), "the same window either way");

    let _ = std::fs::remove_dir_all(&dir);
}

/// The descending scan answers the same window.
#[test]
fn the_descending_scan_answers_the_same_window() {
    let (dir, db) = open_db("desc");
    seed(&db, "scan");
    seed(&db, "indexed");
    composite(&db, "indexed", true);

    let full = tuples(&db, order_by_cat_name("scan", false));
    assert_eq!(full.len(), N, "the seeded rows");

    // An anchor in the middle of the DESCENDING order.
    let anchor = vec![Value::String("c1".into()), Value::String("n01".into())];
    let mut q = order_by_cat_name("scan", false);
    q.start_after = Some(anchor.clone());
    let after = tuples(&db, q);

    let mut q = order_by_cat_name("indexed", false);
    q.start_after = Some(anchor);
    let after_indexed = tuples(&db, q);

    let expected: Vec<(String, String)> = full
        .iter()
        .skip_while(|(cat, name)| cat != "\"c1\"" || name != "\"n01\"")
        .skip(1)
        .cloned()
        .collect();
    assert_eq!(after, expected, "the window starts after the anchor");
    assert_eq!(after, after_indexed, "the same window either way");
    assert_eq!(after.len(), expected.len(), "the anchor does not repeat");
    assert!(
        !after.contains(&("\"c1\"".into(), "\"n01\"".into())),
        "the anchor is not in the page"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// `start_after` skips the anchor's whole tie group.
#[test]
fn the_exclusive_bound_skips_the_whole_tie_group() {
    let (dir, db) = open_db("exclusive");
    seed_with_ties(&db, "scan");

    let mut q = order_by_cat_name("scan", true);
    q.start_after = Some(vec![Value::String("c0".into()), Value::String("n00".into())]);
    let after = tuples(&db, q);

    assert!(
        !after.contains(&("\"c0\"".into(), "\"n00\"".into())),
        "the whole tie group is skipped: {after:?}"
    );
    // The group of three plus the anchor row are gone.
    assert_eq!(after.len(), N + 3 - 4, "the group is skipped: {after:?}");
    assert_eq!(
        after.first(),
        Some(&("\"c0\"".to_string(), "\"n04\"".to_string())),
        "the next tuple"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// `start_at` keeps the anchor's whole tie group.
#[test]
fn the_inclusive_bound_keeps_the_tie_group() {
    let (dir, db) = open_db("inclusive");
    seed_with_ties(&db, "scan");

    let mut q = order_by_cat_name("scan", true);
    q.start_at = Some(vec![Value::String("c0".into()), Value::String("n00".into())]);
    let at = tuples(&db, q);

    assert!(
        at.contains(&("\"c0\"".into(), "\"n00\"".into())),
        "the tie group is kept: {at:?}"
    );
    // The group is the FIRST tuple, so every row is inside the window.
    assert_eq!(at.len(), N + 3, "every row is in the window: {at:?}");

    let _ = std::fs::remove_dir_all(&dir);
}

/// The end bounds: `end_at` keeps the tie group, `end_before` skips it.
#[test]
fn the_end_bounds() {
    let (dir, db) = open_db("end");
    seed_with_ties(&db, "scan");

    let anchor = vec![Value::String("c0".into()), Value::String("n00".into())];

    let mut q = order_by_cat_name("scan", true);
    q.end_at = Some(anchor.clone());
    let at = tuples(&db, q);
    assert!(
        at.contains(&("\"c0\"".into(), "\"n00\"".into())),
        "end_at keeps the group: {at:?}"
    );

    let mut q = order_by_cat_name("scan", true);
    q.end_before = Some(anchor);
    let before = tuples(&db, q);
    assert!(
        !before.contains(&("\"c0\"".into(), "\"n00\"".into())),
        "end_before skips the group: {before:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The cursor pages partition the ordered list: no repeat, no gap. Without
/// the window every page would be the first page again.
#[test]
fn the_cursor_pages_partition_the_ordered_list() {
    let (dir, db) = open_db("pages");
    seed(&db, "scan");

    let full = ids(&db, order_by_cat_name("scan", true));
    assert_eq!(full.len(), N, "the seeded rows");

    let mut seen: Vec<String> = Vec::new();
    let mut anchor: Option<Vec<Value>> = None;
    for page in 0..4 {
        let mut q = Query::new("scan").order_by("cat", true).order_by("name", true).limit(7);
        if let Some(values) = &anchor {
            q.start_after = Some(values.clone());
        }
        let rows = ids(&db, q);
        if rows.is_empty() {
            break;
        }
        for id in &rows {
            assert!(!seen.contains(id), "the row repeats: {id}");
            seen.push(id.clone());
        }
        let last = db.get("scan", rows.last().expect("a row")).expect("get").expect("doc");
        anchor = Some(vec![
            last.get("cat").cloned().expect("cat"),
            last.get("name").cloned().expect("name"),
        ]);
        if page == 3 {
            break;
        }
    }
    assert_eq!(seen, full, "the pages cover the list exactly once");

    let _ = std::fs::remove_dir_all(&dir);
}

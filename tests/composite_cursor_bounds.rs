//! The composite index's cursor window (#480).
//!
//! The cursor tuple is a POINT in the order. The documents that share it
//! (the tie group) follow the tuple's key, so a bound without the sentinel
//! keeps them: an EXCLUSIVE bound (`start_after` / `end_before`) skips the
//! whole group, an INCLUSIVE one (`start_at` / `end_at`) keeps it - the rule
//! the secondary index path already follows.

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
    let dir = std::env::temp_dir().join(format!("hakodb-cursor-{}-{}", name, std::process::id()));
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
    for i in 0..N {
        let mut doc = HakoDoc::default();
        doc.insert("cat", Value::String(format!("c{}", i % 4)));
        doc.insert("name", Value::String(format!("n{i:02}")));
        db.put(collection, &format!("d{i:02}"), &doc).expect("put");
    }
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

fn order_by_cat_name(collection: &str) -> Query {
    Query::new(collection)
        .order_by("cat", true)
        .order_by("name", true)
        .limit(N + 8)
}

/// The ORDER BY values of a row: the cursor carries exactly these.
fn tuple_of(db: &Hako, collection: &str, id: &str) -> Vec<Value> {
    let doc = db.get(collection, id).expect("get").expect("doc");
    vec![
        doc.get("cat").cloned().expect("cat"),
        doc.get("name").cloned().expect("name"),
    ]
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

/// The cursor pages must partition the ordered list: no repeat, no gap.
#[test]
fn the_cursor_pages_partition_the_ordered_list() {
    let (dir, db) = open_db("pages");
    seed(&db, "idx");
    composite(&db, "idx", false);

    let full = ids(&db, order_by_cat_name("idx"));
    assert_eq!(full.len(), N, "the seeded rows");

    let mut seen: Vec<String> = Vec::new();
    let mut anchor: Option<Vec<Value>> = None;
    for page in 0..3 {
        let mut q = order_by_cat_name("idx");
        q.limit = Some(8);
        if let Some(a) = &anchor {
            q.start_after = Some(a.clone());
        }
        let got = ids(&db, q);
        assert_eq!(got.len(), 8, "page {page} is full");
        if let Some(prev) = seen.last() {
            assert_ne!(got.first().expect("a row"), prev, "page {page} repeats the anchor");
        }
        seen.extend(got);
        anchor = Some(tuple_of(&db, "idx", seen.last().expect("a row")));
    }
    assert_eq!(seen, full, "the pages must cover the ordered list once");

    let _ = std::fs::remove_dir_all(&dir);
}

/// `start_after` skips the anchor's whole tie group.
#[test]
fn the_exclusive_bound_skips_the_whole_tie_group() {
    let (dir, db) = open_db("skip");
    seed_with_ties(&db, "idx");
    composite(&db, "idx", false);

    let full = ids(&db, order_by_cat_name("idx"));
    let anchor = vec![Value::String("c0".into()), Value::String("n00".into())];

    let mut q = order_by_cat_name("idx");
    q.start_after = Some(anchor.clone());
    let after = ids(&db, q);
    assert!(
        !after.contains(&"t0".to_string())
            && !after.contains(&"t1".to_string())
            && !after.contains(&"t2".to_string()),
        "the exclusive bound skips the tie group: {after:?}"
    );
    assert_eq!(after.len(), full.len() - 4, "the group of three plus the anchor row");

    let _ = std::fs::remove_dir_all(&dir);
}

/// `start_at` and `end_at` keep the anchor's whole tie group.
#[test]
fn the_inclusive_bound_keeps_the_tie_group() {
    let (dir, db) = open_db("keep");
    seed_with_ties(&db, "idx");
    composite(&db, "idx", false);

    let anchor = vec![Value::String("c0".into()), Value::String("n00".into())];

    let mut q = order_by_cat_name("idx");
    q.start_at = Some(anchor.clone());
    let at = ids(&db, q);
    assert!(at.contains(&"t0".to_string()), "start_at keeps the group: {at:?}");
    assert_eq!(at.len(), N + 3, "every row is in the window");

    let mut q = order_by_cat_name("idx");
    q.end_at = Some(anchor.clone());
    let end = ids(&db, q);
    assert!(end.contains(&"t0".to_string()), "end_at keeps the group: {end:?}");
    assert!(end.contains(&"t1".to_string()), "end_at keeps the group: {end:?}");
    assert!(end.contains(&"t2".to_string()), "end_at keeps the group: {end:?}");
    assert_eq!(end.len(), 4, "the group of three plus the anchor row");

    let _ = std::fs::remove_dir_all(&dir);
}

/// `end_before` skips the anchor's whole tie group.
#[test]
fn the_exclusive_end_bound_skips_the_tie_group() {
    let (dir, db) = open_db("endbefore");
    seed_with_ties(&db, "idx");
    composite(&db, "idx", false);

    let anchor = vec![Value::String("c0".into()), Value::String("n00".into())];
    let mut q = order_by_cat_name("idx");
    q.end_before = Some(anchor.clone());
    let before = ids(&db, q);
    assert!(!before.contains(&"t0".to_string()), "end_before skips the group");
    assert!(before.is_empty(), "the group is the first tuple: {before:?}");

    let _ = std::fs::remove_dir_all(&dir);
}

/// The descending composite answers the same window.
#[test]
fn the_descending_composite_answers_the_same_window() {
    let (dir, db) = open_db("desc");
    seed(&db, "idx");
    composite(&db, "idx", true);

    let full = ids(
        &db,
        Query::new("idx")
            .order_by("cat", false)
            .order_by("name", false)
            .limit(N + 8),
    );
    assert_eq!(full.len(), N, "the seeded rows");

    let anchor = tuple_of(&db, "idx", full.first().expect("a row"));
    let mut q = Query::new("idx")
        .order_by("cat", false)
        .order_by("name", false)
        .limit(N + 8);
    q.start_after = Some(anchor);
    let after = ids(&db, q);
    assert_eq!(after.len(), N - 1, "the anchor does not repeat: {after:?}");
    assert_eq!(after, full[1..].to_vec(), "the rest of the order");

    let _ = std::fs::remove_dir_all(&dir);
}

/// The ORDER BY may cover only the composite's LEADING fields. The cursor
/// bound must then be the PREFIX's window - the same rows the one-field
/// composite and the secondary index answer (#481).
#[test]
fn the_cursor_bound_on_a_prefix_of_the_composite() {
    let (dir, db) = open_db("prefix");
    seed(&db, "prefix");
    seed(&db, "whole");
    seed(&db, "secondary");
    db.create_composite_index(
        "prefix",
        vec![
            ("cat".to_string(), SortDirection::Asc),
            ("name".to_string(), SortDirection::Asc),
        ],
    )
    .expect("composite");
    db.create_composite_index("whole", vec![("cat".to_string(), SortDirection::Asc)])
        .expect("composite");
    db.create_index("secondary", "cat").expect("secondary");
    assert!(db.await_quiescent(Duration::from_secs(60)), "quiescent");

    let anchor = vec![Value::String("c0".into())];
    let page = |collection: &str| {
        let mut q = Query::new(collection).order_by("cat", true).limit(N + 8);
        q.start_after = Some(anchor.clone());
        ids(&db, q)
    };

    let prefix_rows = page("prefix");
    let whole_rows = page("whole");
    let secondary_rows = page("secondary");
    assert_eq!(prefix_rows, whole_rows, "the prefix bound is the one-field bound");
    assert_eq!(prefix_rows, secondary_rows, "the prefix bound is the secondary bound");
    // The window really skips the cursor's group (a quarter of the rows).
    assert_eq!(prefix_rows.len(), N - N / 4, "the c0 group is skipped");
    assert!(!prefix_rows.contains(&"d00".to_string()), "the group is skipped");

    let _ = std::fs::remove_dir_all(&dir);
}

/// The composite and the secondary index answer the same window: the cursor
/// contract does not depend on WHICH index serves the order.
#[test]
fn the_composite_and_the_secondary_answer_the_same_window() {
    let (dir, db) = open_db("parity");
    seed(&db, "composite");
    seed(&db, "secondary");
    // One field: the cursor tuple covers the WHOLE composite, so the two
    // paths build the same window.
    db.create_composite_index("composite", vec![("cat".to_string(), SortDirection::Asc)])
        .expect("composite");
    db.create_index("secondary", "cat").expect("secondary");
    assert!(db.await_quiescent(Duration::from_secs(60)), "quiescent");

    let anchor = vec![Value::String("c0".into())];
    let mut qc = Query::new("composite").order_by("cat", true).limit(N + 8);
    qc.start_after = Some(anchor.clone());
    let mut qs = Query::new("secondary").order_by("cat", true).limit(N + 8);
    qs.start_after = Some(anchor.clone());

    let composite_rows = ids(&db, qc);
    let secondary_rows = ids(&db, qs);
    assert_eq!(composite_rows, secondary_rows, "the two paths agree");

    let _ = std::fs::remove_dir_all(&dir);
}

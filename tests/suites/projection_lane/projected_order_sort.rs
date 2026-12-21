//! Regression (issue #397): a projected query whose ORDER BY is not
//! satisfied by the scan must still return the rows in the requested
//! order - the projection must not change the order.
//!
//! The projected decode appended the ORDER BY fields to the projected
//! field list, which broke `HakoDoc.fields`' documented "sorted by name"
//! invariant. `HakoDoc::get_path` looks a field up with a binary search,
//! so the lookup missed a field that IS there: every row compared
//! `None` against `None` and the rows kept the scan order.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;

fn temp_dir() -> std::path::PathBuf {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "hako-proj-order-sort-{}-{}",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&path);
    path
}

/// 12 documents, all with key = 1: the order is decided by the name.
/// The names are NOT in the insertion order, so a query that answers the
/// scan order is visible.
const NAMES: [&str; 12] = [
    "b0", "b2", "b4", "b6", "b8", "b10", "a001", "a003", "a005", "a007", "a009", "a011",
];

/// The age of document i: distinct, and NOT in the name order.
fn age_of(i: usize) -> i64 {
    ((i * 7) % 12) as i64
}

/// The row ids in the order the query returned them.
fn ids_in_order(db: &Hako, q: Query) -> Vec<String> {
    db.query(q)
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

/// The ids in the order the names sort in.
fn ids_by_name() -> Vec<String> {
    let mut pairs: Vec<(&str, String)> = NAMES
        .iter()
        .enumerate()
        .map(|(i, name)| (*name, format!("d{i:02}")))
        .collect();
    pairs.sort_by(|a, b| a.0.cmp(b.0));
    pairs.into_iter().map(|(_, id)| id).collect()
}

/// The ids in the order the ages sort in.
fn ids_by_age() -> Vec<String> {
    let mut pairs: Vec<(i64, String)> = (0..NAMES.len())
        .map(|i| (age_of(i), format!("d{i:02}")))
        .collect();
    pairs.sort_by_key(|(age, _)| *age);
    pairs.into_iter().map(|(_, id)| id).collect()
}

fn open() -> Hako {
    let dir = temp_dir();
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");
    let mut batch = Vec::new();
    for (i, name) in NAMES.iter().enumerate() {
        let mut doc = HakoDoc::default();
        doc.insert("key", Value::Int(1));
        doc.insert("name", Value::String((*name).into()));
        doc.insert("age", Value::Int(age_of(i)));
        doc.insert("zone", Value::String(format!("z{i:02}")));
        batch.push(BatchMutation::Put {
            collection: "records".into(),
            doc_id: format!("d{i:02}"),
            doc,
        });
    }
    db.write_batch(batch).expect("seed");
    // A secondary index on "key": the scan rides it, so it does not
    // satisfy the order on "name" / "age".
    db.create_index("records", "key").expect("secondary");
    db
}

#[test]
fn projected_query_keeps_the_order_the_scan_does_not_satisfy() {
    let db = open();

    let order = |projection: bool| {
        let mut q = Query::new("records")
            .where_filter("key", Operator::Gt, Value::Int(0))
            .order_by("key", true)
            .order_by("name", true);
        if projection {
            q = q.select_fields(vec!["name".into()]);
        }
        ids_in_order(&db, q)
    };

    let plain = order(false);
    let projected = order(true);
    assert_eq!(plain.len(), NAMES.len());
    assert_eq!(plain, ids_by_name(), "the plain query is not sorted");
    assert_eq!(
        projected, plain,
        "the projection changed the order: {projected:?} vs {plain:?}"
    );
}

#[test]
fn projected_query_keeps_the_order_of_one_field_outside_the_projection() {
    let db = open();

    let order = |projection: bool| {
        let mut q = Query::new("records")
            .where_filter("key", Operator::Gt, Value::Int(0))
            .order_by("age", true);
        if projection {
            // "age" is the ORDER BY field and it is NOT in the projection.
            // The projected list has to be wide enough for the appended
            // field to break the binary search ("age" sorts before both
            // projected names).
            q = q.select_fields(vec!["name".into(), "zone".into()]);
        }
        ids_in_order(&db, q)
    };

    let plain = order(false);
    let projected = order(true);
    assert_eq!(plain, ids_by_age(), "the plain query is not sorted");
    assert_eq!(
        projected, plain,
        "the projection changed the order: {projected:?} vs {plain:?}"
    );
}

// --- issue #467: a DOTTED ORDER BY ------------------------------------
//
// The ORDER BY names a nested value (`profile.nick`), not a body field.
// The projected decode looked the field up by its literal name, so the
// row carried no `profile` at all, the sort's `get_path("profile.nick")`
// read `None` for every row, every row compared equal and the rows kept
// the scan order.

/// The nested values that decide the order - not in the insertion order.
const NICKS: [&str; 12] = [
    "b0", "b2", "b4", "b6", "b8", "b10", "a001", "a003", "a005", "a007", "a009", "a011",
];

fn open_nested() -> Hako {
    let dir = temp_dir();
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");
    let mut batch = Vec::new();
    for (i, nick) in NICKS.iter().enumerate() {
        let mut doc = HakoDoc::default();
        doc.insert("key", Value::Int(1));
        doc.insert("name", Value::String(format!("n{i:02}")));
        doc.insert("zone", Value::String(format!("z{i:02}")));
        doc.insert(
            "profile",
            Value::Map(vec![
                ("nick".into(), Value::String((*nick).into())),
                ("other".into(), Value::Int(i as i64)),
            ]),
        );
        batch.push(BatchMutation::Put {
            collection: "records".into(),
            doc_id: format!("d{i:02}"),
            doc,
        });
    }
    db.write_batch(batch).expect("seed");
    // A secondary index on "key": the scan rides it, so it does not
    // satisfy the order on "profile.nick".
    db.create_index("records", "key").expect("secondary");
    db
}

/// The ids in the order the nicks sort in.
fn ids_by_nick() -> Vec<String> {
    let mut pairs: Vec<(&str, String)> = NICKS
        .iter()
        .enumerate()
        .map(|(i, nick)| (*nick, format!("d{i:02}")))
        .collect();
    pairs.sort_by(|a, b| a.0.cmp(b.0));
    pairs.into_iter().map(|(_, id)| id).collect()
}

#[test]
fn projected_query_keeps_the_order_of_a_dotted_order_by() {
    let db = open_nested();

    let order = |projection: bool| {
        let mut q = Query::new("records")
            .where_filter("key", Operator::Gt, Value::Int(0))
            .order_by("profile.nick", true);
        if projection {
            q = q.select_fields(vec!["name".into()]);
        }
        ids_in_order(&db, q)
    };

    let plain = order(false);
    let projected = order(true);
    assert_eq!(plain.len(), NICKS.len());
    assert_eq!(plain, ids_by_nick(), "the plain query is not sorted");
    assert_eq!(
        projected, plain,
        "the projection changed the order: {projected:?} vs {plain:?}"
    );
}

#[test]
fn projected_query_keeps_the_order_of_a_dotted_order_by_without_an_index() {
    let db = open_nested();

    // A filter no index serves: the matcher decodes the projection (the
    // other projected path).
    let order = |projection: bool| {
        let mut q = Query::new("records")
            .where_filter("zone", Operator::Ne, Value::String("none".into()))
            .order_by("profile.nick", true);
        if projection {
            q = q.select_fields(vec!["name".into()]);
        }
        ids_in_order(&db, q)
    };

    let plain = order(false);
    let projected = order(true);
    assert_eq!(plain.len(), NICKS.len());
    assert_eq!(plain, ids_by_nick(), "the plain query is not sorted");
    assert_eq!(
        projected, plain,
        "the projection changed the order: {projected:?} vs {plain:?}"
    );
}

#[test]
fn projected_query_keeps_the_order_when_the_projection_prunes_the_order_by_subtree() {
    let db = open_nested();

    // The projection names the same top-level field, but another subpath:
    // the ORDER BY subtree is pruned away by the projection.
    let q = Query::new("records")
        .where_filter("key", Operator::Gt, Value::Int(0))
        .order_by("profile.nick", true)
        .select_fields(vec!["profile.other".into()]);
    let projected = ids_in_order(&db, q);
    assert_eq!(
        projected,
        ids_by_nick(),
        "the projection changed the order: {projected:?}"
    );
}

#[test]
fn projected_ffi_query_keeps_the_order_of_a_dotted_order_by() {
    let db = open_nested();

    let query = Query::new("records")
        .where_filter("key", Operator::Gt, Value::Int(0))
        .order_by("profile.nick", true);
    let rows = db
        .query_projected_zero_copy(query, &["name".into()])
        .expect("projected query");
    let ids: Vec<String> = rows.into_iter().map(|(id, _)| id).collect();
    assert_eq!(ids.len(), NICKS.len());
    assert_eq!(
        ids,
        ids_by_nick(),
        "the FFI projected path changed the order: {ids:?}"
    );
}

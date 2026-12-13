//! #590: the `Eq` gate must fail closed only for the fields an index
//! **claims** the candidate's value for.
//!
//! The gate's purpose is to keep an index claim from hiding rows that the
//! semantic compare would match (the bool bridge, the numeric spellings).
//! Two routes claim a value: the secondary exact-key route (the
//! alternatives union - the secondary index's flags prove it exhaustive)
//! and the composite prefix probe (a composite **key** field - no flags,
//! so it fails closed).
//!
//! Every other route evaluates the filter post-scan, with the same
//! semantic compare the index-time predicates use - so a field that no
//! index claims cannot hide a row. The gate must not sweep those queries:
//! the sweep is the correct answer, but it is the slow one (and it drops
//! the composite route that could serve them).
//!
//! The three contracts:
//!
//!   1. a Bool `Eq` filter on a field no index claims keeps the composite
//!      route (the #573 regression: the Bool arm's `is_some_and` on a
//!      missing index failed the claim for EVERY such query);
//!   2. the same for the numeric class (the #535 shape);
//!   3. a composite KEY field still fails closed (the house decision: the
//!      prefix probe hides the same rows the union hides).

use std::path::PathBuf;
use std::time::Duration;

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::index::composite::definition::SortDirection;
use hakodb::query::filter::{Filter, FilterGroup, FilterLogic, Operator};
use hakodb::query::plan::ScanType;
use hakodb::query::query::Query;

fn cfg() -> HakoConfig {
    HakoConfig {
        durability_mode: DurabilityMode::Manual,
        ..Default::default()
    }
}

fn open(tag: &str) -> (PathBuf, Hako) {
    let dir = std::env::temp_dir().join(format!(
        "hako-590-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let db = Hako::open(&dir, cfg()).expect("open");
    (dir, db)
}

/// The rows: a `tenant` (the composite key), a Bool `active` and an Int
/// `score` - the two fields no index claims. The row count crosses the
/// planner's index heuristic (`work_per_thread > 50`).
fn seed(db: &Hako) {
    let mut batch = Vec::new();
    for i in 0..400 {
        let mut d = HakoDoc::default();
        d.insert("tenant", Value::String(format!("t{}", i % 4)));
        d.insert("active", Value::Bool(i % 3 != 0));
        d.insert("score", Value::Int(i as i64));
        batch.push(hakodb::engine::BatchMutation::Put {
            collection: "docs".into(),
            doc_id: format!("d{i:02}"),
            doc: d,
        });
    }
    db.write_batch(batch).expect("batch");
    assert!(
        db.await_quiescent(Duration::from_secs(60)),
        "the engine never went quiescent"
    );
}

/// A composite index on `tenant`, filtered by `field == value`: the tree
/// holds the rows the predicate matched (the semantic compare - the same
/// one the query's filter uses), and `field` is no index's key.
fn filtered_composite(db: &Hako, field: &str, value: Value) {
    db.create_composite_index_ex(
        "docs",
        vec![("tenant".into(), SortDirection::Asc)],
        false,
        false,
        Some(FilterGroup {
            logic: FilterLogic::And,
            filters: vec![Filter {
                field: field.into(),
                op: Operator::Eq,
                value,
            }],
        }),
    )
    .expect("composite index");
    assert!(
        db.await_quiescent(Duration::from_secs(60)),
        "the engine never went quiescent"
    );
}

/// A composite index on (`tenant`, `score`): `score` IS a key field now.
fn composite_on_tenant_score(db: &Hako) {
    db.create_composite_index_ex(
        "docs",
        vec![
            ("tenant".into(), SortDirection::Asc),
            ("score".into(), SortDirection::Asc),
        ],
        false,
        false,
        None,
    )
    .expect("composite index");
    assert!(
        db.await_quiescent(Duration::from_secs(60)),
        "the engine never went quiescent"
    );
}

fn ids(db: &Hako, q: Query) -> Vec<String> {
    db.query(q).expect("query").into_iter().map(|(id, _)| id).collect()
}

/// The answer as a SET: the sweep returns the rows in the hash order, the
/// tree in the index order - the rows are the claim, not their order.
fn id_set(db: &Hako, q: Query) -> Vec<String> {
    let mut ids = ids(db, q);
    ids.sort();
    ids
}

fn tenant_q() -> Query {
    Query::new("docs").where_eq("tenant", Value::String("t0".into()))
}

/// The Bool candidate over a field no index claims: the composite tree
/// serves the `tenant` prefix (its own predicate is the Bool filter), and
/// the answer must equal the sweep's.
#[test]
fn the_bool_filter_keeps_the_composite_route() {
    let (di, idx_db) = open("bool-idx");
    seed(&idx_db);
    filtered_composite(&idx_db, "active", Value::Bool(true));

    let (ds, scan_db) = open("bool-scan");
    seed(&scan_db);

    let q = tenant_q().where_eq("active", Value::Bool(true));
    assert!(
        !matches!(
            idx_db.explain(q.clone()).expect("explain").scan,
            ScanType::FullCollection
        ),
        "a Bool filter on a field no index claims must not sweep: {:?}",
        idx_db.explain_report(q.clone()).expect("report")
    );
    assert_eq!(
        id_set(&idx_db, q.clone()),
        id_set(&scan_db, q),
        "the tree's answer must equal the sweep's"
    );

    let _ = std::fs::remove_dir_all(&ds);
    let _ = std::fs::remove_dir_all(&di);
}

/// The numeric class: the same shape, the same contract.
#[test]
fn the_numeric_filter_keeps_the_composite_route() {
    let (di, idx_db) = open("num-idx");
    seed(&idx_db);
    filtered_composite(&idx_db, "score", Value::Int(7));

    let (ds, scan_db) = open("num-scan");
    seed(&scan_db);

    let q = tenant_q().where_eq("score", Value::Int(7));
    assert!(
        !matches!(
            idx_db.explain(q.clone()).expect("explain").scan,
            ScanType::FullCollection
        ),
        "a numeric filter on a field no index claims must not sweep: {:?}",
        idx_db.explain_report(q.clone()).expect("report")
    );
    assert_eq!(
        id_set(&idx_db, q.clone()),
        id_set(&scan_db, q),
        "the tree's answer must equal the sweep's"
    );

    let _ = std::fs::remove_dir_all(&ds);
    let _ = std::fs::remove_dir_all(&di);
}

/// The house decision stands: a composite KEY field is claimed by the
/// prefix probe, and the prefix probe enumerates the same closure as the
/// union - so the gate fails closed there.
#[test]
fn the_composite_key_field_still_fails_closed() {
    let (di, idx_db) = open("key-idx");
    seed(&idx_db);
    composite_on_tenant_score(&idx_db);

    let (ds, scan_db) = open("key-scan");
    seed(&scan_db);

    let q = tenant_q().where_eq("score", Value::Int(7));
    assert!(
        matches!(
            idx_db.explain(q.clone()).expect("explain").scan,
            ScanType::FullCollection
        ),
        "a composite key field must fail closed: {:?}",
        idx_db.explain_report(q.clone()).expect("report")
    );
    assert_eq!(
        id_set(&idx_db, q.clone()),
        id_set(&scan_db, q),
        "the sweep's answer is the truth"
    );

    let _ = std::fs::remove_dir_all(&ds);
    let _ = std::fs::remove_dir_all(&di);
}

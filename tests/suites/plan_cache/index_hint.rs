//! #723: the index hint (`use_index` / `require_index`).
//!
//! A hint restricts the planner to the named index; `require` errors when
//! that index cannot legally serve the query, `prefer` falls back. The hint
//! changes which index is used, never the answer.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::index::composite::definition::SortDirection;
use hakodb::query::query::Query;
use std::sync::atomic::{AtomicUsize, Ordering};

fn open(tag: &str) -> (std::path::PathBuf, Hako) {
    let dir = std::env::temp_dir().join(format!(
        "hako-hint-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let cfg = HakoConfig {
        durability_mode: DurabilityMode::Manual,
        ..Default::default()
    };
    let db = Hako::open(&dir, cfg).expect("open");
    for (id, tenant, category, score) in [
        ("a", "t1", "alpha", 1i64),
        ("b", "t1", "beta", 2),
        ("c", "t2", "alpha", 3),
        ("d", "t2", "alpha", 4),
        ("e", "t3", "beta", 1),
    ] {
        let mut d = HakoDoc::default();
        d.insert("tenant", Value::String(tenant.into()));
        d.insert("category", Value::String(category.into()));
        d.insert("score", Value::Int(score));
        db.put("records", id, &d).expect("put");
    }
    db.create_index("records", "tenant").expect("tenant");
    db.create_index("records", "category").expect("category");
    db.create_composite_index(
        "records",
        vec![
            ("category".to_string(), SortDirection::Asc),
            ("tenant".to_string(), SortDirection::Asc),
        ],
    )
    .expect("composite");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));
    (dir, db)
}

fn ids(rows: Vec<(String, HakoDoc)>) -> Vec<String> {
    let mut v: Vec<String> = rows.into_iter().map(|(id, _)| id).collect();
    v.sort();
    v
}

/// `require_index` pins a secondary or a composite; the answer matches the
/// unhinted query. `require_index` on an index that cannot serve the shape
/// errors loudly; `use_index` falls back.
#[test]
fn the_index_hint_pins_or_requires_an_index() {
    let (dir, db) = open("pin");
    let base = Query::new("records")
        .where_eq("tenant", Value::String("t2".into()))
        .where_eq("category", Value::String("alpha".into()));
    let plain = ids(db.query(base.clone()).expect("plain query"));
    assert_eq!(plain, vec!["c".to_string(), "d".to_string()]);

    // Require the secondary `tenant` (both filters are Eq; the planner rides
    // the hinted index and verifies the other filter downstream).
    let plan = db
        .explain(base.clone().require_index("tenant"))
        .expect("explain");
    assert_eq!(plan.index_hint.as_deref(), Some("tenant"));
    assert!(plan.index_hint_honored, "the hint is honored");
    assert_eq!(plan.scan.describe(), "secondary_index(tenant)");
    let required = ids(db.query(base.clone().require_index("tenant")).expect("required"));
    assert_eq!(required, plain, "the hinted answer equals the plain answer");

    // Require the composite `category,tenant`: the prefix serves both Eqs.
    let plan = db
        .explain(base.clone().require_index("category,tenant"))
        .expect("explain composite");
    assert!(plan.index_hint_honored, "the composite hint is honored");
    assert!(
        plan.scan.describe().starts_with("composite_index"),
        "the composite scan: {}",
        plan.scan.describe()
    );
    let required = ids(db.query(base.clone().require_index("category,tenant")).expect("required"));
    assert_eq!(required, plain);

    // Require an index that does not exist: loud error, never a fallback.
    let err = db
        .query(base.clone().require_index("missing"))
        .expect_err("unknown index must fail loudly");
    let message = err.to_string();
    assert!(
        message.contains("missing") && message.contains("hint"),
        "the error names the hint: {message}"
    );

    // Require an index that exists but cannot serve this shape: `score` is
    // not filtered on. `explain` reports the unhonored hint; the query
    // itself errors loudly rather than falling back.
    let plan = db.explain(base.clone().require_index("score")).expect("explain");
    assert_eq!(plan.index_hint.as_deref(), Some("score"));
    assert!(!plan.index_hint_honored, "explain shows the fallback");
    let err = db
        .query(base.clone().require_index("score"))
        .expect_err("an unservable required index must error");
    let message = err.to_string();
    assert!(
        message.contains("score") && message.contains("hint"),
        "the error names the hint: {message}"
    );

    // Prefer an unknown index: falls back to the planner's own choice.
    let plan = db.explain(base.clone().use_index("missing")).expect("prefer explain");
    assert!(!plan.index_hint_honored, "the fallback is visible in explain");
    let preferred = ids(db.query(base.clone().use_index("missing")).expect("prefer"));
    assert_eq!(preferred, plain);

    // The hint participates in the plan cache: a plain plan and a hinted
    // plan do not share an entry, and neither corrupts the other.
    let plain_again = ids(db.query(base.clone()).expect("plain again"));
    assert_eq!(plain_again, plain);

    let _ = std::fs::remove_dir_all(&dir);
}

/// A pending index op leaves the hint unhonored; `require` errors instead
/// of answering from an index that is still behind the writes.
#[test]
fn a_require_hint_refuses_while_the_index_is_behind() {
    let (dir, db) = open("pending");
    // Force a write whose index op is queued: no await_quiescent.
    let mut d = HakoDoc::default();
    d.insert("tenant", Value::String("t9".into()));
    d.insert("category", Value::String("alpha".into()));
    d.insert("score", Value::Int(9));
    db.put("records", "z", &d).expect("put z");
    let q = Query::new("records")
        .where_eq("tenant", Value::String("t9".into()))
        .where_eq("category", Value::String("alpha".into()))
        .require_index("tenant");
    // Either the pending op is already applied (the hint is honored and the
    // row answers) or the hint is unhonored and the query errors - never a
    // stale answer that misses z.
    match db.query(q) {
        Ok(rows) => {
            assert!(
                rows.iter().any(|(id, _)| id == "z"),
                "an allowed answer must include the queued write"
            );
        }
        Err(e) => {
            let m = e.to_string();
            assert!(m.contains("tenant") && m.contains("hint"), "error names the hint: {m}");
        }
    }
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));
    let rows = db
        .query(
            Query::new("records")
                .where_eq("tenant", Value::String("t9".into()))
                .where_eq("category", Value::String("alpha".into()))
                .require_index("tenant"),
        )
        .expect("after quiesce the hint is honored");
    assert_eq!(ids(rows), vec!["z".to_string()]);

    let _ = std::fs::remove_dir_all(&dir);
}

/// The hint does not change the result set on any of the shapes it can pin
/// (a differential across secondary, composite, and the unhinted planner).
#[test]
fn the_hint_never_changes_the_answer() {
    let (dir, db) = open("parity");
    static N: AtomicUsize = AtomicUsize::new(0);
    let shapes: Vec<Query> = vec![
        Query::new("records").where_eq("tenant", Value::String("t1".into())),
        Query::new("records").where_eq("category", Value::String("alpha".into())),
        Query::new("records")
            .where_eq("tenant", Value::String("t1".into()))
            .order_by("score", true)
            .limit(2),
        Query::new("records").where_filter(
            "score",
            hakodb::query::filter::Operator::Gte,
            Value::Int(2),
        ),
    ];
    for shape in shapes {
        let want = ids(db.query(shape.clone()).expect("plain"));
        for hint in ["tenant", "category", "category,tenant"] {
            let got = ids(db.query(shape.clone().require_index(hint)).unwrap_or_default());
            // A require that errors (the index cannot serve this shape) is
            // allowed; a require that answers must answer the plain rows.
            let explained = db.explain(shape.clone().require_index(hint));
            if explained.as_ref().is_ok_and(|p| p.index_hint_honored) {
                assert_eq!(got, want, "hint {hint} changed the answer for {shape:?}");
            }
            N.fetch_add(1, Ordering::Relaxed);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

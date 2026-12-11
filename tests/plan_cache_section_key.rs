//! #517: the plan-cache key must separate the **AND filters** from the
//! **OR groups**.
//!
//! `hash_query` hashed both sections as the same flat sequence of
//! `(field, op, value)`, so `filters = [f1, f2]` and
//! `or_groups = [[f1], [f2]]` produced the **same** key: the second
//! query reused the first query's plan - and the plan carries the
//! filters, so the second query answered with the first query's rows.
//! The AND form answers the intersection, the OR form the union - so the
//! answer depended on which query ran first.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{Hako, IndexSchema};
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-pcsect-{}-{}-{}",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&p);
    p
}

/// The engine plus the directory it owns - the `Drop` removes it, so a
/// test run leaves nothing behind.
struct Fixture {
    db: Hako,
    path: std::path::PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// The seed - two indexed fields:
///
/// | doc | `s`      | `t`      |
/// |-----|----------|----------|
/// | d0  | "apple"  | "grape"  |
/// | d1  | "apple"  | "fig"    |
/// | d2  | "plum"   | "grape"  |
///
/// `s == "apple"` matches d0, d1; `t == "grape"` matches d0, d2.
/// The AND form answers `{d0}`; the OR form answers `{d0, d1, d2}`.
fn open(tag: &str) -> Fixture {
    let path = dir(tag);
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(&path, cfg).expect("open");
    let schema = IndexSchema {
        secondary: vec![("recs".into(), "s".into()), ("recs".into(), "t".into())],
        ..Default::default()
    };
    db.ensure_indexes(&schema).expect("ensure_indexes");
    for (id, s, t) in [
        ("d0", "apple", "grape"),
        ("d1", "apple", "fig"),
        ("d2", "plum", "grape"),
    ] {
        let mut d = HakoDoc::default();
        d.insert("s", Value::String(s.into()));
        d.insert("t", Value::String(t.into()));
        db.put("recs", id, &d).expect("put");
    }
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));
    Fixture { db, path }
}

fn ids(db: &Hako, q: &Query) -> Vec<String> {
    db.query(q.clone())
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v
}

fn and_form() -> Query {
    Query::new("recs")
        .where_filter("s", Operator::Eq, Value::String("apple".into()))
        .where_filter("t", Operator::Eq, Value::String("grape".into()))
}

fn or_form() -> Query {
    Query::new("recs")
        .or_where("s", Operator::Eq, Value::String("apple".into()))
        .or_where("t", Operator::Eq, Value::String("grape".into()))
}

/// The AND form first: the OR form must not inherit its plan (and so its
/// intersection answer).
#[test]
fn the_or_form_does_not_inherit_the_and_forms_plan() {
    let fx = open("and-first");
    assert_eq!(sorted(ids(&fx.db, &and_form())), vec!["d0".to_string()]);
    assert_eq!(
        sorted(ids(&fx.db, &or_form())),
        vec!["d0".to_string(), "d1".to_string(), "d2".to_string()]
    );
}

/// The OR form first: the AND form must not inherit its plan (and so its
/// union answer).
#[test]
fn the_and_form_does_not_inherit_the_or_forms_plan() {
    let fx = open("or-first");
    assert_eq!(
        sorted(ids(&fx.db, &or_form())),
        vec!["d0".to_string(), "d1".to_string(), "d2".to_string()]
    );
    assert_eq!(sorted(ids(&fx.db, &and_form())), vec!["d0".to_string()]);
}

/// A query with an AND filter AND an OR group must not share a plan with
/// the same filter list as pure AND filters (the same flat hash input).
#[test]
fn a_mixed_query_does_not_inherit_the_pure_and_forms_plan() {
    let fx = open("mixed");
    // (s == "apple") AND (t == "grape") - the pure AND form.
    assert_eq!(sorted(ids(&fx.db, &and_form())), vec!["d0".to_string()]);
    // (s == "apple") AND (t == "grape" OR s == "plum") - the OR group adds
    // d2 (s == "plum"), the AND filter still cuts it out: {d0}.
    let mixed = Query::new("recs")
        .where_filter("s", Operator::Eq, Value::String("apple".into()))
        .or_where("t", Operator::Eq, Value::String("grape".into()))
        .or_where("s", Operator::Eq, Value::String("plum".into()));
    assert_eq!(sorted(ids(&fx.db, &mixed)), vec!["d0".to_string()]);
}

/// The same query shape keeps producing the same plan and the same rows
/// (the key must stay a pure function of the query shape - the
/// cursor/offset pages rely on it).
///
/// The cache **hit** itself is pinned by the unit test
/// `the_and_filters_and_the_or_groups_do_not_share_a_plan` in
/// `src/query/plan_cache.rs` - the hit counters are `#[cfg(test)]`-only,
/// so an integration test cannot observe them.
#[test]
fn the_same_shape_keeps_the_same_plan_and_the_same_rows() {
    let fx = open("same-shape");
    let q = and_form();
    let first = fx.db.explain(q.clone()).expect("explain 1");
    let second = fx.db.explain(q.clone()).expect("explain 2");
    assert_eq!(first.scan, second.scan);
    assert_eq!(first.scan_limit, second.scan_limit);
    // The cached plan still answers the same rows.
    assert_eq!(sorted(ids(&fx.db, &q)), vec!["d0".to_string()]);
}

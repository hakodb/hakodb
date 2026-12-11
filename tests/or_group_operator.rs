//! #516: an OR group with a **non-`Eq`** operator must not be planned as an
//! exact index lookup.
//!
//! The union planner (`try_plan_union`) probes the postings of the filter's
//! own value. That is only a correct plan for an **exact-match** operator:
//! for every other operator the postings are a SUBSET of the rows the
//! operator matches, and the residual matcher can never bring the missing
//! rows back.
//!
//! The contract this file pins: **a one-filter OR group answers the same
//! rows as the AND form of the same filter** - with and without a secondary
//! index on the field.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{Hako, IndexSchema};
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-or-group-{}-{}-{}",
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

/// The seed - two indexed fields, so a field can be indexed in one engine
/// and not in the other:
///
/// | doc | `s`      | `t`             |
/// |-----|----------|-----------------|
/// | d0  | "apple"  | "grape"         |
/// | d1  | "banana" | "apple pie"     |
/// | d2  | "cherry" | "banana split"  |
fn open(tag: &str, with_index: bool) -> Hako {
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(dir(tag), cfg).expect("open");
    if with_index {
        let schema = IndexSchema {
            secondary: vec![("recs".into(), "s".into()), ("recs".into(), "t".into())],
            ..Default::default()
        };
        db.ensure_indexes(&schema).expect("ensure_indexes");
    }
    for (id, s, t) in [
        ("d0", "apple", "grape"),
        ("d1", "banana", "apple pie"),
        ("d2", "cherry", "banana split"),
    ] {
        let mut d = HakoDoc::default();
        d.insert("s", Value::String(s.into()));
        d.insert("t", Value::String(t.into()));
        db.put("recs", id, &d).expect("put");
    }
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));
    db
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

/// The two forms of the same filter, each on its OWN engine: the plan
/// cache would otherwise let the first form's plan answer the second one
/// (that is #517 - a separate fix, with its own PR).
fn or_form(field: &str, op: Operator, value: &str, tag: &str) -> Vec<String> {
    let db = open(&format!("{tag}-or"), true);
    let q = Query::new("recs").or_where(field, op, Value::String(value.to_string()));
    sorted(ids(&db, &q))
}

fn and_form(field: &str, op: Operator, value: &str, tag: &str) -> Vec<String> {
    let db = open(&format!("{tag}-and"), true);
    let q = Query::new("recs").where_filter(field, op, Value::String(value.to_string()));
    sorted(ids(&db, &q))
}

/// The string operators that are NOT exact-key: the union planner must not
/// answer them with an index lookup.
const STRING_OPS: [(Operator, &str, &str); 5] = [
    (Operator::Contains, "app", "contains"),
    (Operator::StartsWith, "app", "starts_with"),
    (Operator::Match, "apple", "match"),
    (Operator::Like, "app%", "like"),
    (Operator::EndsWith, "ple", "ends_with"),
];

#[test]
fn the_or_form_answers_the_same_rows_as_the_and_form() {
    for (op, value, tag) in STRING_OPS {
        let or_rows = or_form("s", op, value, tag);
        let and_rows = and_form("s", op, value, tag);
        assert_eq!(or_rows, and_rows, "{tag} on `s`");
        // The row set is the one the seed says.
        assert!(!or_rows.is_empty(), "{tag} on `s` must match something");
    }
}

#[test]
fn the_or_form_answers_the_same_rows_with_and_without_an_index() {
    for (op, value, tag) in STRING_OPS {
        let db = open(&format!("{tag}-noidx"), false);
        let q = Query::new("recs").or_where("s", op, Value::String(value.to_string()));
        let no_index = sorted(ids(&db, &q));
        let with_index = or_form("s", op, value, tag);
        assert_eq!(no_index, with_index, "{tag} on `s`");
    }
}

/// The rows an OR group matches outside the **other** group's postings must
/// survive: the candidate set may never be narrower than the answer.
#[test]
fn two_groups_answer_the_union_of_both() {
    let db = open("two-groups", true);
    // (s == "apple") OR (t contains "app") - d0 and d1.
    let q = Query::new("recs")
        .or_where("s", Operator::Eq, Value::String("apple".into()))
        .or_where("t", Operator::Contains, Value::String("app".into()));
    assert_eq!(sorted(ids(&db, &q)), vec!["d0".to_string(), "d1".to_string()]);

    // The same with two string groups.
    let db = open("two-string-groups", true);
    let q = Query::new("recs")
        .or_where("s", Operator::Contains, Value::String("an".into()))
        .or_where("t", Operator::Contains, Value::String("ban".into()));
    assert_eq!(sorted(ids(&db, &q)), vec!["d1".to_string(), "d2".to_string()]);
}

/// An `Eq` group keeps the index union (the exact-key plan is correct for
/// it) - the fix must not cost the indexed shape.
#[test]
fn the_eq_group_keeps_the_index_union() {
    let db = open("eq-union", true);
    let q = Query::new("recs").or_where("s", Operator::Eq, Value::String("apple".into()));
    let report = db.explain_report(q.clone()).expect("explain");
    assert!(report.scan.starts_with("union("), "scan: {}", report.scan);
    assert_eq!(ids(&db, &q), vec!["d0".to_string()]);
}

/// An `Eq` group **and** an AND filter: the answer is the intersection.
#[test]
fn an_and_filter_narrows_an_or_group() {
    let db = open("and-narrows", true);
    // The AND filter applies to the whole query (the AND list AND at least
    // one OR group): d0 fails the AND filter ("apple" does not contain
    // "an"), d1 passes it and matches the second group ("apple pie"
    // contains "app"), d2 fails the AND filter - so the answer is d1.
    let q = Query::new("recs")
        .where_filter("s", Operator::Contains, Value::String("an".into()))
        .or_where("s", Operator::Eq, Value::String("apple".into()))
        .or_where("t", Operator::Contains, Value::String("app".into()));
    assert_eq!(sorted(ids(&db, &q)), vec!["d1".to_string()]);
}

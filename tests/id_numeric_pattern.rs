//! #518: a numeric `id` pattern must never match a **string-only**
//! operator.
//!
//! The id path rewrites a numeric `id` pattern into a string before the
//! comparison (`prepare_optimized_plan` - an allocation optimisation). That
//! rewrite is only right for the **value-comparing** operators; a
//! string-only operator compares a **string pattern**, and a numeric
//! pattern is not one - `compare_values` answers false for a
//! `(String, Int)` pair under `Contains` / `StartsWith` / `Match` /
//! `MatchPrefix` / `Like` / `EndsWith`, and the id field must answer the
//! same as every other field.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-id-numpat-{}-{}-{}",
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

/// One document with the id `"5"` - a numeric id, the shape the rewrite
/// is about.
fn open(tag: &str) -> Hako {
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(dir(tag), cfg).expect("open");
    let mut d = HakoDoc::default();
    d.insert("s", Value::String("x".into()));
    db.put("recs", "5", &d).expect("put");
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

/// The string-only operators: a numeric pattern is not a string pattern.
#[test]
fn a_numeric_id_pattern_never_matches_a_string_only_operator() {
    let db = open("string-only");
    for op in [
        Operator::Match,
        Operator::MatchPrefix,
        Operator::Contains,
        Operator::StartsWith,
        Operator::Like,
        Operator::EndsWith,
    ] {
        let q = Query::new("recs").where_filter("id", op, Value::Int(5));
        assert!(
            ids(&db, &q).is_empty(),
            "{op:?} with a numeric pattern matched the id"
        );
    }
}

/// The same operators with a **string** pattern: unchanged - the string
/// pattern still matches the id.
#[test]
fn a_string_id_pattern_still_matches_a_string_only_operator() {
    let db = open("string-pattern");
    for op in [
        Operator::Match,
        Operator::MatchPrefix,
        Operator::Contains,
        Operator::StartsWith,
        Operator::Like,
        Operator::EndsWith,
    ] {
        let q = Query::new("recs").where_filter("id", op, Value::String("5".into()));
        assert_eq!(
            ids(&db, &q),
            vec!["5".to_string()],
            "{op:?} with a string pattern did not match the id"
        );
    }
}

/// The value operators: the rewrite stays, so their answers do not change
/// here. (The numeric-vs-textual semantics of the id path - `id Eq Int(5)`
/// against the id `"05"` - is #521, its own issue and PR.)
#[test]
fn the_value_operators_keep_their_answers() {
    let db = open("value-ops");
    let answer = |op: Operator| {
        let q = Query::new("recs").where_filter("id", op, Value::Int(5));
        ids(&db, &q)
    };
    assert_eq!(answer(Operator::Eq), vec!["5".to_string()]);
    assert!(answer(Operator::Ne).is_empty());
    assert!(answer(Operator::Gt).is_empty());
    assert_eq!(answer(Operator::Gte), vec!["5".to_string()]);
    assert!(answer(Operator::Lt).is_empty());
    assert_eq!(answer(Operator::Lte), vec!["5".to_string()]);
}

/// The OR-group path: the same rule (the rewrite walks the OR groups too).
#[test]
fn a_numeric_id_pattern_never_matches_in_an_or_group() {
    let db = open("or-group");
    for op in [
        Operator::Match,
        Operator::MatchPrefix,
        Operator::Contains,
        Operator::StartsWith,
        Operator::Like,
        Operator::EndsWith,
    ] {
        let q = Query::new("recs").or_where("id", op, Value::Int(5));
        assert!(
            ids(&db, &q).is_empty(),
            "{op:?} with a numeric pattern matched the id in an OR group"
        );
    }
    // The string pattern still matches.
    let q = Query::new("recs").or_where("id", Operator::Contains, Value::String("5".into()));
    assert_eq!(ids(&db, &q), vec!["5".to_string()]);
}

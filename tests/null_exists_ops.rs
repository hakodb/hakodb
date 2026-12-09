//! #502: the null/exists operators - `IsNull`, `IsNotNull`, `Exists`.
//!
//! The operators decide on the **field's own value**, not on the
//! right-hand side:
//!
//! * `IsNull`    - the field is present and its value is `Null`;
//! * `IsNotNull` - the field is present and its value is not `Null`;
//! * `Exists`    - the field is present, whatever its value.
//!
//! An **absent** field matches none of them (the unified-match rule: a
//! missing field rejects). Every lane must answer the same row set.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-null-exists-{}-{}-{}",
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

/// The seed (every field is optional on purpose):
///
/// | doc | `a` | `n`         | `s`      | `profile`            | `ts`             |
/// |-----|-----|-------------|----------|----------------------|------------------|
/// | d0  | 1   | `Null`      | `"x"`    | `{city:"NY", nick:Null}` | -            |
/// | d1  | 2   | -           | `"y"`    | `{city:"LA"}`        | -                |
/// | d2  | 3   | `7`         | -        | `{city:Null}`        | -                |
/// | d3  | 4   | -           | -        | `{}`                 | `ServerTimestamp` |
fn open(path: &std::path::Path) -> Hako {
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(path, cfg).expect("open");
    let mut batch = Vec::new();

    let mut d0 = HakoDoc::default();
    d0.insert("a", Value::Int(1));
    d0.insert("n", Value::Null);
    d0.insert("s", Value::String("x".into()));
    d0.insert(
        "profile",
        Value::Map(vec![
            ("city".into(), Value::String("NY".into())),
            ("nick".into(), Value::Null),
        ]),
    );
    batch.push(BatchMutation::Put { collection: "recs".into(), doc_id: "d0".into(), doc: d0 });

    let mut d1 = HakoDoc::default();
    d1.insert("a", Value::Int(2));
    d1.insert("s", Value::String("y".into()));
    d1.insert("profile", Value::Map(vec![("city".into(), Value::String("LA".into()))]));
    batch.push(BatchMutation::Put { collection: "recs".into(), doc_id: "d1".into(), doc: d1 });

    let mut d2 = HakoDoc::default();
    d2.insert("a", Value::Int(3));
    d2.insert("n", Value::Int(7));
    d2.insert("profile", Value::Map(vec![("city".into(), Value::Null)]));
    batch.push(BatchMutation::Put { collection: "recs".into(), doc_id: "d2".into(), doc: d2 });

    let mut d3 = HakoDoc::default();
    d3.insert("a", Value::Int(4));
    d3.insert("profile", Value::Map(vec![]));
    d3.insert("ts", Value::ServerTimestamp);
    batch.push(BatchMutation::Put { collection: "recs".into(), doc_id: "d3".into(), doc: d3 });

    db.write_batch(batch).expect("seed");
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

fn projected_ids(db: &Hako, q: &Query) -> Vec<String> {
    db.query_projected(q.clone(), &["a".to_string()])
        .expect("projected")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

fn with_op(field: &str, operator: Operator) -> Query {
    Query::new("recs").where_filter(field, operator, Value::Null)
}

/// Every lane must answer the same row set (and the same order), and the
/// row set must be the one the seed says.
#[track_caller]
fn check(db: &Hako, field: &str, operator: Operator, expected: &[&str]) {
    let q = with_op(field, operator);

    let decoded = ids(db, &q);
    // The lanes walk the same scan: they must agree row for row, in order.
    assert_eq!(projected_ids(db, &q), decoded, "projected lane: {field} {operator:?}");

    // The row set is compared sorted: the scan order is the engine's own
    // (shard order), not the id order.
    let mut got = decoded.clone();
    got.sort();
    let mut want: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
    want.sort();
    assert_eq!(got, want, "row set: {field} {operator:?}");
}

#[test]
fn is_null_matches_only_a_stored_null() {
    let d = dir("is_null");
    let db = open(&d);
    check(&db, "n", Operator::IsNull, &["d0"]);
    // `s` is never null (d2 does not carry it at all).
    check(&db, "s", Operator::IsNull, &[]);
    // The dotted terminal: d2's `profile.city` is a stored null.
    check(&db, "profile.city", Operator::IsNull, &["d2"]);
}

#[test]
fn is_not_null_matches_a_present_non_null() {
    let d = dir("is_not_null");
    let db = open(&d);
    // d1 does not carry `n` at all -> no match.
    check(&db, "n", Operator::IsNotNull, &["d2"]);
    check(&db, "s", Operator::IsNotNull, &["d0", "d1"]);
    check(&db, "profile.city", Operator::IsNotNull, &["d0", "d1"]);
}

#[test]
fn exists_matches_a_present_field() {
    let d = dir("exists");
    let db = open(&d);
    check(&db, "n", Operator::Exists, &["d0", "d2"]);
    check(&db, "s", Operator::Exists, &["d0", "d1"]);
    // A present null counts as present.
    check(&db, "profile.nick", Operator::Exists, &["d0"]);
    check(&db, "profile.city", Operator::Exists, &["d0", "d1", "d2"]);
    // The metadata fields are always there.
    check(&db, "id", Operator::Exists, &["d0", "d1", "d2", "d3"]);
    check(&db, "_time", Operator::Exists, &["d0", "d1", "d2", "d3"]);
}

#[test]
fn the_server_timestamp_placeholder_is_not_null() {
    let d = dir("server_timestamp");
    let db = open(&d);
    // The placeholder is its own value (0xC1), not `Null`.
    check(&db, "ts", Operator::IsNull, &[]);
    check(&db, "ts", Operator::IsNotNull, &["d3"]);
    check(&db, "ts", Operator::Exists, &["d3"]);
}

#[test]
fn the_metadata_fields_never_carry_a_null() {
    let d = dir("metadata");
    let db = open(&d);
    check(&db, "id", Operator::IsNull, &[]);
    check(&db, "id", Operator::IsNotNull, &["d0", "d1", "d2", "d3"]);
    check(&db, "_time", Operator::IsNull, &[]);
    check(&db, "_time", Operator::IsNotNull, &["d0", "d1", "d2", "d3"]);
}

/// The operators combine with the other predicates: an `Eq` next to an
/// `Exists` is the mixed shape the fused residual lane admits (#418).
#[test]
fn the_operators_combine_with_the_other_predicates() {
    let d = dir("mixed");
    let db = open(&d);

    let q = Query::new("recs")
        .where_filter("a", Operator::Eq, Value::Int(1))
        .where_filter("s", Operator::Exists, Value::Null);
    let decoded = ids(&db, &q);
    assert_eq!(decoded, vec!["d0".to_string()]);
    assert_eq!(projected_ids(&db, &q), decoded);

    // The `Eq` on a field the doc does not carry rejects the row, so the
    // `Exists` never gets the chance to rescue it.
    let q = Query::new("recs")
        .where_filter("n", Operator::Eq, Value::Int(7))
        .where_filter("s", Operator::Exists, Value::Null);
    assert!(ids(&db, &q).is_empty());
}

/// An `Eq` against a stored null is **not** the same predicate as
/// `IsNull`: the unified-match rule rejects a missing field, and a
/// stored null is only equal to a stored null.
#[test]
fn eq_null_is_not_is_null() {
    let d = dir("eq_null");
    let db = open(&d);
    let q = Query::new("recs").where_filter("n", Operator::Eq, Value::Null);
    let decoded = ids(&db, &q);
    assert_eq!(decoded, vec!["d0".to_string()]);
    assert_eq!(projected_ids(&db, &q), decoded);
}

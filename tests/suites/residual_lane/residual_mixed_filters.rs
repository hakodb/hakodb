//! #418 (the #399 G1 round): the fused residual lane admits a **mixed**
//! predicate list - one byte-safe `Eq` conjunct plus the operators the gate
//! used to refuse (`Gte`, `Ne`, `In`, `Contains`, `StartsWith`, ...).
//!
//! The lane decides the `Eq` conjunct on the encoded bytes and the rest
//! semantically, so the row set must be exactly the row set the semantic
//! path produces. The expectation here is computed **by hand from the seeded
//! data**, so the lanes are pinned against the data and not only against
//! each other.
//!
//! The scan order is the storage's own order (not the id order), so the
//! order is pinned by the two lanes agreeing with each other, and the rows
//! are pinned against the data.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;

const DOCS: usize = 400;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-mixed-{}-{}-{}",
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

/// Doc `i` carries `key = "{i:010}"`, `name = "name-{i % 5}"` and
/// `score = i`.
fn open(path: &std::path::Path) -> Hako {
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(path, cfg).expect("open");
    let mut batch = Vec::new();
    for i in 0..DOCS {
        let mut doc = HakoDoc::default();
        doc.insert("key", Value::String(format!("{i:010}")));
        doc.insert("name", Value::String(format!("name-{}", i % 5)));
        doc.insert("score", Value::Int(i as i64));
        batch.push(BatchMutation::Put {
            collection: "records".into(),
            doc_id: format!("r{i:04}"),
            doc,
        });
    }
    db.write_batch(batch).expect("seed");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));
    db
}

fn decoded_ids(db: &Hako, q: &Query) -> Vec<String> {
    db.query(q.clone())
        .expect("decoded")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

fn projected_ids(db: &Hako, q: &Query) -> Vec<String> {
    db.query_projected(q.clone(), &["key".to_string()])
        .expect("projected")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

fn sorted(mut ids: Vec<String>) -> Vec<String> {
    ids.sort();
    ids
}

/// The rows a shape must return, computed from the seeded data (by id).
fn expected(f: impl Fn(usize) -> bool) -> Vec<String> {
    (0..DOCS)
        .filter(|i| f(*i))
        .map(|i| format!("r{i:04}"))
        .collect()
}

/// The name conjunct every shape below carries: it is the byte-safe `Eq`
/// that earns the lane.
fn eq_name() -> Query {
    Query::new("records").where_filter("name", Operator::Eq, Value::String("name-2".into()))
}

fn key_of(i: usize) -> String {
    format!("{i:010}")
}

/// Both lanes must return the same rows in the same order, and those rows
/// must be exactly the ones the data says.
fn check(db: &Hako, q: &Query, want: Vec<String>, what: &str) -> Vec<String> {
    let decoded = decoded_ids(db, q);
    let projected = projected_ids(db, q);
    assert_eq!(projected, decoded, "{what}: the projected lane must agree with the decoded lane");
    assert_eq!(sorted(decoded.clone()), want, "{what}: the rows must be the hand-computed ones");
    decoded
}

/// Every mixed shape: the decoded lane and the projected lane must both
/// return exactly the rows the semantic path would return.
#[test]
fn mixed_shapes_match_the_hand_computed_rows() {
    let d = dir("shapes");
    let db = open(&d);

    // Eq + Gte
    let q = eq_name().where_filter("score", Operator::Gte, Value::Int(100));
    check(&db, &q, expected(|i| i % 5 == 2 && i >= 100), "Eq + Gte");

    // Eq + Lte
    let q = eq_name().where_filter("score", Operator::Lte, Value::Int(10));
    check(&db, &q, expected(|i| i % 5 == 2 && i <= 10), "Eq + Lte");

    // Eq + a range pair
    let q = eq_name()
        .where_filter("score", Operator::Gte, Value::Int(100))
        .where_filter("score", Operator::Lte, Value::Int(200));
    check(&db, &q, expected(|i| i % 5 == 2 && (100..=200).contains(&i)), "Eq + range");

    // Eq + Ne
    let q = eq_name().where_filter("score", Operator::Ne, Value::Int(100));
    check(&db, &q, expected(|i| i % 5 == 2 && i != 100), "Eq + Ne");

    // Eq + In
    let q = eq_name().where_filter(
        "score",
        Operator::In,
        Value::Array(vec![Value::Int(1), Value::Int(2), Value::Int(3)]),
    );
    check(&db, &q, expected(|i| i % 5 == 2 && [1, 2, 3].contains(&i)), "Eq + In");

    // Eq + NotIn
    let q = eq_name().where_filter(
        "score",
        Operator::NotIn,
        Value::Array(vec![Value::Int(1), Value::Int(2), Value::Int(3)]),
    );
    check(&db, &q, expected(|i| i % 5 == 2 && ![1, 2, 3].contains(&i)), "Eq + NotIn");

    // Eq + Contains
    let q = eq_name().where_filter("key", Operator::Contains, Value::String("7".into()));
    check(&db, &q, expected(|i| i % 5 == 2 && key_of(i).contains('7')), "Eq + Contains");

    // Eq + StartsWith
    let q = eq_name().where_filter("key", Operator::StartsWith, Value::String("000000003".into()));
    check(&db, &q, expected(|i| i % 5 == 2 && key_of(i).starts_with("000000003")), "Eq + StartsWith");

    // Eq + Eq (two byte-safe conjuncts)
    let q = eq_name().where_filter("score", Operator::Eq, Value::Int(100));
    check(&db, &q, expected(|i| i % 5 == 2 && i == 100), "Eq + Eq");

    let _ = std::fs::remove_dir_all(&d);
}

/// The page cuts over the **matches**, not over the scan rows - the lane's
/// own contract.
#[test]
fn mixed_shapes_page_over_the_matches() {
    let d = dir("page");
    let db = open(&d);

    let all = check(
        &db,
        &eq_name().where_filter("score", Operator::Gte, Value::Int(100)),
        expected(|i| i % 5 == 2 && i >= 100),
        "Eq + Gte (all)",
    );
    for (limit, offset) in [(1usize, 0usize), (10, 0), (10, 5), (50, 50)] {
        let q = eq_name()
            .where_filter("score", Operator::Gte, Value::Int(100))
            .limit(limit)
            .offset(offset);
        let want: Vec<String> = all.iter().skip(offset).take(limit).cloned().collect();
        let decoded = decoded_ids(&db, &q);
        assert_eq!(projected_ids(&db, &q), decoded, "limit={limit} offset={offset}: the lanes must agree");
        assert_eq!(decoded, want, "limit={limit} offset={offset}: the page cuts over the matches");
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// The cross-type rule still holds inside a mixed list: a stored `Int(7)`
/// against a `String("7")` filter compares equal, so the byte miss must not
/// reject the row.
#[test]
fn mixed_shapes_keep_the_cross_type_rule() {
    let d = dir("crosstype");
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(&d, cfg).expect("open");
    let mut doc = HakoDoc::default();
    doc.insert("key", Value::String("k1".into()));
    doc.insert("name", Value::String("name-2".into()));
    doc.insert("pin", Value::Int(7062007));
    doc.insert("score", Value::Int(7));
    db.put("records", "r-x", &doc).expect("put");

    // The pin conjunct is the byte-safe Eq, the score conjunct is semantic.
    let q = Query::new("records")
        .where_filter("pin", Operator::Eq, Value::String("7062007".into()))
        .where_filter("score", Operator::Gte, Value::Int(7));
    assert_eq!(decoded_ids(&db, &q), vec!["r-x".to_string()], "decoded: cross type");
    assert_eq!(projected_ids(&db, &q), vec!["r-x".to_string()], "projected: cross type");

    // The semantic conjunct still rejects.
    let q = Query::new("records")
        .where_filter("pin", Operator::Eq, Value::String("7062007".into()))
        .where_filter("score", Operator::Gte, Value::Int(8));
    assert!(decoded_ids(&db, &q).is_empty(), "decoded: the semantic conjunct must reject");
    assert!(projected_ids(&db, &q).is_empty(), "projected: the semantic conjunct must reject");
    let _ = std::fs::remove_dir_all(&d);
}

/// A missing field stays a rejection on every path.
#[test]
fn mixed_shapes_reject_a_missing_field() {
    let d = dir("missing");
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(&d, cfg).expect("open");
    let mut doc = HakoDoc::default();
    doc.insert("key", Value::String("k1".into()));
    doc.insert("name", Value::String("name-2".into()));
    db.put("records", "r-m", &doc).expect("put");

    let q = Query::new("records")
        .where_filter("name", Operator::Eq, Value::String("name-2".into()))
        .where_filter("score", Operator::Gte, Value::Int(0));
    assert!(decoded_ids(&db, &q).is_empty(), "decoded: a missing field must reject");
    assert!(projected_ids(&db, &q).is_empty(), "projected: a missing field must reject");
    let _ = std::fs::remove_dir_all(&d);
}

/// The conjuncts the byte compare cannot decide still get their own path: a
/// dotted path is a Map descent, `id` and `_time` live in the header.
#[test]
fn mixed_shapes_keep_the_dotted_and_metadata_conjuncts() {
    let d = dir("dotted");
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(&d, cfg).expect("open");
    let mut doc = HakoDoc::default();
    doc.insert("key", Value::String("k1".into()));
    doc.insert("name", Value::String("name-2".into()));
    doc.insert("score", Value::Int(5));
    doc.insert(
        "profile",
        Value::Map(vec![(std::sync::Arc::from("city"), Value::String("c1".into()))]),
    );
    db.put("records", "r-d", &doc).expect("put");

    // The dotted conjunct: the Map descent decides it.
    let q = Query::new("records")
        .where_filter("name", Operator::Eq, Value::String("name-2".into()))
        .where_filter("profile.city", Operator::Eq, Value::String("c1".into()));
    assert_eq!(decoded_ids(&db, &q), vec!["r-d".to_string()], "decoded: dotted");
    assert_eq!(projected_ids(&db, &q), vec!["r-d".to_string()], "projected: dotted");

    // The dotted conjunct rejects.
    let q = Query::new("records")
        .where_filter("name", Operator::Eq, Value::String("name-2".into()))
        .where_filter("profile.city", Operator::Eq, Value::String("c2".into()));
    assert!(decoded_ids(&db, &q).is_empty(), "decoded: the dotted conjunct must reject");
    assert!(projected_ids(&db, &q).is_empty(), "projected: the dotted conjunct must reject");

    // The `_time` conjunct: the header decides it.
    let q = Query::new("records")
        .where_filter("name", Operator::Eq, Value::String("name-2".into()))
        .where_filter("_time", Operator::Gte, Value::Int(0));
    assert_eq!(decoded_ids(&db, &q), vec!["r-d".to_string()], "decoded: _time");
    assert_eq!(projected_ids(&db, &q), vec!["r-d".to_string()], "projected: _time");

    // The `id` conjunct: the header decides it.
    let q = Query::new("records")
        .where_filter("name", Operator::Eq, Value::String("name-2".into()))
        .where_filter("id", Operator::Eq, Value::String("r-d".into()));
    assert_eq!(decoded_ids(&db, &q), vec!["r-d".to_string()], "decoded: id");
    assert_eq!(projected_ids(&db, &q), vec!["r-d".to_string()], "projected: id");

    let _ = std::fs::remove_dir_all(&d);
}

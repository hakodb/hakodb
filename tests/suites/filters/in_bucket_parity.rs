//! #703: the residual matcher's `In`/`NotIn` equality-class buckets must
//! keep the exact match set of the linear comparator, and the wide-list
//! shape must not stay quadratic.
//!
//! The buckets are built once per plan from the filter's value list; each
//! candidate row probes one bucket by equality class and the compare
//! still confirms the match. These tests cover the cross-type shapes the
//! compare bridges (`Int`/`Float`/numeric strings/bools), the id lane's
//! exact-string `In` rule, and the other matcher passes (OR groups, NOT
//! groups, elemMatch, dotted paths).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::query::filter::{Filter, Operator};
use hakodb::query::query::Query;

fn open(tag: &str) -> (PathBuf, Hako) {
    let dir = std::env::temp_dir().join(format!(
        "hako-703-{tag}-{}-{}",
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
    (dir, db)
}

fn ids(db: &Hako, q: Query) -> Vec<String> {
    let mut out: Vec<String> = db
        .query(q)
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    out.sort();
    out
}

/// Wide enough to take the bucket path (`IN_BUCKET_MIN` is 8).
fn pad(extra: Vec<Value>) -> Vec<Value> {
    let mut values = extra;
    for i in 0..12 {
        values.push(Value::String(format!("noise-{i}")));
    }
    values
}

/// The mixed cross-type collection: numerics, numeric strings, bools and
/// plain strings on one field, unindexed (full sweep residual matcher).
fn seed_cross(db: &Hako) {
    let rows: [(&str, Value); 16] = [
        ("i5", Value::Int(5)),
        ("i0", Value::Int(0)),
        ("i1", Value::Int(1)),
        ("i_neg", Value::Int(-3)),
        ("f5", Value::Float(5.0)),
        ("f0", Value::Float(0.0)),
        ("f_neg0", Value::Float(-0.0)),
        ("f15", Value::Float(1.5)),
        ("s5", Value::String("5".into())),
        ("s05", Value::String("05".into())),
        ("s50", Value::String("5.0".into())),
        ("strue", Value::String("true".into())),
        ("sTRUE", Value::String(" TRUE ".into())),
        ("btrue", Value::Bool(true)),
        ("bfalse", Value::Bool(false)),
        ("salpha", Value::String("alpha".into())),
    ];
    for (id, value) in rows {
        let mut doc = HakoDoc::default();
        doc.insert("v", value);
        doc.insert("tag", Value::String("t".into()));
        db.put("recs", id, &doc).expect("put");
    }
}

fn expected_ids(allowed: &[Value], not_in: bool) -> Vec<String> {
    let rows: [(&str, Value); 16] = [
        ("i5", Value::Int(5)),
        ("i0", Value::Int(0)),
        ("i1", Value::Int(1)),
        ("i_neg", Value::Int(-3)),
        ("f5", Value::Float(5.0)),
        ("f0", Value::Float(0.0)),
        ("f_neg0", Value::Float(-0.0)),
        ("f15", Value::Float(1.5)),
        ("s5", Value::String("5".into())),
        ("s05", Value::String("05".into())),
        ("s50", Value::String("5.0".into())),
        ("strue", Value::String("true".into())),
        ("sTRUE", Value::String(" TRUE ".into())),
        ("btrue", Value::Bool(true)),
        ("bfalse", Value::Bool(false)),
        ("salpha", Value::String("alpha".into())),
    ];
    let mut out: Vec<String> = rows
        .iter()
        .filter(|(_, stored)| {
            let hit = allowed
                .iter()
                .any(|item| hakodb::query::filter::compare_values(stored, &Operator::Eq, item));
            hit != not_in
        })
        .map(|(id, _)| id.to_string())
        .collect();
    out.sort();
    out
}

/// The bucket path must answer exactly the linear comparator's match set for
/// every cross-type shape, in both `In` and `NotIn`, via the residual sweep
/// (full scan + projection-decode path) and with an Eq conjunct (the fused
/// byte lane's semantic fallback).
#[test]
fn cross_type_in_and_not_in_match_the_compare_on_the_residual_lanes() {
    let (dir, db) = open("cross");
    seed_cross(&db);

    let cases: Vec<Vec<Value>> = vec![
        pad(vec![Value::Int(5)]),
        pad(vec![Value::Float(5.0)]),
        pad(vec![Value::String("5".into())]),
        pad(vec![Value::String("5.0".into())]),
        pad(vec![Value::String("05".into())]),
        pad(vec![Value::Bool(true)]),
        pad(vec![Value::String("true".into())]),
        pad(vec![Value::String(" TRUE ".into())]),
        pad(vec![Value::Bool(false)]),
        pad(vec![Value::Int(0)]),
        pad(vec![Value::Float(-0.0)]),
        pad(vec![Value::String("alpha".into())]),
        pad(vec![Value::Int(5), Value::Bool(true), Value::String("alpha".into())]),
        pad(vec![Value::Float(5.0), Value::Int(0), Value::String("5.0".into())]),
    ];

    for allowed in &cases {
        let array = Value::Array(allowed.clone());
        let in_q = Query::new("recs").where_filter("v", Operator::In, array.clone());
        let not_in_q = Query::new("recs").where_filter("v", Operator::NotIn, array.clone());
        assert_eq!(
            ids(&db, in_q.clone()),
            expected_ids(allowed, false),
            "In mismatch for {allowed:?}"
        );
        assert_eq!(
            ids(&db, not_in_q.clone()),
            expected_ids(allowed, true),
            "NotIn mismatch for {allowed:?}"
        );

        // A projected query takes the projected matcher lane.
        let projected = Query::new("recs")
            .where_filter("v", Operator::In, array.clone())
            .select_fields(vec!["v".into()]);
        assert_eq!(
            ids(&db, projected),
            expected_ids(allowed, false),
            "projected In mismatch for {allowed:?}"
        );

        // An Eq conjunct earns the fused residual lane (byte keys + the
        // semantic fallback for the In conjunct). Both fields are unindexed
        // so the residual matcher decides every row.
        let fused = Query::new("recs")
            .where_eq("tag", Value::String("t".into()))
            .where_filter("v", Operator::In, array);
        assert_eq!(
            ids(&db, fused),
            expected_ids(allowed, false),
            "fused-lane In mismatch for {allowed:?}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// The matcher passes that carry their own In-set buckets: OR groups, NOT
/// groups, elemMatch clauses and dotted paths.
#[test]
fn or_not_elem_and_dotted_in_lists_match_their_lists() {
    let (dir, db) = open("passes");

    // Plain rows: v = "alpha" / "beta" / "gamma".
    for (id, v) in [("a", "alpha"), ("b", "beta"), ("g", "gamma"), ("z", "zeta")] {
        let mut doc = HakoDoc::default();
        doc.insert("v", Value::String(v.into()));
        doc.insert(
            "profile",
            Value::Map(vec![("city".into(), Value::String(v.into()))]),
        );
        doc.insert(
            "items",
            Value::Array(vec![Value::Map(vec![(
                "sku".into(),
                Value::String(v.into()),
            )])]),
        );
        db.put("recs", id, &doc).expect("put");
    }

    let wide = |items: &[&str]| -> Value {
        let mut values: Vec<Value> = items.iter().map(|s| Value::String((*s).to_string())).collect();
        for i in 0..10 {
            values.push(Value::String(format!("noise-{i}")));
        }
        Value::Array(values)
    };

    // OR group with an In filter.
    let q = Query::new("recs").or_where("v", Operator::In, wide(&["alpha", "gamma"]));
    assert_eq!(ids(&db, q), vec!["a", "g"]);

    // NOT group over an In filter: NOT (v IN ["alpha", "gamma"]).
    let q = Query::new("recs").where_not(vec![Filter {
        field: "v".into(),
        op: Operator::In,
        value: wide(&["alpha", "gamma"]),
    }]);
    assert_eq!(ids(&db, q), vec!["b", "z"]);

    // elemMatch sub-filter with an In list.
    let q = Query::new("recs").elem_match(
        "items",
        vec![Filter {
            field: "sku".into(),
            op: Operator::In,
            value: wide(&["beta", "zeta"]),
        }],
    );
    assert_eq!(ids(&db, q), vec!["b", "z"]);

    // Dotted-path In filter (no top-level field named profile.city).
    let q = Query::new("recs").where_filter("profile.city", Operator::In, wide(&["alpha", "beta"]));
    assert_eq!(ids(&db, q), vec!["a", "b"]);

    let _ = std::fs::remove_dir_all(&dir);
}

/// The id lane's `In`: only exact `Value::String` items match - the numeric
/// bridge of the field compare does NOT apply to id lists, with or without
/// the buckets.
#[test]
fn id_in_keeps_the_exact_string_rule() {
    let (dir, db) = open("id");
    for id in ["id-000", "id-011", "id-999", "5", "05"] {
        let mut doc = HakoDoc::default();
        doc.insert("v", Value::Int(1));
        db.put("recs", id, &doc).expect("put");
    }

    let mut items: Vec<Value> = (0..16)
        .map(|i| Value::String(format!("id-{i:03}")))
        .collect();
    items.push(Value::Int(5));
    items.push(Value::String("5".into()));
    let in_q = Query::new("recs").where_filter("id", Operator::In, Value::Array(items.clone()));
    // "5" (exact string item) matches; "05" is not equal to Int(5) for id In.
    assert_eq!(ids(&db, in_q), vec!["5".to_string(), "id-000".to_string(), "id-011".to_string()]);

    let not_in_q = Query::new("recs").where_filter("id", Operator::NotIn, Value::Array(items));
    assert_eq!(ids(&db, not_in_q), vec!["05".to_string(), "id-999".to_string()]);

    let _ = std::fs::remove_dir_all(&dir);
}

/// The performance guard: a wide IN list over many rows was O(values x rows)
/// on the old arm. With buckets it is O(values + rows); the bound is loose
/// (an order of magnitude above the linear answer) so it fails the old shape
/// and never flakes on a slow machine.
#[test]
fn a_wide_in_list_over_many_rows_stays_linear() {
    let (dir, db) = open("scale");
    let rows = 4000usize;
    let width = 4000usize;
    for i in 0..rows {
        let mut doc = HakoDoc::default();
        doc.insert("k", Value::String(format!("key-{i:06}")));
        let id = format!("d{i}");
        db.put("recs", &id, &doc).expect("put");
    }
    let allowed: Vec<Value> = (0..width)
        .map(|i| Value::String(format!("key-{:06}", i * 2)))
        .collect();
    let q = Query::new("recs")
        .where_filter("k", Operator::In, Value::Array(allowed))
        .order_by("k", true);

    // Warm the plan + buckets once (the buckets are built once per plan).
    let first = ids(&db, q.clone());
    assert_eq!(first.len(), width / 2, "half the keys are present");

    let t0 = Instant::now();
    let again = ids(&db, q);
    let elapsed = t0.elapsed();
    assert_eq!(again, first, "deterministic answer");
    assert!(
        elapsed < Duration::from_secs(8),
        "a wide IN sweep took {elapsed:?} (quadratic regression)"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// #727: `ArrayContainsAny` / `ArrayContainsAll` over a wide wanted list go
/// through the same class-keyed buckets and must answer what the linear
/// `compare_values` rule answers (PartialEq membership - numeric strings do
/// not bridge to numbers here).
#[test]
fn wide_array_contains_any_and_all_match_the_linear_rule() {
    let (dir, db) = open("arraywide");
    let rows: Vec<(String, Value)> = vec![
        ("a".to_string(), Value::Array(vec![Value::String("alpha".into())])),
        ("b".to_string(), Value::Array(vec![Value::String("beta".into()), Value::Int(5)])),
        ("c".to_string(), Value::Array(vec![Value::String("5".into())])),
        ("d".to_string(), Value::Array(vec![])),
        ("e".to_string(), Value::Array(vec![Value::String("gamma".into()), Value::String("alpha".into())])),
        ("f".to_string(), Value::Int(9)),
        ("g".to_string(), Value::Array(vec![Value::Float(5.0), Value::String("zeta".into())])),
    ];
    for (id, tags) in &rows {
        let mut doc = HakoDoc::default();
        doc.insert("tags", tags.clone());
        db.put("recs", id, &doc).expect("put");
    }
    let wide = |items: Vec<Value>| -> Vec<Value> {
        let mut values = items;
        for i in 0..12 {
            values.push(Value::String(format!("noise-{i}")));
        }
        values
    };
    let any_list = wide(vec![
        Value::String("alpha".into()),
        Value::Int(5),
        Value::Float(5.0),
        Value::String("zeta".into()),
    ]);
    let all_list = wide(vec![Value::String("alpha".into()), Value::String("beta".into())]);
    let expected = |op: Operator, list: &[Value]| -> Vec<String> {
        let filter = Value::Array(list.to_vec());
        let mut ids: Vec<String> = rows
            .iter()
            .filter(|(_, v)| hakodb::query::filter::compare_values(v, &op, &filter))
            .map(|(id, _)| id.clone())
            .collect();
        ids.sort();
        ids
    };
    assert_eq!(
        ids(&db, Query::new("recs").where_filter("tags", Operator::ArrayContainsAny, Value::Array(any_list.clone()))),
        expected(Operator::ArrayContainsAny, &any_list)
    );
    assert_eq!(
        ids(&db, Query::new("recs").where_filter("tags", Operator::ArrayContainsAll, Value::Array(all_list.clone()))),
        expected(Operator::ArrayContainsAll, &all_list)
    );
    assert!(
        ids(&db, Query::new("recs").where_filter("tags", Operator::ArrayContainsAny, Value::Array(any_list)))
            .contains(&"a".to_string())
    );
    assert!(
        ids(&db, Query::new("recs").where_filter("tags", Operator::ArrayContainsAll, Value::Array(all_list)))
            .is_empty(),
        "one tag per row means two wanted tags match nothing"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

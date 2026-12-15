//! #612 (#406 §2.7): the **element-wise** comparisons - "all elements
//! satisfy X" ([`Operator::ArrayAll`]) and "the array contains every
//! value of this list" ([`Operator::ArrayContainsAll`]).
//!
//! The semantics pinned here:
//!
//! * a **missing** field rejects (the unified-match rule);
//! * a **non-array** field never matches;
//! * an **empty** array fails closed (the `ArrayAllEq` / elemMatch
//!   empty-array rule) - the universal reading would be vacuously true in
//!   SQL, but this codebase's empty-array rule fails closed;
//! * `ArrayContainsAll`'s membership test is `ArrayContainsAny`'s (the
//!   values compare equal: `Int(1)` matches `Float(1.0)`, `Int(1)` does
//!   **not** match `String("1")`);
//! * `ArrayAll`'s element predicate is a **full** operator applied to each
//!   element with the inline comparator;
//! * an unknown op name fails closed.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::query::filter::{array_all_predicate, Filter, Operator};
use hakodb::query::query::Query;
use std::path::PathBuf;
use std::sync::Arc;

fn dir(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-arrall-{}-{}-{}",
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

fn open(path: &std::path::Path) -> Hako {
    Hako::open(
        path,
        HakoConfig {
            durability_mode: DurabilityMode::Manual,
            ..Default::default()
        },
    )
    .expect("open")
}

fn arr(items: &[&str]) -> Value {
    Value::Array(items.iter().map(|s| Value::String((*s).into())).collect())
}

/// d1: tags [rust, go], nums [1, 2, 3] - d2: tags [rust], nums [5] -
/// d3: tags [], nums [] - d4: no tags field, nums [7] - d5: tags is a
/// **string**, nums is a number.
fn seed(db: &Hako) {
    let mut d1 = HakoDoc::default();
    d1.insert("tags", arr(&["rust", "go"]));
    d1.insert("nums", Value::Array(vec![Value::Int(1), Value::Int(2), Value::Int(3)]));
    db.put_owned("records", "d1", d1).expect("d1");

    let mut d2 = HakoDoc::default();
    d2.insert("tags", arr(&["rust"]));
    d2.insert("nums", Value::Array(vec![Value::Int(5)]));
    db.put_owned("records", "d2", d2).expect("d2");

    let mut d3 = HakoDoc::default();
    d3.insert("tags", Value::Array(vec![]));
    d3.insert("nums", Value::Array(vec![]));
    db.put_owned("records", "d3", d3).expect("d3");

    let mut d4 = HakoDoc::default();
    d4.insert("nums", Value::Array(vec![Value::Int(7)]));
    db.put_owned("records", "d4", d4).expect("d4");

    let mut d5 = HakoDoc::default();
    d5.insert("tags", Value::String("rust".into()));
    d5.insert("nums", Value::Int(3));
    db.put_owned("records", "d5", d5).expect("d5");
}

fn ids(db: &Hako, q: Query) -> Vec<String> {
    let mut out: Vec<String> = db.query(q).expect("query").into_iter().map(|(id, _)| id).collect();
    out.sort();
    out
}

/// "every element satisfies the predicate": the string op.
#[test]
fn array_all_applies_the_predicate_to_every_element() {
    let d = dir("contains");
    let db = open(&d);
    seed(&db);
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    assert_eq!(
        ids(
            &db,
            Query::new("records").where_array_all("tags", Operator::Contains, Value::String("rust".into()))
        ),
        vec!["d2"],
        "only the row whose EVERY tag contains \"rust\" matches (d1 carries \"go\")"
    );
}

/// The same op, built by hand: the predicate rides in the filter's value.
#[test]
fn array_all_takes_the_predicate_in_the_filter_value() {
    let d = dir("byhand");
    let db = open(&d);
    seed(&db);
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    let q = Query::new("records").where_filter(
        "tags",
        Operator::ArrayAll,
        array_all_predicate(Operator::Contains, Value::String("rust".into())),
    );
    assert_eq!(ids(&db, q), vec!["d2"]);
}

/// The ordering op: every element must be greater than the bound.
#[test]
fn array_all_takes_an_ordering_predicate() {
    let d = dir("gt");
    let db = open(&d);
    seed(&db);
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    assert_eq!(
        ids(
            &db,
            Query::new("records").where_array_all("nums", Operator::Gt, Value::Int(2))
        ),
        vec!["d2", "d4"],
        "d1 carries a 1, d3 is empty, d5 is not an array"
    );
}

/// The fail-closed cases: a missing field, a non-array value and an empty
/// array never match.
#[test]
fn array_all_fails_closed() {
    let d = dir("closed");
    let db = open(&d);
    seed(&db);
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    // d3 (empty array), d4 (missing field), d5 (a string, not an array).
    assert_eq!(
        ids(
            &db,
            Query::new("records").where_array_all("tags", Operator::Contains, Value::String("rust".into()))
        ),
        vec!["d2"]
    );
}

/// An unknown op name fails closed: the row does not match.
#[test]
fn array_all_with_an_unknown_op_fails_closed() {
    let d = dir("unknown");
    let db = open(&d);
    seed(&db);
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    let predicate = Value::Map(vec![
        (Arc::from("op"), Value::String("no_such_op".into())),
        (Arc::from("value"), Value::String("rust".into())),
    ]);
    let q = Query::new("records").where_filter("tags", Operator::ArrayAll, predicate);
    assert_eq!(ids(&db, q), Vec::<String>::new());
}

/// A malformed predicate (no "value" entry) fails closed too.
#[test]
fn array_all_with_a_malformed_predicate_fails_closed() {
    let d = dir("malformed");
    let db = open(&d);
    seed(&db);
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    let predicate = Value::Map(vec![(
        Arc::from("op"),
        Value::String("contains".into()),
    )]);
    let q = Query::new("records").where_filter("tags", Operator::ArrayAll, predicate);
    assert_eq!(ids(&db, q), Vec::<String>::new());
}

/// "the array contains every value of this list".
#[test]
fn array_contains_all_needs_every_value() {
    let d = dir("containsall");
    let db = open(&d);
    seed(&db);
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    assert_eq!(
        ids(
            &db,
            Query::new("records").where_array_contains_all(
                "tags",
                vec![Value::String("rust".into()), Value::String("go".into())]
            )
        ),
        vec!["d1"],
        "d2 carries only one of the two values"
    );
    assert_eq!(
        ids(
            &db,
            Query::new("records").where_array_contains_all("tags", vec![Value::String("rust".into())])
        ),
        vec!["d1", "d2"]
    );
}

/// The fail-closed cases: an empty list, a missing field and a non-array
/// value never match.
#[test]
fn array_contains_all_fails_closed() {
    let d = dir("containsallclosed");
    let db = open(&d);
    seed(&db);
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    assert_eq!(
        ids(&db, Query::new("records").where_array_contains_all("tags", vec![])),
        Vec::<String>::new(),
        "an empty list fails closed"
    );
    assert_eq!(
        ids(
            &db,
            Query::new("records")
                .where_array_contains_all("tags", vec![Value::String("rust".into())])
        ),
        vec!["d1", "d2"],
        "the string row (d5) never matches"
    );
}

/// The membership test is `ArrayContainsAny`'s: the values compare equal
/// (so `Int(1)` matches `Float(1.0)`), but a numeric **string** is not
/// the number.
#[test]
fn array_contains_all_uses_the_equality_rule() {
    let d = dir("eqrule");
    let db = open(&d);
    seed(&db);
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    let mut doc = HakoDoc::default();
    doc.insert("nums", Value::Array(vec![Value::Int(1)]));
    db.put_owned("records", "d6", doc).expect("d6");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    assert_eq!(
        ids(
            &db,
            Query::new("records").where_array_contains_all("nums", vec![Value::Float(1.0)])
        ),
        vec!["d1", "d6"],
        "Int(1) and Float(1.0) compare equal"
    );
    assert_eq!(
        ids(
            &db,
            Query::new("records").where_array_contains_all("nums", vec![Value::String("1".into())])
        ),
        Vec::<String>::new(),
        "the numeric string is not the number"
    );
}

/// The filter is **residual**: an index on the field does not answer it,
/// so the rows stay right.
#[test]
fn array_all_on_an_indexed_field_still_filters() {
    let d = dir("indexed");
    let db = open(&d);
    seed(&db);
    db.create_index("records", "tags").expect("index");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    assert_eq!(
        ids(
            &db,
            Query::new("records").where_array_all("tags", Operator::Contains, Value::String("rust".into()))
        ),
        vec!["d2"],
        "the index must not answer the element-wise predicate"
    );
}

/// Two element-wise filters with different predicates must not share a
/// plan (the plan carries the filter's value).
#[test]
fn two_array_all_filters_do_not_share_a_plan() {
    let d = dir("plancache");
    let db = open(&d);
    seed(&db);
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    assert_eq!(
        ids(
            &db,
            Query::new("records").where_array_all("nums", Operator::Gt, Value::Int(2))
        ),
        vec!["d2", "d4"]
    );
    assert_eq!(
        ids(
            &db,
            Query::new("records").where_array_all("nums", Operator::Gt, Value::Int(6))
        ),
        vec!["d4"],
        "the second predicate must not answer with the first one's rows"
    );
}

/// The filter is usable from the C ABI: the same rows as the Rust API.
#[test]
fn the_ffi_carries_the_element_wise_filters() {
    use hakodb::ffi::{
        hk_array_append_str, hk_array_new, hk_engine_await_quiescent, hk_engine_free,
        hk_engine_open, hk_last_error, hk_query_execute_ex, hk_query_free, hk_query_new,
        hk_query_where_array_all, hk_query_where_array_contains_all, hk_string_free, HK_Engine,
    };
    use std::ffi::{CStr, CString};

    fn cstr(s: &str) -> CString {
        CString::new(s).expect("cstr")
    }
    fn last_error() -> String {
        let p = { hk_last_error() };
        if p.is_null() {
            return String::new();
        }
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }
    fn take_json(p: *mut std::ffi::c_char) -> serde_json::Value {
        assert!(!p.is_null(), "null result: {}", last_error());
        let s = unsafe { CStr::from_ptr(p) }.to_str().unwrap().to_string();
        hk_string_free(p);
        serde_json::from_str(&s).expect("valid JSON")
    }

    let d = dir("ffi");
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    {
        let db = open(&d);
        seed(&db);
        db.flush().expect("flush");
    }

    let path = cstr(d.to_str().unwrap());
    let eng: *mut HK_Engine = { hk_engine_open(path.as_ptr()) };
    assert!(!eng.is_null(), "open failed: {}", last_error());
    assert!({ hk_engine_await_quiescent(eng, 60_000) }, "never quiescent");

    // Every tag contains "rust".
    let q = { hk_query_new(cstr("records").as_ptr()) };
    let rc = {
        hk_query_where_array_all(
            q,
            cstr("tags").as_ptr(),
            cstr("contains").as_ptr(),
            cstr("\"rust\"").as_ptr(),
        )
    };
    assert_eq!(rc, 0, "array_all: {}", last_error());
    let rows = take_json(hk_query_execute_ex(eng, q, std::ptr::null_mut()));
    assert_eq!(rows.as_array().unwrap().len(), 1, "{rows}");
    assert_eq!(rows[0]["tags"], serde_json::json!(["rust"]), "{rows}");
    hk_query_free(q);

    // The array contains every value of the list.
    let q = { hk_query_new(cstr("records").as_ptr()) };
    let list = { hk_array_new() };
    assert_eq!({ hk_array_append_str(list, cstr("rust").as_ptr()) }, 0);
    assert_eq!({ hk_array_append_str(list, cstr("go").as_ptr()) }, 0);
    let rc = { hk_query_where_array_contains_all(q, cstr("tags").as_ptr(), list) };
    assert_eq!(rc, 0, "array_contains_all: {}", last_error());
    let rows = take_json(hk_query_execute_ex(eng, q, std::ptr::null_mut()));
    assert_eq!(rows.as_array().unwrap().len(), 1, "{rows}");
    assert_eq!(rows[0]["tags"], serde_json::json!(["rust", "go"]), "{rows}");
    hk_query_free(q);

    // An unknown op name is refused.
    let q = { hk_query_new(cstr("records").as_ptr()) };
    let rc = {
        hk_query_where_array_all(
            q,
            cstr("tags").as_ptr(),
            cstr("no_such_op").as_ptr(),
            cstr("\"rust\"").as_ptr(),
        )
    };
    assert_ne!(rc, 0, "an unknown op name must be refused");
    assert!(!last_error().is_empty());
    hk_query_free(q);

    hk_engine_free(eng);
    let _ = std::fs::remove_dir_all(&d);
}

/// The `Filter` shape the FFI and the Rust API share: the predicate rides
/// in the value as a map, so the two layers speak one grammar.
#[test]
fn the_predicate_map_is_the_shared_shape() {
    let predicate = array_all_predicate(Operator::Contains, Value::String("rust".into()));
    let Value::Map(pairs) = &predicate else {
        panic!("the predicate must be a map");
    };
    assert_eq!(pairs.len(), 2);
    assert_eq!(pairs[0].0.as_ref(), "op");
    assert_eq!(pairs[0].1, Value::String("contains".into()));
    assert_eq!(pairs[1].0.as_ref(), "value");
    assert_eq!(pairs[1].1, Value::String("rust".into()));

    // The same shape, built by hand, is what the filter carries.
    let f = Filter {
        field: "tags".into(),
        op: Operator::ArrayAll,
        value: predicate,
    };
    assert_eq!(f.op, Operator::ArrayAll);
}

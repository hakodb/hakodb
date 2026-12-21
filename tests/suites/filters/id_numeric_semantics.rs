//! #521: a numeric `id` pattern compares **numerically**.
//!
//! The id path rewrote a numeric `id` pattern into a string before the
//! comparison (`prepare_optimized_plan` - an allocation optimisation), so
//! the comparison was **textual**: the cross-type numeric rule
//! (`compare_values`' `(String, Int)` arm - it parses the id) never
//! applied to the `id` field. The id must answer the same question as
//! every other field.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::query::filter::{Filter, Operator};
use hakodb::query::query::Query;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-id-numeric-{}-{}-{}",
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

/// The seed: the ids `"5"`, `"10"` and `"05"` - the same number in two
/// spellings, and a two-digit id the **textual** order puts first.
fn open(tag: &str) -> Hako {
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(dir(tag), cfg).expect("open");
    for id in ["5", "10", "05"] {
        let mut d = HakoDoc::default();
        d.insert("s", Value::String("x".into()));
        db.put("recs", id, &d).expect("put");
    }
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));
    db
}

fn ids(db: &Hako, q: &Query) -> Vec<String> {
    let mut out: Vec<String> = db.query(q.clone())
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    out.sort();
    out
}

/// The value operators: the numeric pattern compares **numerically**, so
/// the id `"05"` IS the number 5 and the order is the numeric order.
#[test]
fn the_value_operators_compare_the_id_numerically() {
    let db = open("value-ops");
    let answer = |op: Operator, v: Value| {
        let q = Query::new("recs").where_filter("id", op, v);
        ids(&db, &q)
    };
    // "05" is the number 5.
    assert_eq!(
        answer(Operator::Eq, Value::Int(5)),
        vec!["05".to_string(), "5".to_string()]
    );
    assert_eq!(answer(Operator::Ne, Value::Int(5)), vec!["10".to_string()]);
    // The numeric order: 10 > 9, 5 and 05 are not.
    assert_eq!(answer(Operator::Gt, Value::Int(9)), vec!["10".to_string()]);
    assert_eq!(answer(Operator::Gte, Value::Int(10)), vec!["10".to_string()]);
    // 5 and 05 are the number 5; 10 is bigger.
    assert_eq!(
        answer(Operator::Gt, Value::Int(5)),
        vec!["10".to_string()]
    );
    assert_eq!(
        answer(Operator::Gte, Value::Int(5)),
        vec!["05".to_string(), "10".to_string(), "5".to_string()]
    );
    assert!(answer(Operator::Lt, Value::Int(5)).is_empty());
    assert_eq!(
        answer(Operator::Lte, Value::Int(5)),
        vec!["05".to_string(), "5".to_string()]
    );
}

/// A **string** pattern is unchanged: it compares as text (the
/// string-vs-string rule), so only the id `"5"` is the string `"5"`.
#[test]
fn a_string_id_pattern_still_compares_as_text() {
    let db = open("string-pattern");
    let answer = |op: Operator| {
        let q = Query::new("recs").where_filter("id", op, Value::String("5".into()));
        ids(&db, &q)
    };
    assert_eq!(answer(Operator::Eq), vec!["5".to_string()]);
    assert_eq!(
        answer(Operator::Ne),
        vec!["05".to_string(), "10".to_string()]
    );
    // The text order: "5" > "4", but "10" > "4" is FALSE as text.
    let q = Query::new("recs").where_filter("id", Operator::Gt, Value::String("4".into()));
    assert_eq!(ids(&db, &q), vec!["5".to_string()]);
    // "10" and "5" are >= "10" as text; "05" is not.
    let q = Query::new("recs").where_filter("id", Operator::Gte, Value::String("10".into()));
    assert_eq!(ids(&db, &q), vec!["10".to_string(), "5".to_string()]);
}

/// A float pattern is numeric too (`5.0` is the number 5).
#[test]
fn a_float_id_pattern_compares_numerically() {
    let db = open("float-pattern");
    let q = Query::new("recs").where_filter("id", Operator::Eq, Value::Float(5.0));
    assert_eq!(
        ids(&db, &q),
        vec!["05".to_string(), "5".to_string()]
    );
}

/// The OR-group path: the same numeric answer.
#[test]
fn the_or_group_path_compares_numerically() {
    let db = open("or-group");
    let q = Query::new("recs").or_where("id", Operator::Eq, Value::Int(5));
    assert_eq!(
        ids(&db, &q),
        vec!["05".to_string(), "5".to_string()]
    );
}

/// The NOT-group path: the group holds for the ids that ARE the number 5,
/// so only the other id survives.
#[test]
fn the_not_group_path_compares_numerically() {
    let db = open("not-group");
    let q = Query::new("recs").where_not(vec![Filter {
        field: "id".into(),
        op: Operator::Eq,
        value: Value::Int(5),
    }]);
    assert_eq!(ids(&db, &q), vec!["10".to_string()]);
}

/// An id that is **not** a number keeps `compare_values`' rule: it is not
/// equal to a number, and it is "not equal" to one.
#[test]
fn a_non_numeric_id_keeps_the_type_rule() {
    let db = open("non-numeric");
    let mut d = HakoDoc::default();
    d.insert("s", Value::String("x".into()));
    db.put("recs", "abc", &d).expect("put");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    let q = Query::new("recs").where_filter("id", Operator::Eq, Value::Int(5));
    assert_eq!(
        ids(&db, &q),
        vec!["05".to_string(), "5".to_string()]
    );
    let q = Query::new("recs").where_filter("id", Operator::Ne, Value::Int(5));
    assert_eq!(
        ids(&db, &q),
        vec!["10".to_string(), "abc".to_string()]
    );
}

/// The FFI path carries the fix: the typed helper builds the same filter,
/// so a C (or JS) caller gets the same numeric answer.
#[test]
fn the_ffi_path_compares_the_id_numerically() {
    use hakodb::ffi::{
        hk_engine_await_quiescent, hk_engine_free, hk_engine_insert_json, hk_engine_open,
        hk_last_error, hk_query_execute_ex, hk_query_free, hk_query_new, hk_query_where_eq_int,
        hk_string_free,
    };
    use std::ffi::{CStr, CString};

    fn cstr(s: &str) -> CString {
        CString::new(s).expect("cstr")
    }
    fn last_error() -> String {
        let p = hk_last_error();
        if p.is_null() {
            return String::new();
        }
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }
    fn take_string(p: *mut std::ffi::c_char) -> String {
        assert!(!p.is_null(), "null result: {}", last_error());
        let s = unsafe { CStr::from_ptr(p) }.to_str().unwrap().to_string();
        hk_string_free(p);
        s
    }

    let d = dir("ffi");
    let path = cstr(d.to_str().unwrap());
    let eng = hk_engine_open(path.as_ptr());
    assert!(!eng.is_null(), "open failed: {}", last_error());
    let col = cstr("recs");
    for (id, n) in [("5", 1), ("10", 2), ("05", 3)] {
        let id = cstr(id);
        let json = cstr(&format!("{{\"n\":{n}}}"));
        assert_eq!(hk_engine_insert_json(eng, col.as_ptr(), id.as_ptr(), json.as_ptr()), 0);
    }
    assert!(hk_engine_await_quiescent(eng, 60_000), "never quiescent");

    let q = hk_query_new(col.as_ptr());
    let field = cstr("id");
    assert_eq!(
        hk_query_where_eq_int(q, field.as_ptr(), 5),
        0,
        "{}",
        last_error()
    );
    let raw = take_string(hk_query_execute_ex(eng, q, std::ptr::null_mut()));
    let parsed: serde_json::Value = serde_json::from_str(&raw).expect("rows are JSON");
    let mut ns: Vec<i64> = parsed
        .as_array()
        .expect("rows are an array")
        .iter()
        .map(|r| r["n"].as_i64().expect("the `n` field"))
        .collect();
    ns.sort();
    // The ids "5" and "05" are both the number 5; the id "10" is not.
    assert_eq!(ns, vec![1, 3]);
    hk_query_free(q);

    hk_engine_free(eng);
    let _ = std::fs::remove_dir_all(&d);
}

//! #507: the pattern (`LIKE`) and the suffix (`EndsWith`) operators.
//!
//! Both are **scan-time string predicates**, like `Contains` / `StartsWith`:
//!
//! * `Like` - the whole value must match the pattern: `%` matches any
//!   sequence of characters, `_` matches exactly one **character** (a
//!   multi-byte UTF-8 character is one `_`), `\` escapes the next
//!   character. The pattern is **anchored** and **case-sensitive**;
//! * `EndsWith` - the value ends with the pattern (case-sensitive).
//!
//! The rules that hold for both: a **missing field rejects**, a non-string
//! value or pattern never matches, and every lane answers the same rows in
//! the same order.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::query::filter::{compare_values, Operator};
use hakodb::query::query::Query;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-string-ops-{}-{}-{}",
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
/// | doc | `s`         | `n` | `t`     |
/// |-----|-------------|-----|---------|
/// | d0  | `"apple"`   | 1   | `"héllo"` |
/// | d1  | `"banana"`  | 2   | `"a%b"`  |
/// | d2  | `"apricot"` | 3   | `"a_b"`  |
/// | d3  | -           | 4   | `"Hello"` |
/// | d4  | `"pineapple"` | 5 | -        |
fn open(path: &std::path::Path) -> Hako {
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(path, cfg).expect("open");
    let mut batch = Vec::new();

    let mut d0 = HakoDoc::default();
    d0.insert("s", Value::String("apple".into()));
    d0.insert("n", Value::Int(1));
    d0.insert("t", Value::String("héllo".into()));
    batch.push(BatchMutation::Put { collection: "recs".into(), doc_id: "d0".into(), doc: d0 });

    let mut d1 = HakoDoc::default();
    d1.insert("s", Value::String("banana".into()));
    d1.insert("n", Value::Int(2));
    d1.insert("t", Value::String("a%b".into()));
    batch.push(BatchMutation::Put { collection: "recs".into(), doc_id: "d1".into(), doc: d1 });

    let mut d2 = HakoDoc::default();
    d2.insert("s", Value::String("apricot".into()));
    d2.insert("n", Value::Int(3));
    d2.insert("t", Value::String("a_b".into()));
    batch.push(BatchMutation::Put { collection: "recs".into(), doc_id: "d2".into(), doc: d2 });

    let mut d3 = HakoDoc::default();
    d3.insert("n", Value::Int(4));
    d3.insert("t", Value::String("Hello".into()));
    batch.push(BatchMutation::Put { collection: "recs".into(), doc_id: "d3".into(), doc: d3 });

    let mut d4 = HakoDoc::default();
    d4.insert("s", Value::String("pineapple".into()));
    d4.insert("n", Value::Int(5));
    batch.push(BatchMutation::Put { collection: "recs".into(), doc_id: "d4".into(), doc: d4 });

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
    db.query_projected(q.clone(), &["n".to_string()])
        .expect("projected")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

/// The row set **and** the lane parity: the decoded lane and the projected
/// lane must answer the same rows in the same order.
#[track_caller]
fn check(db: &Hako, field: &str, op: Operator, pattern: &str, expected: &[&str]) {
    let q = Query::new("recs").where_filter(field, op, Value::String(pattern.to_string()));

    let decoded = ids(db, &q);
    assert_eq!(projected_ids(db, &q), decoded, "projected lane: {field} {op:?} {pattern}");

    let mut got = decoded.clone();
    got.sort();
    let mut want: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
    want.sort();
    assert_eq!(got, want, "row set: {field} {op:?} {pattern}");
}

/// The dialect, on the comparator itself (no engine in the way).
#[track_caller]
fn like(value: &str, pattern: &str) -> bool {
    compare_values(
        &Value::String(value.to_string()),
        &Operator::Like,
        &Value::String(pattern.to_string()),
    )
}

#[track_caller]
fn ends_with(value: &str, pattern: &str) -> bool {
    compare_values(
        &Value::String(value.to_string()),
        &Operator::EndsWith,
        &Value::String(pattern.to_string()),
    )
}

#[test]
fn the_wildcard_matches_any_sequence() {
    assert!(like("apple", "app%"));
    assert!(like("apple", "%"));
    assert!(like("apple", "%pp%"));
    assert!(like("apple", "a%e"));
    // The empty sequence is a sequence too.
    assert!(like("apple", "apple%"));
    assert!(like("apple", "%apple"));
    assert!(!like("apple", "x%"));
    assert!(!like("apple", "%x"));
}

#[test]
fn the_pattern_is_anchored() {
    assert!(like("apple", "apple"));
    assert!(!like("apple", "app"));
    assert!(!like("apple", "ppl"));
    assert!(!like("apple", "appl"));
}

#[test]
fn the_underscore_matches_exactly_one_character() {
    assert!(like("apple", "a_ple"));
    assert!(like("apple", "appl_"));
    assert!(like("apple", "_pple"));
    assert!(!like("apple", "a_le"));
    assert!(!like("apple", "a__e"));
    assert!(!like("", "_"));
}

#[test]
fn the_underscore_counts_a_character_not_a_byte() {
    // `é` is two bytes: under a byte-wise walk the `_` would eat one byte
    // and the rest would not align.
    assert!(like("héllo", "h_llo"));
    assert!(!like("héllo", "h__llo"));
    assert!(like("héllo", "_éllo"));
    assert!(like("héllo", "héllo"));
}

#[test]
fn the_backslash_escapes_the_next_character() {
    assert!(like("a%b", "a\\%b"));
    assert!(like("a_b", "a\\_b"));
    assert!(like("a\\b", "a\\\\b"));
    // Without the escape, the wildcards are wildcards.
    assert!(like("a%b", "a_b"));
    assert!(like("a_b", "a%b"));
    assert!(!like("a_b", "a\\%b"));
    assert!(!like("a%b", "a\\_b"));
}

#[test]
fn a_trailing_backslash_is_a_literal_backslash() {
    assert!(like("ab\\", "ab\\"));
    assert!(!like("ab", "ab\\"));
    assert!(!like("ab\\c", "ab\\"));
}

#[test]
fn the_pattern_is_case_sensitive() {
    assert!(!like("apple", "APP%"));
    assert!(!like("Apple", "app%"));
    assert!(!like("apple", "A"));
    assert!(like("Apple", "App%"));
}

#[test]
fn an_empty_pattern_matches_only_the_empty_string() {
    assert!(like("", ""));
    assert!(!like("x", ""));
    // `%` matches the empty sequence too.
    assert!(like("", "%"));
}

#[test]
fn a_non_string_value_or_pattern_never_matches() {
    assert!(!compare_values(&Value::Int(5), &Operator::Like, &Value::String("5%".into())));
    assert!(!compare_values(&Value::Bool(true), &Operator::Like, &Value::String("%".into())));
    assert!(!compare_values(&Value::String("5".into()), &Operator::Like, &Value::Int(5)));
    assert!(!compare_values(&Value::String("5".into()), &Operator::Like, &Value::Null));
}

#[test]
fn the_suffix_matches_the_end_of_the_value() {
    assert!(ends_with("apple", "ple"));
    assert!(ends_with("apple", "apple"));
    assert!(ends_with("apple", "e"));
    assert!(!ends_with("apple", "app"));
    // An empty suffix matches every string (like the existing `StartsWith`).
    assert!(ends_with("apple", ""));
    // Case-sensitive.
    assert!(!ends_with("apple", "PLE"));
    assert!(ends_with("Apple", "ple"));
    // A non-string value or pattern never matches.
    assert!(!compare_values(&Value::Int(5), &Operator::EndsWith, &Value::String("5".into())));
    assert!(!compare_values(&Value::String("5".into()), &Operator::EndsWith, &Value::Int(5)));
}

#[test]
fn the_pattern_filter_answers_the_expected_rows() {
    let d = dir("like_rows");
    let db = open(&d);
    check(&db, "s", Operator::Like, "app%", &["d0"]);
    check(&db, "s", Operator::Like, "%apple%", &["d0", "d4"]);
    check(&db, "s", Operator::Like, "%anana", &["d1"]);
    check(&db, "s", Operator::Like, "a_ple", &["d0"]);
    check(&db, "s", Operator::Like, "_____", &["d0"]);
    check(&db, "s", Operator::Like, "a\\%b", &[]);
    // The escaped wildcards ride the `t` field.
    check(&db, "t", Operator::Like, "a\\%b", &["d1"]);
    check(&db, "t", Operator::Like, "a\\_b", &["d2"]);
    check(&db, "t", Operator::Like, "h_llo", &["d0"]);
}

#[test]
fn the_suffix_filter_answers_the_expected_rows() {
    let d = dir("ends_rows");
    let db = open(&d);
    check(&db, "s", Operator::EndsWith, "ple", &["d0", "d4"]);
    check(&db, "s", Operator::EndsWith, "apple", &["d0", "d4"]);
    check(&db, "s", Operator::EndsWith, "PLE", &[]);
}

#[test]
fn a_missing_field_rejects_and_a_non_string_value_never_matches() {
    let d = dir("missing");
    let db = open(&d);
    // d3 does not carry `s` at all.
    check(&db, "s", Operator::Like, "%", &["d0", "d1", "d2", "d4"]);
    check(&db, "s", Operator::EndsWith, "a", &["d1"]);
    // `n` is an integer on every row: a string predicate never matches.
    check(&db, "n", Operator::Like, "%", &[]);
    check(&db, "n", Operator::EndsWith, "5", &[]);
}

#[test]
fn two_patterns_on_the_same_field_do_not_share_a_plan() {
    let d = dir("cache");
    let db = open(&d);
    // The plan cache must not answer the second pattern with the first
    // one's plan (the pattern rides the key).
    let first = ids(
        &db,
        &Query::new("recs").where_filter("s", Operator::Like, Value::String("app%".into())),
    );
    let second = ids(
        &db,
        &Query::new("recs").where_filter("s", Operator::Like, Value::String("ban%".into())),
    );
    assert_eq!(first, vec!["d0".to_string()]);
    assert_eq!(second, vec!["d1".to_string()]);
    // And the other way round.
    let third = ids(
        &db,
        &Query::new("recs").where_filter("s", Operator::Like, Value::String("app%".into())),
    );
    assert_eq!(third, first);
}

#[test]
fn the_not_group_composes_with_the_pattern() {
    let d = dir("not_group");
    let db = open(&d);
    // NOT (s LIKE "app%"): d0 holds the group (rejected); d3 has no `s`
    // (UNKNOWN - rejected); the rest are FALSE (kept).
    let q = Query::new("recs").where_not(vec![hakodb::query::filter::Filter {
        field: "s".to_string(),
        op: Operator::Like,
        value: Value::String("app%".into()),
    }]);
    let decoded = ids(&db, &q);
    assert_eq!(projected_ids(&db, &q), decoded);
    let mut got = decoded.clone();
    got.sort();
    assert_eq!(got, vec!["d1".to_string(), "d2".to_string(), "d4".to_string()]);

    // The OR logic rides the same group.
    let q = Query::new("recs").where_not_any(vec![
        hakodb::query::filter::Filter {
            field: "s".to_string(),
            op: Operator::Like,
            value: Value::String("app%".into()),
        },
        hakodb::query::filter::Filter {
            field: "s".to_string(),
            op: Operator::Like,
            value: Value::String("ban%".into()),
        },
    ]);
    let decoded = ids(&db, &q);
    assert_eq!(projected_ids(&db, &q), decoded);
    let mut got = decoded.clone();
    got.sort();
    assert_eq!(got, vec!["d2".to_string(), "d4".to_string()]);
}

/// The FFI path: the typed helpers and the `{field, op, value}` JSON
/// grammar.
#[test]
fn the_ffi_path_carries_the_new_operators() {
    use hakodb::ffi::{
        hk_engine_await_quiescent, hk_engine_free, hk_engine_insert_json, hk_engine_open,
        hk_last_error, hk_query_execute_ex, hk_query_free, hk_query_new,
        hk_query_where_ends_with_str, hk_query_where_like_str, hk_query_where_not_json,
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
    fn rows(eng: *mut hakodb::ffi::HK_Engine, q: *mut hakodb::ffi::HK_Query) -> Vec<i64> {
        let raw = take_string(hk_query_execute_ex(eng, q, std::ptr::null_mut()));
        let parsed: serde_json::Value = serde_json::from_str(&raw).expect("rows are JSON");
        parsed
            .as_array()
            .expect("rows are an array")
            .iter()
            .map(|r| r["n"].as_i64().expect("the `n` field"))
            .collect()
    }

    let d = dir("ffi");
    let path = cstr(d.to_str().unwrap());
    let eng = hk_engine_open(path.as_ptr());
    assert!(!eng.is_null(), "open failed: {}", last_error());
    let col = cstr("recs");
    for (id, json) in [
        ("d0", r#"{"s":"apple","n":1}"#),
        ("d1", r#"{"s":"banana","n":2}"#),
        ("d2", r#"{"n":3}"#),
    ] {
        let id = cstr(id);
        let json = cstr(json);
        assert_eq!(hk_engine_insert_json(eng, col.as_ptr(), id.as_ptr(), json.as_ptr()), 0);
    }
    assert!(hk_engine_await_quiescent(eng, 60_000), "never quiescent");

    // The typed helper.
    let q = hk_query_new(col.as_ptr());
    let field = cstr("s");
    let pattern = cstr("app%");
    assert_eq!(hk_query_where_like_str(q, field.as_ptr(), pattern.as_ptr()), 0, "{}", last_error());
    assert_eq!(rows(eng, q), vec![1]);
    hk_query_free(q);

    // The other typed helper.
    let q = hk_query_new(col.as_ptr());
    let field = cstr("s");
    let suffix = cstr("nana");
    assert_eq!(
        hk_query_where_ends_with_str(q, field.as_ptr(), suffix.as_ptr()),
        0,
        "{}",
        last_error()
    );
    assert_eq!(rows(eng, q), vec![2]);
    hk_query_free(q);

    // The JSON grammar: the op strings ride the filter array.
    let q = hk_query_new(col.as_ptr());
    let group = cstr(r#"{"logic":"and","filters":[{"field":"s","op":"like","value":"app%"}]}"#);
    assert_eq!(hk_query_where_not_json(q, group.as_ptr()), 0, "{}", last_error());
    // NOT (s LIKE "app%"): d1 is FALSE (kept), d2 is UNKNOWN (rejected).
    assert_eq!(rows(eng, q), vec![2]);
    hk_query_free(q);

    let q = hk_query_new(col.as_ptr());
    let group = cstr(r#"{"logic":"and","filters":[{"field":"s","op":"ends_with","value":"nana"}]}"#);
    assert_eq!(hk_query_where_not_json(q, group.as_ptr()), 0, "{}", last_error());
    // NOT (s ENDS_WITH "nana"): d0 is FALSE (kept), d2 is UNKNOWN (rejected).
    assert_eq!(rows(eng, q), vec![1]);
    hk_query_free(q);

    hk_engine_free(eng);
    let _ = std::fs::remove_dir_all(&d);
}

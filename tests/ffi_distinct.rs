//! #675: the distinct projection in the FFI.
//!
//! `hk_query_distinct` is the C mirror of the engine's distinct capability:
//! the query keeps one row per distinct value. The FFI answers the same
//! rows as the Rust API - the de-dup is the engine's, not the lane's.

use hakodb::config::HakoConfig;
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::ffi::{
    hk_engine_await_quiescent, hk_engine_free, hk_engine_open, hk_last_error, hk_query_distinct,
    hk_query_execute_ex, hk_query_free, hk_query_new, hk_query_select_field, hk_string_free,
    HK_Engine,
};
use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};

fn tmp(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "hakodb-ffi-distinct-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn cstr(s: &str) -> CString {
    CString::new(s).expect("cstr")
}

fn seed(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    let db = Hako::open(dir, HakoConfig::default()).unwrap();
    let rows: Vec<(&str, Option<&str>)> = vec![
        ("u1", Some("eng")),
        ("u2", Some("eng")),
        ("u3", Some("sales")),
        ("u4", Some("sales")),
        ("u5", None),
    ];
    for (id, dept) in rows {
        let mut d = HakoDoc::default();
        if let Some(dept) = dept {
            d.insert("dept", Value::String(dept.into()));
        }
        d.insert("name", Value::String(id.into()));
        db.put("users", id, &d).unwrap();
    }
    db.flush().unwrap();
}

fn open(dir: &Path) -> *mut HK_Engine {
    let path = cstr(dir.to_str().unwrap());
    let eng = hk_engine_open(path.as_ptr());
    assert!(!eng.is_null(), "open failed: {}", last_error());
    assert!(hk_engine_await_quiescent(eng, 60_000), "never quiescent");
    eng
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

/// The FFI's distinct query answers one row per distinct value - and the
/// refusal (a distinct field outside the projection) is loud.
#[test]
fn the_ffi_distinct_query_answers_one_row_per_value() {
    let dir = tmp("distinct");
    seed(&dir);
    let eng = open(&dir);

    let query = hk_query_new(cstr("users").as_ptr());
    assert!(!query.is_null(), "query handle: {}", last_error());
    assert_eq!(
        hk_query_select_field(query, cstr("dept").as_ptr()),
        0,
        "select: {}",
        last_error()
    );
    assert_eq!(
        hk_query_distinct(query, cstr("dept").as_ptr()),
        0,
        "distinct: {}",
        last_error()
    );
    let json = take_string(hk_query_execute_ex(eng, query, std::ptr::null_mut()));
    hk_query_free(query);

    let rows: serde_json::Value = serde_json::from_str(&json).expect("json");
    let rows = rows.as_array().expect("an array").clone();
    assert_eq!(rows.len(), 3, "three departments: {json}");
    let mut depts: Vec<String> = rows
        .iter()
        .map(|row| {
            row.get("dept")
                .and_then(|v| v.as_str())
                .unwrap_or("<null>")
                .to_string()
        })
        .collect();
    depts.sort();
    assert_eq!(depts, vec!["<null>", "eng", "sales"]);

    hk_engine_free(eng);
}

/// A distinct field outside the projection is refused - loudly, with the
/// rule in the message (never a silently wrong set).
#[test]
fn the_ffi_refuses_a_distinct_field_outside_the_projection() {
    let dir = tmp("refuse");
    seed(&dir);
    let eng = open(&dir);

    let query = hk_query_new(cstr("users").as_ptr());
    assert_eq!(
        hk_query_select_field(query, cstr("name").as_ptr()),
        0,
        "select: {}",
        last_error()
    );
    assert_eq!(
        hk_query_distinct(query, cstr("dept").as_ptr()),
        0,
        "distinct: {}",
        last_error()
    );
    let out = hk_query_execute_ex(eng, query, std::ptr::null_mut());
    assert!(out.is_null(), "the query must be refused");
    let message = last_error();
    assert!(
        message.contains("dept") && message.contains("projected"),
        "the error names the field and the rule: {message}"
    );
    hk_query_free(query);
    hk_engine_free(eng);
}

//! #723: the index hint in the FFI (`hk_query_index_hint`).
//!
//! `require` must ride the named index; when the index cannot serve the
//! query it fails loudly. `prefer` falls back to the planner's choice.

use hakodb::config::HakoConfig;
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::ffi::{
    hk_engine_await_quiescent, hk_engine_create_index, hk_engine_free, hk_engine_open,
    hk_last_error, hk_query_execute_ex, hk_query_free, hk_query_index_hint, hk_query_new,
    hk_query_select_field, hk_query_where_eq_str, hk_string_free, HK_Engine,
};
use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};

fn tmp(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "hakodb-ffi-hint-{label}-{}-{}",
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
    for (id, tenant, category, score) in [
        ("a", "t1", "alpha", 1i64),
        ("b", "t1", "beta", 2),
        ("c", "t2", "alpha", 3),
        ("d", "t2", "alpha", 4),
        ("e", "t3", "beta", 1),
    ] {
        let mut d = HakoDoc::default();
        d.insert("tenant", Value::String(tenant.into()));
        d.insert("category", Value::String(category.into()));
        d.insert("score", Value::Int(score));
        db.put("records", id, &d).unwrap();
    }
    db.flush().unwrap();
}

fn open(dir: &Path) -> *mut HK_Engine {
    let path = cstr(dir.to_str().unwrap());
    let eng = hk_engine_open(path.as_ptr());
    assert!(!eng.is_null(), "open failed: {}", last_error());
    assert!(hk_engine_await_quiescent(eng, 60_000), "never quiescent");
    // Two secondary indexes: the query below has an equality on both.
    let id = hk_engine_create_index(
        eng,
        cstr("records").as_ptr(),
        cstr("[{\"field\":\"tenant\"}]").as_ptr(),
    );
    assert_ne!(id, 0, "index tenant: {}", last_error());
    let id = hk_engine_create_index(
        eng,
        cstr("records").as_ptr(),
        cstr("[{\"field\":\"category\"}]").as_ptr(),
    );
    assert_ne!(id, 0, "index category: {}", last_error());
    assert!(hk_engine_await_quiescent(eng, 60_000), "indexes never quiescent");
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

fn rows_of(json: &str) -> Vec<serde_json::Value> {
    let parsed: serde_json::Value = serde_json::from_str(json).expect("json");
    parsed.as_array().expect("array").clone()
}

/// `require` on an index that can serve the query answers the same rows;
/// `require` on an index that does not exist errors loudly; `prefer` falls
/// back to the planner's choice and still answers the same rows.
#[test]
fn the_ffi_index_hint_requires_or_prefers_the_named_index() {
    let dir = tmp("hint");
    seed(&dir);
    let eng = open(&dir);

    let build = |hint: Option<(&str, i32)>| {
        let q = hk_query_new(cstr("records").as_ptr());
        assert!(!q.is_null());
        assert_eq!(
            hk_query_where_eq_str(q, cstr("tenant").as_ptr(), cstr("t2").as_ptr()),
            0,
            "eq tenant: {}",
            last_error()
        );
        assert_eq!(
            hk_query_where_eq_str(q, cstr("category").as_ptr(), cstr("alpha").as_ptr()),
            0,
            "eq category: {}",
            last_error()
        );
        assert_eq!(
            hk_query_select_field(q, cstr("tenant").as_ptr()),
            0,
            "select: {}",
            last_error()
        );
        if let Some((name, mode)) = hint {
            assert_eq!(
                hk_query_index_hint(q, cstr(name).as_ptr(), mode),
                0,
                "hint: {}",
                last_error()
            );
        }
        q
    };

    // No hint: the planner's own choice.
    let q = build(None);
    let plain = rows_of(&take_string(hk_query_execute_ex(eng, q, std::ptr::null_mut())));
    hk_query_free(q);
    assert_eq!(plain.len(), 2, "c and d: {plain:?}");

    // Require the index that legally serves the shape.
    let q = build(Some(("bank", 1)));
    let out = hk_query_execute_ex(eng, q, std::ptr::null_mut());
    assert!(
        out.is_null(),
        "an unknown required index must fail loudly (error: {})",
        last_error()
    );
    let message = last_error();
    assert!(message.contains("bank"), "the error names the hint: {message}");
    hk_query_free(q);

    // Require the existing index: the same rows.
    let q = build(Some(("tenant", 1)));
    let hinted = rows_of(&take_string(hk_query_execute_ex(eng, q, std::ptr::null_mut())));
    hk_query_free(q);
    let mut a: Vec<String> = plain.iter().map(|r| r["tenant"].as_str().unwrap().to_string()).collect();
    let mut b: Vec<String> = hinted.iter().map(|r| r["tenant"].as_str().unwrap().to_string()).collect();
    a.sort();
    b.sort();
    assert_eq!(a, b, "the hinted answer equals the plain answer");

    // Prefer an unknown index: falls back to the planner's choice.
    let q = build(Some(("bank", 0)));
    let preferred = rows_of(&take_string(hk_query_execute_ex(eng, q, std::ptr::null_mut())));
    hk_query_free(q);
    assert_eq!(preferred.len(), 2, "prefer falls back: {preferred:?}");

    hk_engine_free(eng);
    let _ = std::fs::remove_dir_all(&dir);
}

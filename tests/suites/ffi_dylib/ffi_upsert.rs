//! #689: the engine's upsert by conflict target in the FFI.
//!
//! `hk_upsert` is the C mirror of the engine's upsert capability: the
//! conflict target is resolved, then the document is written once. The FFI
//! answers the same document - and the same outcome - as the Rust API, and
//! the refusals are loud (a NULL result with `hk_last_error()` set).
//!
//! The tests bind to the cdylib via extern "C" - the same style as the
//! other FFI tests (`ffi_hql.rs`): the test proves the **exported** symbol,
//! not just the Rust function.

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int};
use std::path::PathBuf;

#[repr(C)]
pub struct HK_Engine {
    _private: [u8; 0],
}

#[repr(C)]
pub struct HK_Doc {
    _private: [u8; 0],
}

#[cfg_attr(windows, link(name = "hakodb.dll", kind = "dylib"))]
#[cfg_attr(not(windows), link(name = "hakodb", kind = "dylib"))]
extern "C" {
    fn hk_engine_open(path: *const c_char) -> *mut HK_Engine;
    fn hk_engine_free(engine: *mut HK_Engine);
    fn hk_doc_new() -> *mut HK_Doc;
    fn hk_doc_free(doc: *mut HK_Doc);
    fn hk_doc_insert_str(doc: *mut HK_Doc, key: *const c_char, value: *const c_char) -> c_int;
    fn hk_engine_insert(engine: *mut HK_Engine, collection: *const c_char, id: *const c_char, doc: *const HK_Doc) -> c_int;
    fn hk_engine_get_json(engine: *mut HK_Engine, collection: *const c_char, id: *const c_char) -> *mut c_char;
    fn hk_upsert(
        engine: *mut HK_Engine,
        collection: *const c_char,
        conflict_field: *const c_char,
        doc_id: *const c_char,
        fields: *const HK_Doc,
    ) -> *mut c_char;
    fn hk_upsert_batch(
        engine: *mut HK_Engine,
        collection: *const c_char,
        conflict_field: *const c_char,
        rows_json: *const c_char,
    ) -> *mut c_char;
    fn hk_string_free(s: *mut c_char);
    fn hk_last_error() -> *const c_char;
}

fn cs(s: &str) -> CString {
    CString::new(s).unwrap()
}

fn last_error() -> String {
    let ptr = unsafe { hk_last_error() };
    if ptr.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned()
}

fn read_cstr(ptr: *mut c_char) -> String {
    assert!(!ptr.is_null(), "null C string from FFI: {}", last_error());
    let s = unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned();
    unsafe { hk_string_free(ptr) };
    s
}

fn tmp(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "hakodb-ffi-upsert-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

/// A doc handle with the given string fields.
fn doc_of(fields: &[(&str, &str)]) -> *mut HK_Doc {
    let doc = unsafe { hk_doc_new() };
    assert!(!doc.is_null(), "doc handle: {}", last_error());
    for (key, value) in fields {
        assert_eq!(
            unsafe { hk_doc_insert_str(doc, cs(key).as_ptr(), cs(value).as_ptr()) },
            0,
            "insert {key}: {}",
            last_error()
        );
    }
    doc
}

/// The FFI's upsert answers the same outcome as the Rust API - and the same
/// document: the insert branch, then the update branch (the merge).
#[test]
fn the_ffi_upsert_answers_the_same_outcome_as_the_rust_api() {
    let dir = tmp("outcome");
    std::fs::create_dir_all(&dir).unwrap();
    let eng = unsafe { hk_engine_open(cs(dir.to_str().unwrap()).as_ptr()) };
    assert!(!eng.is_null(), "open failed: {}", last_error());

    // The seed document.
    let seed = doc_of(&[("email", "a@b"), ("name", "alice"), ("city", "paris")]);
    assert_eq!(
        unsafe { hk_engine_insert(eng, cs("users").as_ptr(), cs("u1").as_ptr(), seed) },
        0,
        "insert: {}",
        last_error()
    );
    unsafe { hk_doc_free(seed) };

    // The conflict target is free: the insert branch.
    let fields = doc_of(&[("email", "c@d"), ("name", "carol")]);
    let json = read_cstr(unsafe {
        hk_upsert(
            eng,
            cs("users").as_ptr(),
            cs("email").as_ptr(),
            cs("u2").as_ptr(),
            fields,
        )
    });
    unsafe { hk_doc_free(fields) };
    assert_eq!(json, r#"{"id":"u2","inserted":true}"#, "{json}");

    // The conflict target is taken: the update branch - the matched
    // document's id comes back, and the fields are merged.
    let fields = doc_of(&[("email", "a@b"), ("name", "alice2")]);
    let json = read_cstr(unsafe {
        hk_upsert(
            eng,
            cs("users").as_ptr(),
            cs("email").as_ptr(),
            cs("other-id").as_ptr(),
            fields,
        )
    });
    unsafe { hk_doc_free(fields) };
    assert_eq!(json, r#"{"id":"u1","inserted":false}"#, "{json}");

    // The document: the named field is written, the unnamed one survives.
    let doc_json = read_cstr(unsafe {
        hk_engine_get_json(eng, cs("users").as_ptr(), cs("u1").as_ptr())
    });
    let doc: serde_json::Value = serde_json::from_str(&doc_json).expect("the document's JSON");
    assert_eq!(doc["name"], "alice2", "the named field");
    assert_eq!(doc["city"], "paris", "the unnamed field survives");

    unsafe { hk_engine_free(eng) };
}

/// The refusals are loud: a NULL result with the last error set.
#[test]
fn the_ffi_upsert_refuses_loudly() {
    let dir = tmp("refuse");
    std::fs::create_dir_all(&dir).unwrap();
    let eng = unsafe { hk_engine_open(cs(dir.to_str().unwrap()).as_ptr()) };
    assert!(!eng.is_null(), "open failed: {}", last_error());

    let seed = doc_of(&[("email", "a@b"), ("name", "alice")]);
    assert_eq!(
        unsafe { hk_engine_insert(eng, cs("users").as_ptr(), cs("u1").as_ptr(), seed) },
        0,
        "insert: {}",
        last_error()
    );
    unsafe { hk_doc_free(seed) };

    // The id is taken while the conflict target does not match.
    let fields = doc_of(&[("email", "c@d"), ("name", "carol")]);
    let p = unsafe {
        hk_upsert(
            eng,
            cs("users").as_ptr(),
            cs("email").as_ptr(),
            cs("u1").as_ptr(),
            fields,
        )
    };
    unsafe { hk_doc_free(fields) };
    assert!(p.is_null(), "the insert would replace the document");
    assert!(last_error().contains("already exists"), "{}", last_error());

    // The conflict field is not among the written fields.
    let fields = doc_of(&[("name", "carol")]);
    let p = unsafe {
        hk_upsert(
            eng,
            cs("users").as_ptr(),
            cs("email").as_ptr(),
            cs("u3").as_ptr(),
            fields,
        )
    };
    unsafe { hk_doc_free(fields) };
    assert!(p.is_null(), "the conflict target's value is unknown");
    assert!(
        last_error().contains("not among the written fields"),
        "{}",
        last_error()
    );

    unsafe { hk_engine_free(eng) };
}

/// #690: the FFI's batch upsert answers the same outcomes as the Rust API -
/// and the same documents: one resolution, one batch.
#[test]
fn the_ffi_batch_upsert_answers_the_same_outcomes_as_the_rust_api() {
    let dir = tmp("batch");
    std::fs::create_dir_all(&dir).unwrap();
    let eng = unsafe { hk_engine_open(cs(dir.to_str().unwrap()).as_ptr()) };
    assert!(!eng.is_null(), "open failed: {}", last_error());

    let seed = doc_of(&[("email", "a@b"), ("name", "alice"), ("city", "paris")]);
    assert_eq!(
        unsafe { hk_engine_insert(eng, cs("users").as_ptr(), cs("u1").as_ptr(), seed) },
        0,
        "insert: {}",
        last_error()
    );
    unsafe { hk_doc_free(seed) };

    let rows = r#"[{"id":"u2","fields":{"email":"c@d","name":"carol"}},{"id":"other","fields":{"email":"a@b","name":"alice2"}}]"#;
    let json = read_cstr(unsafe {
        hk_upsert_batch(
            eng,
            cs("users").as_ptr(),
            cs("email").as_ptr(),
            cs(rows).as_ptr(),
        )
    });
    assert_eq!(
        json,
        r#"[{"id":"u2","inserted":true},{"id":"u1","inserted":false}]"#,
        "{json}"
    );

    // The documents: the inserted one, and the merged one (the unnamed
    // field survives).
    let doc_json = read_cstr(unsafe {
        hk_engine_get_json(eng, cs("users").as_ptr(), cs("u2").as_ptr())
    });
    let doc: serde_json::Value = serde_json::from_str(&doc_json).expect("the document's JSON");
    assert_eq!(doc["name"], "carol");
    let doc_json = read_cstr(unsafe {
        hk_engine_get_json(eng, cs("users").as_ptr(), cs("u1").as_ptr())
    });
    let doc: serde_json::Value = serde_json::from_str(&doc_json).expect("the document's JSON");
    assert_eq!(doc["name"], "alice2", "the named field");
    assert_eq!(doc["city"], "paris", "the unnamed field survives");

    unsafe { hk_engine_free(eng) };
}

/// #690: the FFI's refusals are loud - a NULL result with the last error
/// set, and nothing written.
#[test]
fn the_ffi_batch_upsert_refuses_loudly() {
    let dir = tmp("batch-refuse");
    std::fs::create_dir_all(&dir).unwrap();
    let eng = unsafe { hk_engine_open(cs(dir.to_str().unwrap()).as_ptr()) };
    assert!(!eng.is_null(), "open failed: {}", last_error());

    let seed = doc_of(&[("email", "a@b"), ("name", "alice")]);
    assert_eq!(
        unsafe { hk_engine_insert(eng, cs("users").as_ptr(), cs("u1").as_ptr(), seed) },
        0,
        "insert: {}",
        last_error()
    );
    unsafe { hk_doc_free(seed) };

    // The id is taken while the conflict target does not match.
    let rows = r#"[{"id":"u1","fields":{"email":"c@d"}}]"#;
    let p = unsafe {
        hk_upsert_batch(
            eng,
            cs("users").as_ptr(),
            cs("email").as_ptr(),
            cs(rows).as_ptr(),
        )
    };
    assert!(p.is_null(), "the insert would replace the document");
    assert!(last_error().contains("already exists"), "{}", last_error());

    // The rows are not an array.
    let p = unsafe {
        hk_upsert_batch(
            eng,
            cs("users").as_ptr(),
            cs("email").as_ptr(),
            cs("{}").as_ptr(),
        )
    };
    assert!(p.is_null(), "the rows must be an array");
    assert!(last_error().contains("must be a JSON array"), "{}", last_error());

    // The document survives: nothing was written.
    let doc_json = read_cstr(unsafe {
        hk_engine_get_json(eng, cs("users").as_ptr(), cs("u1").as_ptr())
    });
    let doc: serde_json::Value = serde_json::from_str(&doc_json).expect("the document's JSON");
    assert_eq!(doc["name"], "alice", "the document survives");

    unsafe { hk_engine_free(eng) };
}

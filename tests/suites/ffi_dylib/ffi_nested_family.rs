// The FFI mirrors of the full-path nested document family (#647).
//
// The Rust family (`Hako::nested_collection` and its put/get/delete/query
// helpers, #637) landed in the Rust API only: a C consumer could not build
// the canonical name, could not write into a nested collection through a
// named helper, and could not read or delete a nested document.
//
// The tests bind to the cdylib via extern "C" - the same style as the other
// FFI tests (`ffi_roundtrip.rs`).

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
#[repr(C)]
pub struct HK_Query {
    _private: [u8; 0],
}

#[cfg_attr(windows, link(name = "hakodb.dll", kind = "dylib"))]
#[cfg_attr(not(windows), link(name = "hakodb", kind = "dylib"))]
extern "C" {
    fn hk_engine_open(path: *const c_char) -> *mut HK_Engine;
    fn hk_engine_free(engine: *mut HK_Engine);
    fn hk_engine_is_indexes_ready(engine: *mut HK_Engine) -> bool;
    fn hk_doc_new() -> *mut HK_Doc;
    fn hk_doc_free(doc: *mut HK_Doc);
    fn hk_doc_insert_str(doc: *mut HK_Doc, key: *const c_char, value: *const c_char) -> c_int;
    fn hk_doc_to_json(doc: *const HK_Doc) -> *mut c_char;
    fn hk_engine_nested_collection(
        engine: *mut HK_Engine,
        parent_collection: *const c_char,
        doc_id: *const c_char,
        subcollection: *const c_char,
    ) -> *mut c_char;
    fn hk_engine_put_nested_document(
        engine: *mut HK_Engine,
        parent_collection: *const c_char,
        doc_id: *const c_char,
        subcollection: *const c_char,
        sub_id: *const c_char,
        doc: *const HK_Doc,
    ) -> c_int;
    fn hk_engine_get_nested_document(
        engine: *mut HK_Engine,
        parent_collection: *const c_char,
        doc_id: *const c_char,
        subcollection: *const c_char,
        sub_id: *const c_char,
    ) -> *mut HK_Doc;
    fn hk_engine_delete_nested_document(
        engine: *mut HK_Engine,
        parent_collection: *const c_char,
        doc_id: *const c_char,
        subcollection: *const c_char,
        sub_id: *const c_char,
    ) -> c_int;
    fn hk_engine_query_nested(
        engine: *mut HK_Engine,
        parent_collection: *const c_char,
        doc_id: *const c_char,
        subcollection: *const c_char,
        query: *const HK_Query,
    ) -> *mut c_char;
    fn hk_query_new(collection: *const c_char) -> *mut HK_Query;
    fn hk_query_free(query: *mut HK_Query);
    fn hk_string_free(s: *mut c_char);
    fn hk_last_error() -> *const c_char;
}

fn cs(s: &str) -> CString {
    CString::new(s).unwrap()
}

fn read_cstr(ptr: *mut c_char) -> String {
    assert!(!ptr.is_null(), "null C string from FFI");
    let s = unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned();
    unsafe { hk_string_free(ptr) };
    s
}

fn last_error() -> String {
    let ptr = unsafe { hk_last_error() };
    if ptr.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned()
}

fn temp_dir(suffix: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tid = format!("{:?}", std::thread::current().id());
    std::env::temp_dir().join(format!("fl-nested-{suffix}-{nanos}-{tid}"))
}

/// Wait for the async recovery thread - a query fired immediately after
/// open() can fall through the planner's readiness guard.
fn wait_for_indexes(engine: *mut HK_Engine) {
    for _ in 0..200 {
        if unsafe { hk_engine_is_indexes_ready(engine) } {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("indexes never became ready");
}

/// The name builder returns the canonical full path.
#[test]
fn the_name_builder_returns_the_canonical_name() {
    let dir = temp_dir("name");
    let path = cs(dir.to_str().unwrap());
    let engine = unsafe { hk_engine_open(path.as_ptr()) };
    assert!(!engine.is_null(), "engine open");

    let name = unsafe {
        hk_engine_nested_collection(
            engine,
            cs("users").as_ptr(),
            cs("u1").as_ptr(),
            cs("orders").as_ptr(),
        )
    };
    assert_eq!(read_cstr(name), "users/u1/orders");

    unsafe { hk_engine_free(engine) };
    std::fs::remove_dir_all(&dir).ok();
}

/// The name builder refuses a malformed segment - an empty one and one
/// carrying `/` - instead of building a malformed name.
#[test]
fn the_name_builder_refuses_a_malformed_segment() {
    let dir = temp_dir("badname");
    let path = cs(dir.to_str().unwrap());
    let engine = unsafe { hk_engine_open(path.as_ptr()) };
    assert!(!engine.is_null(), "engine open");

    // The empty segment.
    let name = unsafe {
        hk_engine_nested_collection(
            engine,
            cs("users").as_ptr(),
            cs("").as_ptr(),
            cs("orders").as_ptr(),
        )
    };
    assert!(name.is_null(), "the empty segment must be refused");
    assert!(
        last_error().contains("must not be empty"),
        "the error must name the shape: {}",
        last_error()
    );

    // The slash segment.
    let name = unsafe {
        hk_engine_nested_collection(
            engine,
            cs("users").as_ptr(),
            cs("u1").as_ptr(),
            cs("or/ders").as_ptr(),
        )
    };
    assert!(name.is_null(), "the slash segment must be refused");
    assert!(
        last_error().contains("must not carry"),
        "the error must name the shape: {}",
        last_error()
    );

    unsafe { hk_engine_free(engine) };
    std::fs::remove_dir_all(&dir).ok();
}

/// The round trip: write, read, query, delete - and the read after the
/// delete answers NULL.
#[test]
fn the_nested_round_trip() {
    let dir = temp_dir("roundtrip");
    let path = cs(dir.to_str().unwrap());
    let engine = unsafe { hk_engine_open(path.as_ptr()) };
    assert!(!engine.is_null(), "engine open");
    wait_for_indexes(engine);

    let parent = cs("users");
    let doc_id = cs("u1");
    let sub = cs("orders");
    let sub_id = cs("o1");

    // Write.
    let doc = unsafe { hk_doc_new() };
    assert!(!doc.is_null());
    unsafe {
        hk_doc_insert_str(doc, cs("sku").as_ptr(), cs("A-1").as_ptr());
    }
    let rc = unsafe {
        hk_engine_put_nested_document(
            engine,
            parent.as_ptr(),
            doc_id.as_ptr(),
            sub.as_ptr(),
            sub_id.as_ptr(),
            doc,
        )
    };
    assert_eq!(rc, 0, "put_nested rc");

    // Read.
    let got = unsafe {
        hk_engine_get_nested_document(
            engine,
            parent.as_ptr(),
            doc_id.as_ptr(),
            sub.as_ptr(),
            sub_id.as_ptr(),
        )
    };
    assert!(!got.is_null(), "get_nested returned null");
    let json = read_cstr(unsafe { hk_doc_to_json(got) });
    assert!(json.contains("A-1"), "the nested document is wrong: {json}");
    unsafe { hk_doc_free(got) };

    // Query - the JSON shape is the one `hk_query_execute` returns.
    let query = unsafe { hk_query_new(cs("whatever").as_ptr()) };
    assert!(!query.is_null(), "query_new");
    let rows = unsafe {
        hk_engine_query_nested(
            engine,
            parent.as_ptr(),
            doc_id.as_ptr(),
            sub.as_ptr(),
            query,
        )
    };
    let json = read_cstr(rows);
    assert!(json.contains("A-1"), "the nested query is wrong: {json}");
    unsafe { hk_query_free(query) };

    // Delete - the read after it answers NULL.
    let rc = unsafe {
        hk_engine_delete_nested_document(
            engine,
            parent.as_ptr(),
            doc_id.as_ptr(),
            sub.as_ptr(),
            sub_id.as_ptr(),
        )
    };
    assert_eq!(rc, 0, "delete_nested rc");
    let gone = unsafe {
        hk_engine_get_nested_document(
            engine,
            parent.as_ptr(),
            doc_id.as_ptr(),
            sub.as_ptr(),
            sub_id.as_ptr(),
        )
    };
    assert!(gone.is_null(), "the deleted document must not come back");

    unsafe { hk_engine_free(engine) };
    std::fs::remove_dir_all(&dir).ok();
}

/// The full path is the point: two parents with the same document id do
/// NOT share a nested collection (the legacy `hk_engine_insert_subdoc`
/// derives `{doc_id}/{subcollection}` and does share it).
#[test]
fn two_parents_do_not_share_a_nested_collection() {
    let dir = temp_dir("twoparents");
    let path = cs(dir.to_str().unwrap());
    let engine = unsafe { hk_engine_open(path.as_ptr()) };
    assert!(!engine.is_null(), "engine open");
    wait_for_indexes(engine);

    let doc_id = cs("u1");
    let sub = cs("orders");
    let sub_id = cs("o1");

    for parent in ["users", "carts"] {
        let parent = cs(parent);
        let doc = unsafe { hk_doc_new() };
        unsafe {
            hk_doc_insert_str(doc, cs("owner").as_ptr(), parent.as_ptr());
        }
        let rc = unsafe {
            hk_engine_put_nested_document(
                engine,
                parent.as_ptr(),
                doc_id.as_ptr(),
                sub.as_ptr(),
                sub_id.as_ptr(),
                doc,
            )
        };
        assert_eq!(rc, 0, "put_nested rc");
    }

    // Each parent reads its own document.
    for parent in ["users", "carts"] {
        let parent = cs(parent);
        let got = unsafe {
            hk_engine_get_nested_document(
                engine,
                parent.as_ptr(),
                doc_id.as_ptr(),
                sub.as_ptr(),
                sub_id.as_ptr(),
            )
        };
        assert!(!got.is_null(), "get_nested returned null for {parent:?}");
        let json = read_cstr(unsafe { hk_doc_to_json(got) });
        assert!(
            json.contains(parent.to_str().unwrap()),
            "the nested document of {parent:?} is wrong: {json}"
        );
        unsafe { hk_doc_free(got) };
    }

    unsafe { hk_engine_free(engine) };
    std::fs::remove_dir_all(&dir).ok();
}

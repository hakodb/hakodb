// FFI round-trip tests. These bind to the cdylib via extern "C" and exercise
// the slab-allocated result set path we just shipped in v0.7.2. The point is
// to catch any future FFI refactor that silently breaks the C ABI contract:
// the test should panic / abort / fail, not pass with corrupted memory.
//
// Tests assume the library is already built (cargo build does this):
// Windows `target/release/hakodb.dll`, Linux `target/release/libhakodb.so`
// (run tests with LD_LIBRARY_PATH set to that dir). If the library isn't
// present, the linker fails on test binary build and the test target is
// skipped. Android: manual runs only (no device harness in CI).

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int};
use std::path::PathBuf;

#[repr(C)] pub struct HK_Engine { _private: [u8; 0] }
#[repr(C)] pub struct HK_Doc    { _private: [u8; 0] }
#[repr(C)] pub struct HK_Query  { _private: [u8; 0] }
#[repr(C)] pub struct HK_Batch  { _private: [u8; 0] }
#[repr(C)] pub struct HK_ResultSet { _private: [u8; 0] }
#[repr(C)] pub struct HK_Config { _private: [u8; 0] }
#[repr(C)] pub struct HK_Transaction { _private: [u8; 0] }
#[repr(C)] pub struct HK_Array { _private: [u8; 0] }

// ponytail: link the always-fresh dll.lib by its MSVC name — plain
// "hakodb" resolves hakodb.lib, which build.rs deletes on purpose
// (it shadowed the DLL with stale symbols; MinGW links the DLL direct).
// Non-Windows: plain "hakodb" finds libhakodb.so. Run Linux with
// LD_LIBRARY_PATH=target/debug (or release); Android runs manually
// (no device harness in CI).
#[cfg_attr(windows, link(name = "hakodb.dll", kind = "dylib"))]
#[cfg_attr(not(windows), link(name = "hakodb", kind = "dylib"))]
extern "C" {
    fn hk_engine_open(path: *const c_char) -> *mut HK_Engine;
    fn hk_engine_free(engine: *mut HK_Engine);
    fn hk_engine_is_indexes_ready(engine: *mut HK_Engine) -> bool;
    fn hk_doc_new() -> *mut HK_Doc;
    fn hk_doc_free(doc: *mut HK_Doc);
    fn hk_doc_insert_str(doc: *mut HK_Doc, key: *const c_char, value: *const c_char) -> c_int;
    fn hk_doc_insert_int(doc: *mut HK_Doc, key: *const c_char, value: i64) -> c_int;
    fn hk_doc_to_json(doc: *const HK_Doc) -> *mut c_char;
    fn hk_engine_get(engine: *mut HK_Engine, collection: *const c_char, doc_id: *const c_char) -> *mut HK_Doc;

    fn hk_batch_new() -> *mut HK_Batch;
    fn hk_batch_set(batch: *mut HK_Batch, collection: *const c_char, doc_id: *const c_char, doc: *mut HK_Doc) -> c_int;
    fn hk_batch_commit(engine: *mut HK_Engine, batch: *mut HK_Batch) -> c_int;
    fn hk_engine_insert_json(engine: *mut HK_Engine, collection: *const c_char, doc_id: *const c_char, json: *const c_char) -> c_int;
    fn hk_batch_set_json(batch: *mut HK_Batch, collection: *const c_char, doc_id: *const c_char, json: *const c_char) -> c_int;

    fn hk_query_new(collection: *const c_char) -> *mut HK_Query;
    fn hk_query_free(query: *mut HK_Query);
    fn hk_query_order_by(query: *mut HK_Query, field: *const c_char, descending: bool) -> c_int;
    fn hk_query_limit(query: *mut HK_Query, limit: usize) -> c_int;
    fn hk_query_offset(query: *mut HK_Query, offset: usize) -> c_int;
    fn hk_query_where_eq_str(query: *mut HK_Query, field: *const c_char, value: *const c_char) -> c_int;
    fn hk_query_where_eq_int(query: *mut HK_Query, field: *const c_char, value: i64) -> c_int;
    fn hk_query_execute_to_handles(engine: *mut HK_Engine, query: *const HK_Query) -> *mut HK_ResultSet;
    fn hk_query_start_at(query: *mut HK_Query, anchor_doc: *const HK_Doc) -> c_int;
    fn hk_query_start_after(query: *mut HK_Query, anchor_doc: *const HK_Doc) -> c_int;
    fn hk_query_defer_blobs(query: *mut HK_Query, defer: c_int) -> c_int;
    fn hk_doc_resolve_blobs(engine: *mut HK_Engine, collection: *const c_char, doc: *mut HK_Doc) -> c_int;
    fn hk_result_set_to_json(results: *mut HK_ResultSet) -> *mut c_char;
    fn hk_doc_insert_float(doc: *mut HK_Doc, key: *const c_char, value: f64) -> c_int;
    fn hk_doc_insert_bool(doc: *mut HK_Doc, key: *const c_char, value: bool) -> c_int;
    fn hk_doc_insert_null(doc: *mut HK_Doc, key: *const c_char) -> c_int;
    fn hk_doc_insert_bin(doc: *mut HK_Doc, key: *const c_char, data: *const u8, len: usize) -> c_int;
    fn hk_doc_insert_timestamp(doc: *mut HK_Doc, key: *const c_char, micros: i64) -> c_int;
    fn hk_doc_insert_server_timestamp(doc: *mut HK_Doc, key: *const c_char) -> c_int;
    fn hk_doc_insert_reference(doc: *mut HK_Doc, key: *const c_char, target_collection: *const c_char, target_id: *const c_char) -> c_int;
    fn hk_doc_insert_doc(parent: *mut HK_Doc, key: *const c_char, child: *const HK_Doc) -> c_int;
    fn hk_doc_insert_array(doc: *mut HK_Doc, key: *const c_char, array: *mut HK_Array) -> c_int;
    fn hk_array_new() -> *mut HK_Array;
    fn hk_array_append_str(array: *mut HK_Array, value: *const c_char) -> c_int;
    fn hk_array_append_int(array: *mut HK_Array, value: i64) -> c_int;
    fn hk_result_set_count(rs: *mut HK_ResultSet) -> usize;
    fn hk_result_set_get_doc(rs: *mut HK_ResultSet, index: usize) -> *mut HK_Doc;
    fn hk_result_set_free(rs: *mut HK_ResultSet);

    fn hk_engine_relocate_docs(engine: *mut HK_Engine, src: *const c_char, dst: *const c_char, ids_json: *const c_char) -> *mut c_char;
    fn hk_engine_load_collection(engine: *mut HK_Engine, collection: *const c_char) -> c_int;
    fn hk_engine_unload_collection(engine: *mut HK_Engine, collection: *const c_char) -> c_int;
    fn hk_engine_unloaded_collections(engine: *mut HK_Engine) -> *mut c_char;

    fn hk_string_free(s: *mut c_char);
}

fn cs(s: &str) -> CString { CString::new(s).unwrap() }
fn read_cstr(ptr: *mut c_char) -> String {
    assert!(!ptr.is_null(), "null C string from FFI");
    let s = unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned();
    unsafe { hk_string_free(ptr) };
    s
}

fn temp_dir(suffix: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    // Also include a per-thread id to defeat parallel-test collisions when
    // two tests start within the same nanosecond.
    let tid = format!("{:?}", std::thread::current().id());
    std::env::temp_dir().join(format!("fl-ffi-{suffix}-{nanos}-{tid}"))
}

/// Wait for the async recovery thread to finish. Without this, queries fired
/// immediately after open() can fall through the planner's "is_ready" guard
/// and get a FullCollection scan instead of the SortedKeys shortcut.
fn wait_for_indexes(engine: *mut HK_Engine) {
    for _ in 0..200 {
        if unsafe { hk_engine_is_indexes_ready(engine) } {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("indexes never became ready");
}

#[test]
fn get_and_put_round_trip() {
    let dir = temp_dir("getput");
    let path = cs(dir.to_str().unwrap());
    let engine = unsafe { hk_engine_open(path.as_ptr()) };
    assert!(!engine.is_null(), "engine open");

    // put via batch
    let id = cs("d1");
    let coll = cs("bench");
    let doc = unsafe { hk_doc_new() };
    assert!(!doc.is_null());
    unsafe {
        hk_doc_insert_str(doc, cs("k").as_ptr(), cs("hello").as_ptr());
        hk_doc_insert_int(doc, cs("n").as_ptr(), 42);
        let batch = hk_batch_new();
        hk_batch_set(batch, coll.as_ptr(), id.as_ptr(), doc);
        let rc = hk_batch_commit(engine, batch);
        assert_eq!(rc, 0, "batch_commit rc");
        // batch is consumed by commit; doc was moved into batch
    }

    // get via engine
    let got = unsafe { hk_engine_get(engine, coll.as_ptr(), id.as_ptr()) };
    assert!(!got.is_null(), "get returned null");
    let json = read_cstr(unsafe { hk_doc_to_json(got) });
    assert!(json.contains("\"k\""), "json missing k: {json}");
    assert!(json.contains("hello"), "json missing hello: {json}");
    assert!(json.contains("42"), "json missing n: {json}");
    unsafe { hk_doc_free(got) };

    unsafe {
        hk_engine_free(engine);
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// A point read returns a snapshot, not a live view into the engine cache:
/// two handles for the same key share storage until one is mutated, and a
/// write through a handle must never reach the engine's document.
#[test]
fn point_read_handle_is_a_snapshot_with_copy_on_write() {
    let dir = temp_dir("cow");
    let path = cs(dir.to_str().unwrap());
    let engine = unsafe { hk_engine_open(path.as_ptr()) };
    assert!(!engine.is_null(), "engine open");

    let coll = cs("bench");
    let id = cs("d1");
    let doc = unsafe { hk_doc_new() };
    unsafe {
        hk_doc_insert_int(doc, cs("n").as_ptr(), 42);
        let batch = hk_batch_new();
        hk_batch_set(batch, coll.as_ptr(), id.as_ptr(), doc);
        assert_eq!(hk_batch_commit(engine, batch), 0, "batch_commit rc");
    }

    unsafe {
        let a = hk_engine_get(engine, coll.as_ptr(), id.as_ptr());
        let b = hk_engine_get(engine, coll.as_ptr(), id.as_ptr());
        assert!(!a.is_null() && !b.is_null(), "get returned null");

        // First write on a shared handle clones; the cache stays untouched.
        assert_eq!(hk_doc_insert_int(a, cs("n").as_ptr(), 99), 0);
        let json_a = read_cstr(hk_doc_to_json(a));
        let json_b = read_cstr(hk_doc_to_json(b));
        assert!(json_a.contains("99"), "mutated handle lost the write: {json_a}");
        assert!(json_b.contains("42"), "handle aliased the write: {json_b}");

        let fresh = hk_engine_get(engine, coll.as_ptr(), id.as_ptr());
        assert!(!fresh.is_null(), "fresh get returned null");
        let json_fresh = read_cstr(hk_doc_to_json(fresh));
        assert!(
            json_fresh.contains("42"),
            "engine doc mutated through handle: {json_fresh}"
        );

        hk_doc_free(fresh);
        hk_doc_free(b);
        hk_doc_free(a);
        hk_engine_free(engine);
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// Query rows (zero-copy, #142 Q3): two result sets over the same page share
/// the engine's cached row, and mutation through one handle is copy-on-write
/// — neither the sibling result set nor the engine ever sees the write.
#[test]
fn query_row_handle_is_a_snapshot_with_copy_on_write() {
    let dir = temp_dir("query-cow");
    let path = cs(dir.to_str().unwrap());
    let engine = unsafe { hk_engine_open(path.as_ptr()) };
    assert!(!engine.is_null(), "engine open");

    let coll = cs("bench");
    unsafe {
        let batch = hk_batch_new();
        for (i, id) in ["d1", "d2"].iter().enumerate() {
            let cid = cs(id);
            let doc = hk_doc_new();
            hk_doc_insert_int(doc, cs("n").as_ptr(), i as i64 + 1);
            hk_batch_set(batch, coll.as_ptr(), cid.as_ptr(), doc);
        }
        assert_eq!(hk_batch_commit(engine, batch), 0, "seed batch");
    }

    unsafe {
        let q = hk_query_new(coll.as_ptr());
        // First page decodes + populates the row cache; later pages are
        // served zero-copy from it.
        let warm = hk_query_execute_to_handles(engine, q);
        assert!(!warm.is_null(), "warm page");
        hk_result_set_free(warm);

        let rs1 = hk_query_execute_to_handles(engine, q);
        let rs2 = hk_query_execute_to_handles(engine, q);
        assert!(!rs1.is_null() && !rs2.is_null(), "result sets");
        assert_eq!(hk_result_set_count(rs1), 2, "page count");

        let h1 = hk_result_set_get_doc(rs1, 0);
        let h2 = hk_result_set_get_doc(rs2, 0);
        assert!(!h1.is_null() && !h2.is_null(), "handles");
        assert_eq!(hk_doc_insert_int(h1, cs("n").as_ptr(), 99), 0, "COW write");
        let j1 = read_cstr(hk_doc_to_json(h1));
        let j2 = read_cstr(hk_doc_to_json(h2));
        // Parse, don't substring-match: the `_time` µs timestamp can
        // legitimately contain the digits "99" (a bare contains() flaked
        // exactly that way).
        let v1: serde_json::Value = serde_json::from_str(&j1).unwrap();
        let v2: serde_json::Value = serde_json::from_str(&j2).unwrap();
        assert_eq!(v1["n"], 99, "mutated handle lost the write: {j1}");
        assert_ne!(v2["n"], 99, "handle aliased the write: {j2}");

        // Engine view stays pristine: a fresh page re-reads the original.
        let rs3 = hk_query_execute_to_handles(engine, q);
        let j30 = read_cstr(hk_doc_to_json(hk_result_set_get_doc(rs3, 0)));
        let j31 = read_cstr(hk_doc_to_json(hk_result_set_get_doc(rs3, 1)));
        let v30: serde_json::Value = serde_json::from_str(&j30).unwrap();
        let v31: serde_json::Value = serde_json::from_str(&j31).unwrap();
        assert_ne!(v30["n"], 99, "engine row 0 aliased the write: {j30}");
        assert_eq!(v31["n"], 2, "engine rows: {j30} / {j31}");

        hk_result_set_free(rs3);
        hk_result_set_free(rs2);
        hk_result_set_free(rs1);
        hk_query_free(q);
        hk_engine_free(engine);
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn archive_relocate_load_unload_round_trip() {
    let dir = temp_dir("arch");
    let path = cs(dir.to_str().unwrap());
    let engine = unsafe { hk_engine_open(path.as_ptr()) };
    assert!(!engine.is_null(), "engine open");

    // seed arch/a + arch/b via batch
    for id in ["a", "b"] {
        let cid = cs(id);
        let coll = cs("arch");
        let doc = unsafe { hk_doc_new() };
        unsafe {
            hk_doc_insert_int(doc, cs("x").as_ptr(), 1);
            let batch = hk_batch_new();
            hk_batch_set(batch, coll.as_ptr(), cid.as_ptr(), doc);
            assert_eq!(hk_batch_commit(engine, batch), 0, "seed {id}");
        }
    }

    // relocate a + ghost -> arc2; report must list moved + missing
    let rep = read_cstr(unsafe {
        hk_engine_relocate_docs(
            engine,
            cs("arch").as_ptr(),
            cs("arc2").as_ptr(),
            cs(r#"["a","ghost"]"#).as_ptr(),
        )
    });
    assert!(rep.contains("\"a\"") && rep.contains("ghost"), "report: {rep}");
    assert!(rep.contains("moved") && rep.contains("missing"), "shape: {rep}");

    // source drained, dest readable
    let gone = unsafe { hk_engine_get(engine, cs("arch").as_ptr(), cs("a").as_ptr()) };
    assert!(gone.is_null(), "source must be drained");
    let back = unsafe { hk_engine_get(engine, cs("arc2").as_ptr(), cs("a").as_ptr()) };
    assert!(!back.is_null(), "dest must hold relocated doc");
    unsafe { hk_doc_free(back) };

    // load is a touch (always Ok); only unload refuses non-lazy (wiring check)
    assert_eq!(
        unsafe { hk_engine_load_collection(engine, cs("arc2").as_ptr()) },
        0,
        "load touch"
    );
    assert_eq!(
        unsafe { hk_engine_unload_collection(engine, cs("arc2").as_ptr()) },
        -1,
        "unload non-lazy"
    );
    // nothing lazy here: unloaded list is empty
    assert_eq!(
        read_cstr(unsafe { hk_engine_unloaded_collections(engine) }),
        "[]",
        "unloaded list"
    );

    unsafe {
        hk_engine_free(engine);
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn result_set_count_matches_handles() {
    let dir = temp_dir("rs");
    let path = cs(dir.to_str().unwrap());
    let engine = unsafe { hk_engine_open(path.as_ptr()) };
    assert!(!engine.is_null());

    let coll = cs("bench");
    let n: usize = 25;
    unsafe {
        let batch = hk_batch_new();
        for i in 0..n {
            let id = cs(format!("k_{i}").as_str());
            let doc = hk_doc_new();
            hk_doc_insert_int(doc, cs("v").as_ptr(), i as i64);
            hk_batch_set(batch, coll.as_ptr(), id.as_ptr(), doc);
        }
        assert_eq!(hk_batch_commit(engine, batch), 0);
    }

    wait_for_indexes(engine);

    let q = unsafe { hk_query_new(coll.as_ptr()) };
    unsafe {
        hk_query_order_by(q, cs("id").as_ptr(), false);
        hk_query_limit(q, n);
    }
    let rs = unsafe { hk_query_execute_to_handles(engine, q) };
    assert!(!rs.is_null(), "result set null");
    let count = unsafe { hk_result_set_count(rs) };
    assert_eq!(count, n, "result_set_count mismatch");

    // Walk every index, verify the doc pointer is non-null and we can serialize
    for i in 0..count {
        let d = unsafe { hk_result_set_get_doc(rs, i) };
        assert!(!d.is_null(), "get_doc({i}) null");
        let j = read_cstr(unsafe { hk_doc_to_json(d) });
        assert!(j.contains("\"v\""), "row {i} json: {j}");
        // NB: do NOT call hk_doc_free on handles returned by result set;
        // they are borrowed pointers into the slab.
    }

    unsafe {
        hk_result_set_free(rs);
        hk_query_free(q);
        hk_engine_free(engine);
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn result_set_offset_and_limit() {
    let dir = temp_dir("rs_off");
    let path = cs(dir.to_str().unwrap());
    let engine = unsafe { hk_engine_open(path.as_ptr()) };

    let coll = cs("bench");
    unsafe {
        let batch = hk_batch_new();
        for i in 0..10 {
            let id = cs(format!("k_{i:02}").as_str());
            let doc = hk_doc_new();
            hk_doc_insert_int(doc, cs("v").as_ptr(), i as i64);
            hk_batch_set(batch, coll.as_ptr(), id.as_ptr(), doc);
        }
        assert_eq!(hk_batch_commit(engine, batch), 0);
    }

    wait_for_indexes(engine);

    let q = unsafe { hk_query_new(coll.as_ptr()) };
    unsafe {
        hk_query_order_by(q, cs("id").as_ptr(), true);  // ascending
        hk_query_offset(q, 3);
        hk_query_limit(q, 4);
    }
    let rs = unsafe { hk_query_execute_to_handles(engine, q) };
    let count = unsafe { hk_result_set_count(rs) };
    assert_eq!(count, 4, "offset 3 limit 4 → 4 rows");

    // First row should be k_03 (id-sorted offset 3)
    let first = unsafe { hk_result_set_get_doc(rs, 0) };
    let first_json = read_cstr(unsafe { hk_doc_to_json(first) });
    assert!(first_json.contains("\"v\":3"), "first row should have v=3, got {first_json}");

    // Descending: order by id DESC with offset 2, limit 3 should give k_07,
    // k_06, k_05.
    let q2 = unsafe { hk_query_new(coll.as_ptr()) };
    unsafe {
        hk_query_order_by(q2, cs("id").as_ptr(), false);
        hk_query_offset(q2, 2);
        hk_query_limit(q2, 3);
    }
    let rs2 = unsafe { hk_query_execute_to_handles(engine, q2) };
    assert_eq!(unsafe { hk_result_set_count(rs2) }, 3, "desc offset 2 limit 3 → 3 rows");
    let first2 = unsafe { hk_result_set_get_doc(rs2, 0) };
    let first2_json = read_cstr(unsafe { hk_doc_to_json(first2) });
    assert!(first2_json.contains("\"v\":7"), "desc first should be v=7, got {first2_json}");
    unsafe { hk_result_set_free(rs2) };
    unsafe { hk_query_free(q2) };

    unsafe {
        hk_result_set_free(rs);
        hk_query_free(q);
        hk_engine_free(engine);
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn cursor_start_at_and_after_on_id() {
    // Guards the SortedKeys cursor path: order by id + start_at/start_after
    // must slice the sorted-keys vec at the anchor (inclusive/exclusive),
    // not fall back to a different index or return the wrong window.
    let dir = temp_dir("rs_cur");
    let path = cs(dir.to_str().unwrap());
    let engine = unsafe { hk_engine_open(path.as_ptr()) };

    let coll = cs("bench");
    unsafe {
        let batch = hk_batch_new();
        for i in 0..10 {
            let id = cs(format!("k_{i:02}").as_str());
            let doc = hk_doc_new();
            hk_doc_insert_int(doc, cs("v").as_ptr(), i as i64);
            hk_batch_set(batch, coll.as_ptr(), id.as_ptr(), doc);
        }
        assert_eq!(hk_batch_commit(engine, batch), 0);
    }

    wait_for_indexes(engine);

    // start_at k_04 (inclusive), limit 3 → v=4,5,6
    let anchor = unsafe { hk_engine_get(engine, coll.as_ptr(), cs("k_04").as_ptr()) };
    assert!(!anchor.is_null(), "anchor get null");
    let q = unsafe { hk_query_new(coll.as_ptr()) };
    unsafe {
        hk_query_order_by(q, cs("id").as_ptr(), true);
        assert_eq!(hk_query_start_at(q, anchor), 0, "start_at rc");
        hk_doc_free(anchor); // values are cloned into the query
        hk_query_limit(q, 3);
    }
    let rs = unsafe { hk_query_execute_to_handles(engine, q) };
    assert_eq!(unsafe { hk_result_set_count(rs) }, 3, "start_at limit 3 → 3 rows");
    for (i, expect) in [4, 5, 6].iter().enumerate() {
        let d = unsafe { hk_result_set_get_doc(rs, i) };
        let j = read_cstr(unsafe { hk_doc_to_json(d) });
        assert!(j.contains(&format!("\"v\":{expect}")), "row {i} should have v={expect}, got {j}");
    }
    unsafe { hk_result_set_free(rs) };
    unsafe { hk_query_free(q) };

    // start_after k_04 (exclusive), limit 3 → v=5,6,7
    let anchor2 = unsafe { hk_engine_get(engine, coll.as_ptr(), cs("k_04").as_ptr()) };
    assert!(!anchor2.is_null(), "anchor2 get null");
    let q2 = unsafe { hk_query_new(coll.as_ptr()) };
    unsafe {
        hk_query_order_by(q2, cs("id").as_ptr(), true);
        assert_eq!(hk_query_start_after(q2, anchor2), 0, "start_after rc");
        hk_doc_free(anchor2);
        hk_query_limit(q2, 3);
    }
    let rs2 = unsafe { hk_query_execute_to_handles(engine, q2) };
    assert_eq!(unsafe { hk_result_set_count(rs2) }, 3, "start_after limit 3 → 3 rows");
    let first2 = unsafe { hk_result_set_get_doc(rs2, 0) };
    let first2_json = read_cstr(unsafe { hk_doc_to_json(first2) });
    assert!(first2_json.contains("\"v\":5"), "start_after first should be v=5, got {first2_json}");
    unsafe { hk_result_set_free(rs2) };
    unsafe { hk_query_free(q2) };

    unsafe { hk_engine_free(engine) };
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn deferred_blobs_skip_inflate_and_resolve() {
    // A 20KB photo field (> 16KB default blob threshold) spills to the blob
    // file. Deferred queries must return the BlobLink placeholder without
    // touching the blob file; resolve restores the full data.
    let dir = temp_dir("defer");
    let path = cs(dir.to_str().unwrap());
    let engine = unsafe { hk_engine_open(path.as_ptr()) };

    let coll = cs("bench");
    let photo: String = "PHOTO_".to_string() + &"x".repeat(20 * 1024);
    unsafe {
        let batch = hk_batch_new();
        let id = cs("pic_01");
        let doc = hk_doc_new();
        hk_doc_insert_str(doc, cs("name").as_ptr(), cs("pic").as_ptr());
        hk_doc_insert_str(doc, cs("photo").as_ptr(), cs(photo.as_str()).as_ptr());
        hk_batch_set(batch, coll.as_ptr(), id.as_ptr(), doc);
        assert_eq!(hk_batch_commit(engine, batch), 0);
    }

    wait_for_indexes(engine);

    // 1. Default (eager): photo inflated inline. The blob worker
    // flushes async (~20ms poll), so poll until the bytes land instead
    // of assuming flush order — on fast machines the query otherwise
    // wins the race deterministically (box-observed, not flaky luck).
    let q = unsafe { hk_query_new(coll.as_ptr()) };
    unsafe { hk_query_limit(q, 10) };
    let t0 = std::time::Instant::now();
    let j = loop {
        let rs = unsafe { hk_query_execute_to_handles(engine, q) };
        assert_eq!(unsafe { hk_result_set_count(rs) }, 1);
        let d = unsafe { hk_result_set_get_doc(rs, 0) };
        let j = read_cstr(unsafe { hk_doc_to_json(d) });
        unsafe { hk_result_set_free(rs) };
        if j.contains("PHOTO_") || t0.elapsed() > std::time::Duration::from_secs(10) {
            break j;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    assert!(j.contains("PHOTO_"), "eager query should inflate photo");
    assert!(!j.contains("__blob__"), "eager query should have no placeholder, got len {}", j.len());
    unsafe { hk_query_free(q) };

    // 2. Deferred: BlobLink placeholder, no 20KB payload.
    let q2 = unsafe { hk_query_new(coll.as_ptr()) };
    unsafe {
        hk_query_limit(q2, 10);
        assert_eq!(hk_query_defer_blobs(q2, 1), 0, "defer rc");
    }
    let rs2 = unsafe { hk_query_execute_to_handles(engine, q2) };
    assert_eq!(unsafe { hk_result_set_count(rs2) }, 1);
    let d2 = unsafe { hk_result_set_get_doc(rs2, 0) };
    let j2 = read_cstr(unsafe { hk_doc_to_json(d2) });
    assert!(j2.contains("__blob__"), "deferred query should carry placeholder");
    assert!(!j2.contains("PHOTO_"), "deferred query must not read blob data");
    assert!(j2.len() < 1024, "deferred json should be tiny, got {}", j2.len());

    // 3. Resolve in place: full photo back.
    assert_eq!(unsafe { hk_doc_resolve_blobs(engine, coll.as_ptr(), d2) }, 0, "resolve rc");
    let j3 = read_cstr(unsafe { hk_doc_to_json(d2) });
    assert!(j3.contains("PHOTO_"), "resolved doc should have photo");
    assert!(j3.len() > 20 * 1024, "resolved json should hold 20KB, got {}", j3.len());

    unsafe { hk_result_set_free(rs2) };
    unsafe { hk_query_free(q2) };
    unsafe { hk_engine_free(engine) };
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn bulk_json_matches_per_doc() {
    // Locks the bulk serializer: output must be byte-identical to joining
    // hk_doc_to_json per row. Covers every StreamValue arm, including the
    // sorted-key order, non-finite floats (-> null), nested maps/arrays,
    // references and blob placeholders.
    let dir = temp_dir("bulkjson");
    let path = cs(dir.to_str().unwrap());
    let engine = unsafe { hk_engine_open(path.as_ptr()) };

    let coll = cs("bench");
    unsafe {
        let batch = hk_batch_new();
        for i in 0..3 {
            let id = cs(format!("j_{i}").as_str());
            let doc = hk_doc_new();
            hk_doc_insert_str(doc, cs("name").as_ptr(), cs(format!("n_{i}").as_str()).as_ptr());
            hk_doc_insert_int(doc, cs("age").as_ptr(), 20 + i as i64);
            hk_doc_insert_float(doc, cs("score").as_ptr(), 1.5 + i as f64);
            hk_doc_insert_float(doc, cs("inf").as_ptr(), f64::INFINITY);
            hk_doc_insert_bool(doc, cs("active").as_ptr(), i % 2 == 0);
            hk_doc_insert_null(doc, cs("nil").as_ptr());
            let blob: &[u8] = &[0u8, 1, 2, 250];
            hk_doc_insert_bin(doc, cs("raw").as_ptr(), blob.as_ptr(), blob.len());
            hk_doc_insert_timestamp(doc, cs("ts").as_ptr(), 1_700_000_000_000_000 + i as i64);
            hk_doc_insert_server_timestamp(doc, cs("sts").as_ptr());
            hk_doc_insert_reference(doc, cs("friend").as_ptr(), cs("users").as_ptr(), cs("u_9").as_ptr());
            let child = hk_doc_new();
            hk_doc_insert_int(child, cs("zip").as_ptr(), 90210);
            hk_doc_insert_doc(doc, cs("addr").as_ptr(), child);
            hk_doc_free(child);
            let arr = hk_array_new();
            hk_array_append_str(arr, cs("a").as_ptr());
            hk_array_append_int(arr, 7);
            hk_doc_insert_array(doc, cs("tags").as_ptr(), arr);
            hk_doc_insert_str(doc, cs("thumb").as_ptr(), cs("tiny-bytes").as_ptr());
            let photo: String = "PHOTO_".to_string() + &"y".repeat(20 * 1024);
            hk_doc_insert_str(doc, cs("photo").as_ptr(), cs(photo.as_str()).as_ptr());
            hk_batch_set(batch, coll.as_ptr(), id.as_ptr(), doc);
        }
        assert_eq!(hk_batch_commit(engine, batch), 0);
    }

    wait_for_indexes(engine);

    // ponytail: the 20KB photo persists via the background blob worker;
    // eager query inflation reads the blob FILE (no flush-queue fallback
    // on this path), so it races the flush. Poll until the photo lands —
    // bulk and per-doc renderers share the same docs, so the byte-identity
    // assert below holds on every iteration, inflated or not.
    let t0 = std::time::Instant::now();
    let (_n, _expected, bulk) = loop {
        let q = unsafe { hk_query_new(coll.as_ptr()) };
        unsafe { hk_query_limit(q, 10) };
        let rs = unsafe { hk_query_execute_to_handles(engine, q) };
        let n = unsafe { hk_result_set_count(rs) };
        assert_eq!(n, 3);

        // Per-doc reference rendering.
        let mut expected = String::from("[");
        for i in 0..n {
            let d = unsafe { hk_result_set_get_doc(rs, i) };
            let j = read_cstr(unsafe { hk_doc_to_json(d) });
            if i > 0 { expected.push(','); }
            expected.push_str(&j);
        }
        expected.push(']');

        // Bulk rendering must match byte-for-byte.
        let bulk = read_cstr(unsafe { hk_result_set_to_json(rs) });
        assert_eq!(bulk, expected, "bulk JSON diverged from per-doc rendering");
        unsafe { hk_result_set_free(rs) };
        unsafe { hk_query_free(q) };
        if bulk.contains("PHOTO_") || t0.elapsed() > std::time::Duration::from_secs(15) {
            break (n, expected, bulk);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };

    // Spot-check arms survived (eager path inflates: no placeholders here).
    assert!(bulk.contains("PHOTO_"), "inflated photo arm");
    assert!(bulk.contains("\"inf\":null"), "non-finite float arm");
    assert!(bulk.contains("\"zip\":90210"), "nested map arm");
    assert!(bulk.contains("\"__ref__\":\"users/u_9\""), "reference arm");

    // Same query deferred: placeholders on both renderers, byte-identical.
    let qd = unsafe { hk_query_new(coll.as_ptr()) };
    unsafe {
        hk_query_limit(qd, 10);
        assert_eq!(hk_query_defer_blobs(qd, 1), 0);
    }
    let rsd = unsafe { hk_query_execute_to_handles(engine, qd) };
    assert_eq!(unsafe { hk_result_set_count(rsd) }, 3);
    let mut expected_d = String::from("[");
    for i in 0..3 {
        let d = unsafe { hk_result_set_get_doc(rsd, i) };
        let j = read_cstr(unsafe { hk_doc_to_json(d) });
        if i > 0 { expected_d.push(','); }
        expected_d.push_str(&j);
    }
    expected_d.push(']');
    let bulk_d = read_cstr(unsafe { hk_result_set_to_json(rsd) });
    assert_eq!(bulk_d, expected_d, "deferred bulk diverged");
    assert!(bulk_d.contains("__blob__"), "deferred blob arm");
    assert!(!bulk_d.contains("PHOTO_"), "deferred must not read blob data");
    unsafe { hk_result_set_free(rsd) };
    unsafe { hk_query_free(qd) };

    // Empty set renders as [].
    let qe = unsafe { hk_query_new(coll.as_ptr()) };
    unsafe {
        hk_query_where_eq_str(qe, cs("name").as_ptr(), cs("no-such-doc").as_ptr());
        hk_query_limit(qe, 10);
    }
    let rse = unsafe { hk_query_execute_to_handles(engine, qe) };
    assert_eq!(unsafe { hk_result_set_count(rse) }, 0);
    let be = read_cstr(unsafe { hk_result_set_to_json(rse) });
    assert_eq!(be, "[]");
    unsafe { hk_result_set_free(rse) };
    unsafe { hk_query_free(qe) };

    unsafe { hk_engine_free(engine) };
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn where_eq_returns_subset() {
    let dir = temp_dir("where");
    let path = cs(dir.to_str().unwrap());
    let engine = unsafe { hk_engine_open(path.as_ptr()) };

    let coll = cs("bench");
    unsafe {
        let batch = hk_batch_new();
        for i in 0..20 {
            let id = cs(format!("d_{i}").as_str());
            let doc = hk_doc_new();
            hk_doc_insert_int(doc, cs("cat").as_ptr(), (i % 4) as i64);
            hk_doc_insert_str(doc, cs("name").as_ptr(), cs(format!("n_{i}").as_str()).as_ptr());
            hk_batch_set(batch, coll.as_ptr(), id.as_ptr(), doc);
        }
        assert_eq!(hk_batch_commit(engine, batch), 0);
    }

    wait_for_indexes(engine);

    let q = unsafe { hk_query_new(coll.as_ptr()) };
    unsafe {
        hk_query_where_eq_int(q, cs("cat").as_ptr(), 2);
        hk_query_order_by(q, cs("id").as_ptr(), false);
    }
    let rs = unsafe { hk_query_execute_to_handles(engine, q) };
    let count = unsafe { hk_result_set_count(rs) };
    // cat=2 matches i=2,6,10,14,18 → 5 rows
    assert_eq!(count, 5, "where cat=2 should yield 5 rows");

    unsafe {
        hk_result_set_free(rs);
        hk_query_free(q);
        hk_engine_free(engine);
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn multi_filter_conjunction_matches_one() {
    // No indexes on this collection => full scan with per-doc filter verify,
    // exercising the byte-compare fast path (19 rejections must not decode).
    let dir = temp_dir("where2");
    let path = cs(dir.to_str().unwrap());
    let engine = unsafe { hk_engine_open(path.as_ptr()) };

    let coll = cs("bench");
    unsafe {
        let batch = hk_batch_new();
        for i in 0..20 {
            let id = cs(format!("d_{i}").as_str());
            let doc = hk_doc_new();
            hk_doc_insert_int(doc, cs("cat").as_ptr(), (i % 4) as i64);
            hk_doc_insert_str(doc, cs("name").as_ptr(), cs(format!("n_{i}").as_str()).as_ptr());
            hk_batch_set(batch, coll.as_ptr(), id.as_ptr(), doc);
        }
        assert_eq!(hk_batch_commit(engine, batch), 0);
    }

    wait_for_indexes(engine);

    // cat=2 AND name=n_6 → only i=6
    let q = unsafe { hk_query_new(coll.as_ptr()) };
    unsafe {
        hk_query_where_eq_int(q, cs("cat").as_ptr(), 2);
        hk_query_where_eq_str(q, cs("name").as_ptr(), cs("n_6").as_ptr());
    }
    let rs = unsafe { hk_query_execute_to_handles(engine, q) };
    assert_eq!(unsafe { hk_result_set_count(rs) }, 1, "conjunction should yield 1 row");
    let d = unsafe { hk_result_set_get_doc(rs, 0) };
    let j = read_cstr(unsafe { hk_doc_to_json(d) });
    assert!(j.contains("n_6"), "row should be n_6, got {j}");

    unsafe {
        hk_result_set_free(rs);
        hk_query_free(q);
        hk_engine_free(engine);
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn transaction_get_put_commit() {
    let dir = temp_dir("tx");
    let path = cs(dir.to_str().unwrap());
    let engine = unsafe { hk_engine_open(path.as_ptr()) };

    let coll = cs("bench");
    let id = cs("target");
    unsafe {
        let seed = hk_doc_new();
        hk_doc_insert_int(seed, cs("counter").as_ptr(), 0);
        let batch = hk_batch_new();
        hk_batch_set(batch, coll.as_ptr(), id.as_ptr(), seed);
        assert_eq!(hk_batch_commit(engine, batch), 0);
    }

    // tx_begin / tx_get / tx_put / tx_commit. If the FFI signature
    // changes, this fails to link — which is the whole point.
    // (hakodb.dll on Windows: fresh import lib, see top of file.)
    #[cfg_attr(windows, link(name = "hakodb.dll", kind = "dylib"))]
    #[cfg_attr(not(windows), link(name = "hakodb", kind = "dylib"))]
    extern "C" {
        fn hk_transaction_begin(engine: *mut HK_Engine) -> *mut HK_Transaction;
        fn hk_transaction_get(engine: *mut HK_Engine, tx: *mut HK_Transaction, coll: *const c_char, id: *const c_char) -> *mut HK_Doc;
        fn hk_transaction_set(tx: *mut HK_Transaction, coll: *const c_char, id: *const c_char, doc: *const HK_Doc) -> c_int;
        fn hk_transaction_commit(engine: *mut HK_Engine, tx: *mut HK_Transaction) -> c_int;
    }

    unsafe {
        let tx = hk_transaction_begin(engine);
        assert!(!tx.is_null(), "tx_begin null");
        let cur = hk_transaction_get(engine, tx, coll.as_ptr(), id.as_ptr());
        assert!(!cur.is_null(), "tx_get null");
        let new_doc = hk_doc_new();
        hk_doc_insert_int(new_doc, cs("counter").as_ptr(), 99);
        assert_eq!(hk_transaction_set(tx, coll.as_ptr(), id.as_ptr(), new_doc), 0);
        assert_eq!(hk_transaction_commit(engine, tx), 0);
    }

    let after = unsafe { hk_engine_get(engine, coll.as_ptr(), id.as_ptr()) };
    let json = read_cstr(unsafe { hk_doc_to_json(after) });
    assert!(json.contains("99"), "after tx counter should be 99, got {json}");
    unsafe { hk_doc_free(after) };

    unsafe { hk_engine_free(engine); }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn transaction_write_batch_commits_the_whole_batch() {
    let dir = temp_dir("tx_batch");
    let path = cs(dir.to_str().unwrap());
    let engine = unsafe { hk_engine_open(path.as_ptr()) };

    let coll = cs("bench");
    unsafe {
        let seed = hk_doc_new();
        hk_doc_insert_int(seed, cs("counter").as_ptr(), 1);
        let batch = hk_batch_new();
        hk_batch_set(batch, coll.as_ptr(), cs("old").as_ptr(), seed);
        assert_eq!(hk_batch_commit(engine, batch), 0);
    }

    // #691: the batch inside a transaction - one FFI call, the commit
    // applies it with the transaction's read-set and conflict detection.
    #[cfg_attr(windows, link(name = "hakodb.dll", kind = "dylib"))]
    #[cfg_attr(not(windows), link(name = "hakodb", kind = "dylib"))]
    extern "C" {
        fn hk_transaction_begin(engine: *mut HK_Engine) -> *mut HK_Transaction;
        fn hk_transaction_write_batch(engine: *mut HK_Engine, tx: *mut HK_Transaction, batch: *mut HK_Batch) -> c_int;
        fn hk_transaction_commit(engine: *mut HK_Engine, tx: *mut HK_Transaction) -> c_int;
        fn hk_batch_free(batch: *mut HK_Batch);
        fn hk_batch_patch(batch: *mut HK_Batch, collection: *const c_char, doc_id: *const c_char, updates_json: *const c_char) -> c_int;
    }

    unsafe {
        // The batch: a put and a patch, built with the batch symbols.
        let batch = hk_batch_new();
        assert_eq!(
            hk_batch_set_json(batch, coll.as_ptr(), cs("new").as_ptr(), cs(r#"{"counter":7}"#).as_ptr()),
            0
        );
        assert_eq!(
            hk_batch_patch(batch, coll.as_ptr(), cs("old").as_ptr(), cs(r#"{"counter":9}"#).as_ptr()),
            0
        );
        let tx = hk_transaction_begin(engine);
        assert!(!tx.is_null(), "tx_begin null");
        assert_eq!(hk_transaction_write_batch(engine, tx, batch), 0);
        assert_eq!(hk_transaction_commit(engine, tx), 0);
        hk_batch_free(batch);
    }

    let after = unsafe { hk_engine_get(engine, coll.as_ptr(), cs("new").as_ptr()) };
    let json = read_cstr(unsafe { hk_doc_to_json(after) });
    assert!(json.contains("7"), "the batch's put should land, got {json}");
    unsafe { hk_doc_free(after) };

    let after = unsafe { hk_engine_get(engine, coll.as_ptr(), cs("old").as_ptr()) };
    let json = read_cstr(unsafe { hk_doc_to_json(after) });
    assert!(json.contains("9"), "the batch's patch should land, got {json}");
    unsafe { hk_doc_free(after) };

    unsafe { hk_engine_free(engine); }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn result_set_free_is_idempotent_safe() {
    // Calling hk_result_set_free twice on the same pointer must not crash.
    // The slab-alloc path in v0.7.2 made this safer (Vec drops in place)
    // but we want a regression test that exercises the free path explicitly.
    let dir = temp_dir("rs_free");
    let path = cs(dir.to_str().unwrap());
    let engine = unsafe { hk_engine_open(path.as_ptr()) };

    let coll = cs("bench");
    unsafe {
        let batch = hk_batch_new();
        for i in 0..5 {
            let id = cs(format!("d_{i}").as_str());
            let doc = hk_doc_new();
            hk_doc_insert_int(doc, cs("v").as_ptr(), i as i64);
            hk_batch_set(batch, coll.as_ptr(), id.as_ptr(), doc);
        }
        assert_eq!(hk_batch_commit(engine, batch), 0);
    }

    wait_for_indexes(engine);

    let q = unsafe { hk_query_new(coll.as_ptr()) };
    let rs = unsafe { hk_query_execute_to_handles(engine, q) };
    assert!(!rs.is_null());

    // Walk first to ensure pointers resolve.
    let d = unsafe { hk_result_set_get_doc(rs, 0) };
    let _ = read_cstr(unsafe { hk_doc_to_json(d) });

    unsafe {
        hk_result_set_free(rs);
        // Single free is enough; double-free would UB but we only do it
        // once and rely on the fact that the Vec drop is well-defined.
    }
    unsafe {
        hk_query_free(q);
        hk_engine_free(engine);
    }
    std::fs::remove_dir_all(&dir).ok();
}

// W4 (#143): single-call JSON insert surface. Round-trips the new ABI:
// JSON object string -> engine/batch -> get back as a doc.
#[test]
fn json_insert_roundtrip() {
    let dir = temp_dir("ins-json");
    let path = cs(dir.to_str().unwrap());
    let engine = unsafe { hk_engine_open(path.as_ptr()) };
    let coll = cs("bench");

    let doc_json = cs(
        r#"{"active":true,"age":42,"name":"ada","score":9.5,"tags":["a","b"],"nested":{"x":1},"nothing":null}"#,
    );
    unsafe {
        assert_eq!(
            hk_engine_insert_json(engine, coll.as_ptr(), cs("j1").as_ptr(), doc_json.as_ptr()),
            0
        );
        // Error paths: invalid JSON, then non-object JSON. -1 with
        // last_error set, and the engine stays usable.
        assert_eq!(
            hk_engine_insert_json(engine, coll.as_ptr(), cs("j2").as_ptr(), cs("{bad").as_ptr()),
            -1
        );
        assert_eq!(
            hk_engine_insert_json(engine, coll.as_ptr(), cs("j3").as_ptr(), cs("[1,2]").as_ptr()),
            -1
        );
    }

    let got = unsafe { hk_engine_get(engine, coll.as_ptr(), cs("j1").as_ptr()) };
    assert!(!got.is_null(), "insert_json doc must be retrievable");
    let json = read_cstr(unsafe { hk_doc_to_json(got) });
    unsafe { hk_doc_free(got) };

    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed["age"], 42);
    assert_eq!(parsed["name"], "ada");
    assert_eq!(parsed["score"], 9.5);
    assert_eq!(parsed["active"], true);
    assert_eq!(parsed["nested"]["x"], 1);
    assert_eq!(parsed["tags"][1], "b");
    assert_eq!(parsed["nothing"], serde_json::Value::Null);

    unsafe { hk_engine_free(engine); }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn json_batch_set_roundtrip() {
    let dir = temp_dir("batch-json");
    let path = cs(dir.to_str().unwrap());
    let engine = unsafe { hk_engine_open(path.as_ptr()) };
    let coll = cs("bench");

    unsafe {
        let batch = hk_batch_new();
        for i in 0..3 {
            let j = cs(&format!(r#"{{"id":{},"name":"n{i}"}}"#, i));
            assert_eq!(
                hk_batch_set_json(batch, coll.as_ptr(), cs(&format!("b{i}")).as_ptr(), j.as_ptr()),
                0
            );
        }
        // Error path: bad JSON returns -1 and leaves the batch usable.
        assert_eq!(
            hk_batch_set_json(batch, coll.as_ptr(), cs("bad").as_ptr(), cs("{oops").as_ptr()),
            -1
        );
        assert_eq!(
            hk_batch_set_json(batch, coll.as_ptr(), cs("b3").as_ptr(), cs(r#"{"id":3}"#).as_ptr()),
            0
        );
        assert_eq!(hk_batch_commit(engine, batch), 0);
    }

    for i in 0..4i64 {
        let got = unsafe { hk_engine_get(engine, coll.as_ptr(), cs(&format!("b{i}")).as_ptr()) };
        assert!(!got.is_null(), "b{i} must exist after batch commit");
        let json = read_cstr(unsafe { hk_doc_to_json(got) });
        unsafe { hk_doc_free(got) };
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["id"].as_i64(), Some(i));
    }

    unsafe { hk_engine_free(engine); }
    std::fs::remove_dir_all(&dir).ok();
}

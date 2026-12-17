// The HQL surface in the FFI (#668, the HQL Phase 7).
//
// The Rust surface (`hakodb::hql`, Phases 2-6) landed in the Rust API
// only: a C/JS consumer could not run an HQL script, could not bind the
// parameters, and could not open a session (the transaction state between
// the statements).
//
// The tests bind to the cdylib via extern "C" - the same style as the
// other FFI tests (`ffi_nested_family.rs`).

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int};
use std::path::PathBuf;

#[repr(C)]
pub struct HK_Engine {
    _private: [u8; 0],
}
#[repr(C)]
pub struct HK_HqlSession {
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
    fn hk_doc_insert_int(doc: *mut HK_Doc, key: *const c_char, value: i64) -> c_int;
    fn hk_engine_insert(engine: *mut HK_Engine, collection: *const c_char, id: *const c_char, doc: *const HK_Doc) -> c_int;
    fn hk_engine_get(engine: *mut HK_Engine, collection: *const c_char, id: *const c_char) -> *mut HK_Doc;
    fn hk_hql_execute(
        engine: *mut HK_Engine,
        hql: *const c_char,
        params_json: *const c_char,
    ) -> *mut c_char;
    fn hk_hql_begin(engine: *mut HK_Engine) -> *mut HK_HqlSession;
    fn hk_hql_execute_in(
        session: *mut HK_HqlSession,
        hql: *const c_char,
        params_json: *const c_char,
    ) -> *mut c_char;
    fn hk_hql_commit(session: *mut HK_HqlSession) -> c_int;
    fn hk_hql_rollback(session: *mut HK_HqlSession) -> c_int;
    fn hk_hql_free(session: *mut HK_HqlSession);
    fn hk_hql_error_kind() -> c_int;
    fn hk_string_free(s: *mut c_char);
    fn hk_last_error() -> *const c_char;
}

#[repr(C)]
pub struct HK_Doc {
    _private: [u8; 0],
}

fn cs(s: &str) -> CString {
    CString::new(s).unwrap()
}

fn read_cstr(ptr: *mut c_char) -> String {
    assert!(!ptr.is_null(), "null C string from FFI: {}", last_error());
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
    std::env::temp_dir().join(format!("fl-hql-{suffix}-{nanos}-{tid}"))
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

/// Open an engine with one user in it.
fn open_with_user(suffix: &str) -> (*mut HK_Engine, PathBuf) {
    let dir = temp_dir(suffix);
    let path = cs(dir.to_str().unwrap());
    let engine = unsafe { hk_engine_open(path.as_ptr()) };
    assert!(!engine.is_null(), "engine open");
    wait_for_indexes(engine);

    let doc = unsafe { hk_doc_new() };
    unsafe {
        hk_doc_insert_str(doc, cs("name").as_ptr(), cs("alice").as_ptr());
        hk_doc_insert_int(doc, cs("age").as_ptr(), 30);
        assert_eq!(
            hk_engine_insert(engine, cs("users").as_ptr(), cs("u1").as_ptr(), doc),
            0
        );
        hk_doc_free(doc);
    }
    (engine, dir)
}

/// Open an engine with two users in two departments.
fn open_with_departments(suffix: &str) -> (*mut HK_Engine, PathBuf) {
    let dir = temp_dir(suffix);
    let path = cs(dir.to_str().unwrap());
    let engine = unsafe { hk_engine_open(path.as_ptr()) };
    assert!(!engine.is_null(), "engine open");
    wait_for_indexes(engine);

    for (id, name, age, dept) in [
        ("u1", "alice", 30_i64, "eng"),
        ("u2", "bob", 25, "ops"),
    ] {
        let doc = unsafe { hk_doc_new() };
        unsafe {
            hk_doc_insert_str(doc, cs("name").as_ptr(), cs(name).as_ptr());
            hk_doc_insert_int(doc, cs("age").as_ptr(), age);
            hk_doc_insert_str(doc, cs("dept").as_ptr(), cs(dept).as_ptr());
            assert_eq!(
                hk_engine_insert(engine, cs("users").as_ptr(), cs(id).as_ptr(), doc),
                0
            );
            hk_doc_free(doc);
        }
    }
    (engine, dir)
}

/// Open an engine with one author and one book that points at it.
fn open_with_a_book(suffix: &str) -> (*mut HK_Engine, PathBuf) {
    let dir = temp_dir(suffix);
    let path = cs(dir.to_str().unwrap());
    let engine = unsafe { hk_engine_open(path.as_ptr()) };
    assert!(!engine.is_null(), "engine open");
    wait_for_indexes(engine);

    let author = unsafe { hk_doc_new() };
    unsafe {
        hk_doc_insert_str(author, cs("name").as_ptr(), cs("alice").as_ptr());
        assert_eq!(
            hk_engine_insert(engine, cs("authors").as_ptr(), cs("a1").as_ptr(), author),
            0
        );
        hk_doc_free(author);
    }
    let book = unsafe { hk_doc_new() };
    unsafe {
        hk_doc_insert_str(book, cs("title").as_ptr(), cs("Rust").as_ptr());
        hk_doc_insert_str(book, cs("author").as_ptr(), cs("a1").as_ptr());
        assert_eq!(
            hk_engine_insert(engine, cs("books").as_ptr(), cs("b1").as_ptr(), book),
            0
        );
        hk_doc_free(book);
    }
    (engine, dir)
}

/// The script answers the rows as a JSON array - the shape the study's §10
/// fixes for the SDKs: the **key first** (under `_id`), the columns in the
/// **SELECT's order**.
#[test]
fn the_script_answers_the_rows_as_json() {
    let (engine, dir) = open_with_user("rows");
    let json = unsafe { hk_hql_execute(engine, cs("SELECT name, age FROM users").as_ptr(), std::ptr::null()) };
    let rows = read_cstr(json);
    assert_eq!(
        rows, r#"[{"_id":"u1","name":"alice","age":30}]"#,
        "the row carries the key and the columns, in order"
    );

    unsafe { hk_engine_free(engine) };
    std::fs::remove_dir_all(&dir).ok();
}

/// A document's own `id` field keeps its name - the key rides under `_id`,
/// so the two never collide.
#[test]
fn a_document_id_field_does_not_collide_with_the_key() {
    let (engine, dir) = open_with_user("idfield");
    let doc = unsafe { hk_doc_new() };
    unsafe {
        hk_doc_insert_str(doc, cs("id").as_ptr(), cs("external-1").as_ptr());
        assert_eq!(
            hk_engine_insert(engine, cs("users").as_ptr(), cs("u1").as_ptr(), doc),
            0
        );
        hk_doc_free(doc);
    }
    let json = unsafe { hk_hql_execute(engine, cs("SELECT * FROM users").as_ptr(), std::ptr::null()) };
    let rows = read_cstr(json);
    assert_eq!(
        rows, r#"[{"_id":"u1","id":"external-1"}]"#,
        "the key and the field keep their own names"
    );

    unsafe { hk_engine_free(engine) };
    std::fs::remove_dir_all(&dir).ok();
}

/// The aggregate commands answer through the **same** script path - no new
/// symbol. A row that is not a document carries no `_id` key: the
/// aggregate-only row carries the aggregates, the grouped row carries the
/// group key + the aggregate.
#[test]
fn the_aggregate_commands_answer_their_rows_as_json() {
    let (engine, dir) = open_with_departments("aggregate");
    let json = unsafe {
        hk_hql_execute(
            engine,
            cs("SELECT COUNT(*), SUM(age) FROM users").as_ptr(),
            std::ptr::null(),
        )
    };
    let rows = read_cstr(json);
    assert_eq!(
        rows, r#"[{"count":2.0,"sum_age":55.0}]"#,
        "the aggregate row carries the aggregates"
    );

    let json = unsafe {
        hk_hql_execute(
            engine,
            cs("SELECT dept, COUNT(*) FROM users GROUP BY dept").as_ptr(),
            std::ptr::null(),
        )
    };
    let rows = read_cstr(json);
    assert_eq!(
        rows,
        r#"[{"dept":"eng","count":1.0},{"dept":"ops","count":1.0}]"#,
        "the grouped rows carry the group key and the aggregate"
    );

    unsafe { hk_engine_free(engine) };
    std::fs::remove_dir_all(&dir).ok();
}

/// The `HAVING` clause rides the **same** script path - no new symbol. The
/// clause filters the **groups**, so only the matching group comes back.
#[test]
fn the_having_filters_the_groups_over_the_ffi() {
    let (engine, dir) = open_with_departments("having");
    let json = unsafe {
        hk_hql_execute(
            engine,
            cs("SELECT dept, COUNT(*) FROM users GROUP BY dept HAVING dept = 'eng'").as_ptr(),
            std::ptr::null(),
        )
    };
    let rows = read_cstr(json);
    assert_eq!(
        rows,
        r#"[{"dept":"eng","count":1.0}]"#,
        "the clause filtered the groups"
    );

    unsafe { hk_engine_free(engine) };
    std::fs::remove_dir_all(&dir).ok();
}

/// The `JOIN` command rides the **same** script path - no new symbol. The
/// row carries the outer document's key under `_id` and the inner document's
/// fields in the reserved namespace.
#[test]
fn the_join_answers_its_rows_as_json() {
    let (engine, dir) = open_with_a_book("join");
    let json = unsafe {
        hk_hql_execute(
            engine,
            cs("JOIN books authors ON author = _id").as_ptr(),
            std::ptr::null(),
        )
    };
    let rows = read_cstr(json);
    assert_eq!(
        rows,
        r#"[{"_id":"b1","author":"a1","title":"Rust","_inner_id":"a1","_inner_name":"alice"}]"#,
        "the joined row carries both sides"
    );

    unsafe { hk_engine_free(engine) };
    std::fs::remove_dir_all(&dir).ok();
}

/// The `UPSERT` command rides the **same** script path - no new symbol. The
/// row carries the affected document's key under `_id`, the written fields
/// and the branch.
#[test]
fn the_upsert_answers_its_row_as_json() {
    let (engine, dir) = open_with_departments("upsert");
    // The conflict: the document that holds the conflict target's value is
    // updated, and its key is the row's `_id`.
    let json = unsafe {
        hk_hql_execute(
            engine,
            cs(
                "UPSERT INTO users ID 'u3' CONFLICT dept VALUES {dept: 'eng', name: 'alice2'}",
            )
            .as_ptr(),
            std::ptr::null(),
        )
    };
    let rows = read_cstr(json);
    assert_eq!(
        rows,
        r#"[{"_id":"u1","dept":"eng","name":"alice2","upserted":"updated"}]"#,
        "the row carries the matched document and the branch"
    );
    // No conflict: the document is inserted under its id.
    let json = unsafe {
        hk_hql_execute(
            engine,
            cs(
                "UPSERT INTO users ID 'u3' CONFLICT dept VALUES {dept: 'sales', name: 'carol'}",
            )
            .as_ptr(),
            std::ptr::null(),
        )
    };
    let rows = read_cstr(json);
    assert_eq!(
        rows,
        r#"[{"_id":"u3","dept":"sales","name":"carol","upserted":"inserted"}]"#,
        "the row carries the inserted document"
    );

    unsafe { hk_engine_free(engine) };
    std::fs::remove_dir_all(&dir).ok();
}

/// The `DISTINCT` command rides the **same** script path - no new symbol.
/// The row keeps one row per distinct value of the selected fields.
#[test]
fn the_distinct_answers_its_rows_as_json() {
    let (engine, dir) = open_with_departments("distinct");
    let json = unsafe {
        hk_hql_execute(
            engine,
            cs("SELECT DISTINCT dept FROM users").as_ptr(),
            std::ptr::null(),
        )
    };
    let rows = read_cstr(json);
    let parsed: serde_json::Value = serde_json::from_str(&rows).expect("json");
    let list = parsed.as_array().expect("an array").clone();
    assert_eq!(list.len(), 2, "one row per department: {rows}");
    // The row's shape: the key under `_id`, the column by its name.
    for row in &list {
        assert!(row.get("_id").is_some(), "the row carries the key: {rows}");
        assert!(row.get("dept").is_some(), "the row carries the column: {rows}");
    }
    // The order is the engine's own row order (the de-dup never reorders
    // what survives), so the set is what the test pins.
    let mut depts: Vec<String> = list
        .iter()
        .map(|row| {
            row.get("dept")
                .and_then(|value| value.as_str())
                .unwrap_or("<null>")
                .to_string()
        })
        .collect();
    depts.sort();
    assert_eq!(depts, vec!["eng".to_string(), "ops".to_string()]);

    unsafe { hk_engine_free(engine) };
    std::fs::remove_dir_all(&dir).ok();
}

/// The named parameters bind from a JSON object.
#[test]
fn the_named_parameters_bind_from_a_json_object() {
    let (engine, dir) = open_with_user("named");
    let json = unsafe {
        hk_hql_execute(
            engine,
            cs("SELECT name FROM users WHERE age = $age").as_ptr(),
            cs("{\"age\":30}").as_ptr(),
        )
    };
    let rows = read_cstr(json);
    assert!(rows.contains("alice"), "the filter matched: {rows}");

    // A parameter that does not match answers no rows.
    let json = unsafe {
        hk_hql_execute(
            engine,
            cs("SELECT name FROM users WHERE age = $age").as_ptr(),
            cs("{\"age\":99}").as_ptr(),
        )
    };
    assert_eq!(read_cstr(json), "[]", "the filter matched nothing");

    unsafe { hk_engine_free(engine) };
    std::fs::remove_dir_all(&dir).ok();
}

/// The positional parameters bind from a JSON array.
#[test]
fn the_positional_parameters_bind_from_a_json_array() {
    let (engine, dir) = open_with_user("positional");
    let json = unsafe {
        hk_hql_execute(
            engine,
            cs("SELECT name FROM users WHERE age = $1").as_ptr(),
            cs("[30]").as_ptr(),
        )
    };
    let rows = read_cstr(json);
    assert!(rows.contains("alice"), "the filter matched: {rows}");

    unsafe { hk_engine_free(engine) };
    std::fs::remove_dir_all(&dir).ok();
}

/// The session holds the transaction across the calls - the commit applies
/// the writes.
#[test]
fn the_session_commits_its_writes() {
    let (engine, dir) = open_with_user("commit");
    let session = unsafe { hk_hql_begin(engine) };
    assert!(!session.is_null(), "session begin");

    let json = unsafe {
        hk_hql_execute_in(
            session,
            cs("BEGIN; INSERT INTO users ID 'u2' VALUES {name: 'bob', age: 25}").as_ptr(),
            std::ptr::null(),
        )
    };
    assert!(!json.is_null(), "the insert ran: {}", last_error());
    read_cstr(json);

    // Before the commit the write is still buffered.
    let doc = unsafe { hk_engine_get(engine, cs("users").as_ptr(), cs("u2").as_ptr()) };
    assert!(doc.is_null(), "the buffered write is not in the engine yet");
    unsafe { hk_doc_free(doc) };

    assert_eq!(unsafe { hk_hql_commit(session) }, 0, "the commit");
    let doc = unsafe { hk_engine_get(engine, cs("users").as_ptr(), cs("u2").as_ptr()) };
    assert!(!doc.is_null(), "the write landed");
    unsafe { hk_doc_free(doc) };

    unsafe { hk_hql_free(session) };
    unsafe { hk_engine_free(engine) };
    std::fs::remove_dir_all(&dir).ok();
}

/// The rollback drops the writes - they never reach the engine.
#[test]
fn the_session_rollback_drops_the_writes() {
    let (engine, dir) = open_with_user("rollback");
    let session = unsafe { hk_hql_begin(engine) };
    let json = unsafe {
        hk_hql_execute_in(
            session,
            cs("BEGIN; INSERT INTO users ID 'u2' VALUES {name: 'bob', age: 25}").as_ptr(),
            std::ptr::null(),
        )
    };
    assert!(!json.is_null(), "the insert ran: {}", last_error());
    read_cstr(json);

    assert_eq!(unsafe { hk_hql_rollback(session) }, 0, "the rollback");
    let doc = unsafe { hk_engine_get(engine, cs("users").as_ptr(), cs("u2").as_ptr()) };
    assert!(doc.is_null(), "the rolled-back write never landed");
    unsafe { hk_doc_free(doc) };

    unsafe { hk_hql_free(session) };
    unsafe { hk_engine_free(engine) };
    std::fs::remove_dir_all(&dir).ok();
}

/// The error classes are distinguishable - the parse, the plan and the
/// runtime class (the study's §10 error taxonomy, typed for the SDKs).
#[test]
fn the_error_classes_are_distinguishable() {
    let (engine, dir) = open_with_user("errors");

    // The parse class.
    let json = unsafe { hk_hql_execute(engine, cs("SELECT FROM users").as_ptr(), std::ptr::null()) };
    assert!(json.is_null(), "the broken script must fail");
    assert_eq!(unsafe { hk_hql_error_kind() }, 1, "the parse class");
    assert!(
        last_error().starts_with("parse:"),
        "the message names the class: {}",
        last_error()
    );

    // The plan class - a mutation on the point-read path.
    let json = unsafe {
        hk_hql_execute(
            engine,
            cs("INSERT INTO users/u1 ID 'x' VALUES {name: 'x'}").as_ptr(),
            std::ptr::null(),
        )
    };
    assert!(json.is_null(), "the refused mutation must fail");
    assert_eq!(unsafe { hk_hql_error_kind() }, 2, "the plan class");
    assert!(
        last_error().starts_with("plan:"),
        "the message names the class: {}",
        last_error()
    );

    // The runtime class - the engine failed (the arithmetic over a string
    // is a runtime error, never a silent zero).
    let json = unsafe {
        hk_hql_execute(
            engine,
            cs("SELECT name * 2 AS doubled FROM users").as_ptr(),
            std::ptr::null(),
        )
    };
    assert!(json.is_null(), "the broken arithmetic must fail");
    assert_eq!(unsafe { hk_hql_error_kind() }, 3, "the runtime class");
    assert!(
        last_error().starts_with("runtime:"),
        "the message names the class: {}",
        last_error()
    );

    unsafe { hk_engine_free(engine) };
    std::fs::remove_dir_all(&dir).ok();
}

/// The commit without a begin is refused - and the class says so.
#[test]
fn the_commit_without_a_begin_is_refused() {
    let (engine, dir) = open_with_user("nobegin");
    let session = unsafe { hk_hql_begin(engine) };
    assert_eq!(unsafe { hk_hql_commit(session) }, -1, "the commit");
    assert_eq!(unsafe { hk_hql_error_kind() }, 2, "the plan class");

    unsafe { hk_hql_free(session) };
    unsafe { hk_engine_free(engine) };
    std::fs::remove_dir_all(&dir).ok();
}

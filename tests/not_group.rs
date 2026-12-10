//! #503: the logical NOT - a negated filter group.
//!
//! The negation is **three-valued**:
//!
//! | inside a not group | the field is present | the field is absent |
//! |---|---|---|
//! | a **value** predicate (`Eq`, `Gt`, ...) | TRUE / FALSE | **UNKNOWN** |
//! | a **presence** predicate (`Exists`, `IsNull`, `IsNotNull`) | TRUE / FALSE | **FALSE** |
//!
//! The group holds per its own logic (`And` / `Or`) and is then negated:
//! **the row matches iff every not group is FALSE** - a group that holds
//! rejects the row, and so does a group that is UNKNOWN.
//!
//! So `NOT (field = 7)` does **not** match a row without the field (the
//! unified-match rule survives the negation), while `NOT EXISTS` **does**
//! match the rows without the field (asking for absence is the operator's
//! purpose).

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::query::filter::{Filter, Operator};
use hakodb::query::query::Query;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-not-group-{}-{}-{}",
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
/// | doc | `a` | `n`         | `s`      | `profile`            |
/// |-----|-----|-------------|----------|----------------------|
/// | d0  | 1   | `Null`      | `"x"`    | `{city:"NY"}`        |
/// | d1  | 2   | -           | `"y"`    | `{city:"LA"}`        |
/// | d2  | 3   | `7`         | -        | `{city:Null}`        |
/// | d3  | 4   | -           | -        | `{}`                 |
fn open(path: &std::path::Path) -> Hako {
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(path, cfg).expect("open");
    let mut batch = Vec::new();

    let mut d0 = HakoDoc::default();
    d0.insert("a", Value::Int(1));
    d0.insert("n", Value::Null);
    d0.insert("s", Value::String("x".into()));
    d0.insert("profile", Value::Map(vec![("city".into(), Value::String("NY".into()))]));
    batch.push(BatchMutation::Put { collection: "recs".into(), doc_id: "d0".into(), doc: d0 });

    let mut d1 = HakoDoc::default();
    d1.insert("a", Value::Int(2));
    d1.insert("s", Value::String("y".into()));
    d1.insert("profile", Value::Map(vec![("city".into(), Value::String("LA".into()))]));
    batch.push(BatchMutation::Put { collection: "recs".into(), doc_id: "d1".into(), doc: d1 });

    let mut d2 = HakoDoc::default();
    d2.insert("a", Value::Int(3));
    d2.insert("n", Value::Int(7));
    d2.insert("profile", Value::Map(vec![("city".into(), Value::Null)]));
    batch.push(BatchMutation::Put { collection: "recs".into(), doc_id: "d2".into(), doc: d2 });

    let mut d3 = HakoDoc::default();
    d3.insert("a", Value::Int(4));
    d3.insert("profile", Value::Map(vec![]));
    batch.push(BatchMutation::Put { collection: "recs".into(), doc_id: "d3".into(), doc: d3 });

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
    db.query_projected(q.clone(), &["a".to_string()])
        .expect("projected")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

/// Every lane must answer the same row set (and the same order), and the
/// row set must be the one the table says.
#[track_caller]
fn check(db: &Hako, q: &Query, expected: &[&str]) {
    let decoded = ids(db, q);
    assert_eq!(projected_ids(db, q), decoded, "projected lane");

    let mut got = decoded.clone();
    got.sort();
    let mut want: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
    want.sort();
    assert_eq!(got, want, "row set");
}

fn filter(field: &str, op: Operator, value: Value) -> Filter {
    Filter { field: field.into(), op, value }
}

/// The value predicate over an absent field is UNKNOWN: the row is
/// rejected, the same way a plain `Eq` rejects a missing field.
#[test]
fn not_eq_rejects_the_matching_row_and_the_absent_field() {
    let d = dir("not_eq");
    let db = open(&d);
    let q = Query::new("recs").where_not(vec![filter(
        "s",
        Operator::Eq,
        Value::String("x".into()),
    )]);
    // d0 holds the group (s = "x") -> rejected.
    // d1's group is FALSE (s = "y") -> matches.
    // d2/d3 do not carry `s` -> UNKNOWN -> rejected.
    check(&db, &q, &["d1"]);
}

/// The presence predicates are decided on an absent field: `NOT EXISTS`
/// matches the rows **without** the field.
#[test]
fn not_exists_matches_the_rows_without_the_field() {
    let d = dir("not_exists");
    let db = open(&d);
    let q = Query::new("recs").where_not(vec![filter("s", Operator::Exists, Value::Null)]);
    // d0/d1 carry `s` -> the group holds -> rejected.
    // d2/d3 do not -> decided FALSE -> match.
    check(&db, &q, &["d2", "d3"]);
}

/// The null predicates decide on the value, not on the presence.
#[test]
fn not_is_null_decides_on_the_value() {
    let d = dir("not_is_null");
    let db = open(&d);
    // NOT (n IS NULL): d0 holds (n is Null) -> rejected; d2 (n = 7) -> FALSE
    // -> match; d1/d3 do not carry `n` -> decided FALSE -> match.
    let q = Query::new("recs").where_not(vec![filter("n", Operator::IsNull, Value::Null)]);
    check(&db, &q, &["d1", "d2", "d3"]);

    // NOT (n IS NOT NULL): d0 (Null) -> FALSE -> match; d2 (7) -> TRUE ->
    // rejected; d1/d3 (absent) -> decided FALSE -> match.
    let q = Query::new("recs").where_not(vec![filter("n", Operator::IsNotNull, Value::Null)]);
    check(&db, &q, &["d0", "d1", "d3"]);
}

/// The group's own logic decides how its members combine.
#[test]
fn the_group_logic_decides_how_the_members_combine() {
    let d = dir("logic");
    let db = open(&d);
    let a_eq_1 = filter("a", Operator::Eq, Value::Int(1));
    let s_eq_x = filter("s", Operator::Eq, Value::String("x".into()));

    // NOT (a = 1 AND s = "x"): only d0 holds the group -> d0 is rejected,
    // every other row's group is FALSE (one FALSE decides an AND) -> match.
    let q = Query::new("recs").where_not(vec![a_eq_1.clone(), s_eq_x.clone()]);
    check(&db, &q, &["d1", "d2", "d3"]);

    // NOT (a = 1 OR s = "x"): d0 holds the group; d1's group is FALSE;
    // d2/d3 are UNKNOWN (s is absent) -> rejected.
    let q = Query::new("recs").where_not_any(vec![a_eq_1, s_eq_x]);
    check(&db, &q, &["d1"]);
}

/// The not group is independent of the AND filters: a row must satisfy
/// both.
#[test]
fn the_not_group_combines_with_the_other_predicates() {
    let d = dir("combined");
    let db = open(&d);
    let q = Query::new("recs")
        .where_filter("a", Operator::Gte, Value::Int(2))
        .where_not(vec![filter(
            "s",
            Operator::Eq,
            Value::String("x".into()),
        )]);
    // a >= 2: d1, d2, d3. The not group: d1 is FALSE -> matches; d2/d3 are
    // UNKNOWN -> rejected.
    check(&db, &q, &["d1"]);
}

/// The dotted path resolves like the flat field: the terminal decides, an
/// absent path is UNKNOWN for a value predicate.
#[test]
fn the_dotted_path_resolves_inside_the_group() {
    let d = dir("dotted");
    let db = open(&d);
    let q = Query::new("recs").where_not(vec![filter(
        "profile.city",
        Operator::Eq,
        Value::String("NY".into()),
    )]);
    // d0 holds the group (city = "NY") -> rejected; d1 is FALSE -> matches;
    // d2 is a stored null (not equal) -> matches; d3 has no city -> UNKNOWN
    // -> rejected.
    check(&db, &q, &["d1", "d2"]);

    // The presence predicate over the dotted path: a stored null is still
    // present, so only d3 (no city at all) matches.
    let q = Query::new("recs").where_not(vec![filter(
        "profile.city",
        Operator::Exists,
        Value::Null,
    )]);
    check(&db, &q, &["d3"]);
}

/// The **limit** must not cut the scan before the NOT is evaluated: the
/// scan yields candidates, not matches. The first candidate (d0) holds the
/// group, so a scan that truncates at the limit would answer nothing.
#[test]
fn the_limit_does_not_cut_the_scan_before_the_not() {
    let d = dir("limit");
    let db = open(&d);
    let q = Query::new("recs")
        .where_not(vec![filter(
            "s",
            Operator::Eq,
            Value::String("x".into()),
        )])
        .limit(1);
    check(&db, &q, &["d1"]);
}

/// The **TopN** lane (an unsatisfied ORDER BY + LIMIT) must run the NOT
/// matcher: the heap may not keep a row the NOT rejects.
#[test]
fn the_topn_lane_runs_the_not_matcher() {
    let d = dir("topn");
    let db = open(&d);
    let q = Query::new("recs")
        .where_not(vec![filter(
            "s",
            Operator::Eq,
            Value::String("x".into()),
        )])
        .order_by("a", true)
        .limit(1);
    // d1 is the only row whose group is FALSE (d0 holds it, d2/d3 are
    // UNKNOWN) - the heap must not answer d0.
    check(&db, &q, &["d1"]);
}

/// The **aggregation** fast path counts from the index, so it must not run
/// with a NOT group: the count must be the NOT-filtered row count.
#[test]
fn the_aggregation_counts_the_not_filtered_rows() {
    use hakodb::query::query::AggregateOp;
    let d = dir("agg");
    let db = open(&d);
    let q = Query::new("recs")
        .where_not(vec![filter(
            "s",
            Operator::Eq,
            Value::String("x".into()),
        )])
        .aggregate(AggregateOp::Count);
    let res = db.execute_aggregation(q).expect("aggregate");
    assert_eq!(res.get("count"), Some(&1.0), "the count must skip the rejected rows");
}

/// An empty group is refused **loudly**: it would be vacuously true and
/// its negation would match every row.
#[test]
fn the_empty_group_is_refused() {
    let d = dir("empty");
    let db = open(&d);
    let err = db
        .query(Query::new("recs").where_not(vec![]))
        .expect_err("an empty not group must be refused");
    assert!(err.to_string().contains("not group"), "unexpected error: {err}");
    let err = db
        .query(Query::new("recs").where_not_any(vec![]))
        .expect_err("an empty not group must be refused");
    assert!(err.to_string().contains("not group"), "unexpected error: {err}");
    // Every entry point refuses it: the projected and the aggregation paths
    // are separate funnels.
    let err = db
        .query_projected(Query::new("recs").where_not(vec![]), &["a".to_string()])
        .expect_err("an empty not group must be refused");
    assert!(err.to_string().contains("not group"), "unexpected error: {err}");
    let err = db
        .execute_aggregation(Query::new("recs").where_not(vec![]))
        .expect_err("an empty not group must be refused");
    assert!(err.to_string().contains("not group"), "unexpected error: {err}");
}

/// The FFI path: the group rides the JSON filter grammar.
#[test]
fn the_ffi_path_carries_the_group() {
    use hakodb::ffi::{
        hk_engine_await_quiescent, hk_engine_free, hk_engine_insert_json, hk_engine_open,
        hk_last_error, hk_query_execute_ex, hk_query_free, hk_query_new,
        hk_query_where_not_json, hk_string_free,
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
    for (id, json) in [
        ("d0", r#"{"a":1,"s":"x"}"#),
        ("d1", r#"{"a":2}"#),
        ("d2", r#"{"a":3,"s":"y"}"#),
    ] {
        let id = cstr(id);
        let json = cstr(json);
        assert_eq!(hk_engine_insert_json(eng, col.as_ptr(), id.as_ptr(), json.as_ptr()), 0);
    }
    assert!(hk_engine_await_quiescent(eng, 60_000), "never quiescent");

    // NOT (s = "x"): d0 holds the group -> rejected; d1 is UNKNOWN (s is
    // absent) -> rejected; d2 is FALSE -> matches.
    let q = hk_query_new(col.as_ptr());
    let group = cstr(r#"{"logic":"and","filters":[{"field":"s","op":"eq","value":"x"}]}"#);
    assert_eq!(hk_query_where_not_json(q, group.as_ptr()), 0, "{}", last_error());
    let rows = take_string(hk_query_execute_ex(eng, q, std::ptr::null_mut()));
    let parsed: serde_json::Value = serde_json::from_str(&rows).expect("rows are JSON");
    let arr = parsed.as_array().expect("rows are an array");
    assert_eq!(arr.len(), 1, "rows: {rows}");
    assert_eq!(arr[0]["a"], serde_json::json!(3), "rows: {rows}");

    // The OR logic rides the same path.
    hk_query_free(q);
    let q = hk_query_new(col.as_ptr());
    let group = cstr(
        r#"{"logic":"or","filters":[{"field":"a","op":"eq","value":1},{"field":"a","op":"eq","value":3}]}"#,
    );
    assert_eq!(hk_query_where_not_json(q, group.as_ptr()), 0, "{}", last_error());
    let rows = take_string(hk_query_execute_ex(eng, q, std::ptr::null_mut()));
    let parsed: serde_json::Value = serde_json::from_str(&rows).expect("rows are JSON");
    let arr = parsed.as_array().expect("rows are an array");
    assert_eq!(arr.len(), 1, "rows: {rows}");
    assert_eq!(arr[0]["a"], serde_json::json!(2), "rows: {rows}");

    // An empty group is refused at the boundary (and says why).
    let q = hk_query_new(col.as_ptr());
    let group = cstr(r#"{"logic":"and","filters":[]}"#);
    assert_eq!(hk_query_where_not_json(q, group.as_ptr()), -1);
    assert!(last_error().contains("not group"), "last_error: {}", last_error());

    hk_query_free(q);
    hk_engine_free(eng);
    let _ = std::fs::remove_dir_all(&d);
}

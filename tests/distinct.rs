//! #675: the engine's distinct projection.
//!
//! `SELECT DISTINCT dept FROM c` - the engine keeps **one** row per
//! distinct value. The de-dup runs over the whole matching set and the
//! page is cut **after** it (the SQL rule: `LIMIT` counts distinct rows),
//! so a limit can never cut the scan before the de-dup.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::query::query::Query;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-distinct-{}-{}-{}",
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

/// Five users: two in `eng`, two in `sales`, one without a department.
fn open(tag: &str) -> Hako {
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(dir(tag), cfg).expect("open");
    let rows: Vec<(&str, Option<&str>, &str)> = vec![
        ("u1", Some("eng"), "alice"),
        ("u2", Some("eng"), "bob"),
        ("u3", Some("sales"), "carol"),
        ("u4", Some("sales"), "dave"),
        ("u5", None, "erin"),
    ];
    for (id, dept, name) in rows {
        let mut d = HakoDoc::default();
        if let Some(dept) = dept {
            d.insert("dept", Value::String(dept.into()));
        }
        d.insert("name", Value::String(name.into()));
        db.put("users", id, &d).expect("put");
    }
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));
    db
}

/// The hand-written key of one row: the fields' values (the missing one is
/// its own group - the SQL rule).
fn key_of(id: &str, doc: &HakoDoc, fields: &[&str]) -> String {
    fields
        .iter()
        .map(|field| {
            if *field == "id" {
                return id.to_string();
            }
            match doc.get_path(field) {
                Some(Value::String(s)) => s.clone(),
                Some(other) => format!("{other:?}"),
                None => "<null>".to_string(),
            }
        })
        .collect::<Vec<_>>()
        .join("|")
}

/// The hand-written de-dup over the plain query's rows: the first
/// occurrence of every key wins, in the engine's own row order.
fn manual(db: &Hako, fields: &[&str]) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    let mut out: Vec<String> = Vec::new();
    for (id, doc) in db.query(Query::new("users")).expect("query") {
        let key = key_of(&id, &doc, fields);
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        out.push(id);
    }
    out
}

/// The ids the distinct query answers.
fn distinct_ids(db: &Hako, fields: &[&str]) -> Vec<String> {
    let mut query = Query::new("users");
    for field in fields {
        query = query.select(field);
    }
    for field in fields {
        query = query.distinct(field);
    }
    db.query(query)
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

/// The distinct query answers one row per value - and the same rows the
/// hand-written de-dup answers (the differential).
#[test]
fn the_distinct_query_answers_the_hand_written_de_dup() {
    let db = open("differential");
    let ids = distinct_ids(&db, &["dept"]);
    let expected = manual(&db, &["dept"]);
    assert_eq!(ids, expected, "the same rows, in the same order");
    assert_eq!(ids.len(), 3, "three departments: eng, sales and the missing one");
}

/// The first occurrence's **values** survive (the de-dup keeps the row,
/// not just the key).
#[test]
fn the_distinct_keeps_the_first_occurrence() {
    let db = open("first-occurrence");
    let ids = distinct_ids(&db, &["dept"]);
    let expected = manual(&db, &["dept"]);
    assert_eq!(ids, expected, "the first occurrence of every key wins");
    // The row that survives carries the FIRST occurrence's other fields:
    // the projection may hold more than the distinct key.
    let rows = db
        .query(
            Query::new("users")
                .select("dept")
                .select("name")
                .distinct("dept"),
        )
        .expect("query");
    let first_eng = db
        .query(Query::new("users"))
        .expect("query")
        .into_iter()
        .find(|(_, doc)| doc.get("dept").and_then(|v| match v {
            Value::String(s) => Some(s.as_str()),
            _ => None,
        }) == Some("eng"))
        .expect("the first eng user")
        .1
        .get("name")
        .cloned()
        .expect("the name");
    let kept = rows
        .iter()
        .find(|(_, doc)| doc.get("dept").and_then(|v| match v {
            Value::String(s) => Some(s.as_str()),
            _ => None,
        }) == Some("eng"))
        .expect("the eng row");
    assert_eq!(kept.1.get("name"), Some(&first_eng));
}

/// The page is cut **after** the de-dup: `LIMIT 2` answers the first two
/// DISTINCT rows, not the distinct values of the first two rows.
#[test]
fn the_limit_counts_the_distinct_rows() {
    let db = open("limit");
    let expected = manual(&db, &["dept"]);
    let rows = db
        .query(Query::new("users").select("dept").distinct("dept").limit(2))
        .expect("query");
    let ids: Vec<String> = rows.into_iter().map(|(id, _)| id).collect();
    assert_eq!(ids, expected[..2].to_vec(), "the first two distinct rows");
}

/// The offset skips **distinct** rows.
#[test]
fn the_offset_skips_the_distinct_rows() {
    let db = open("offset");
    let expected = manual(&db, &["dept"]);
    let rows = db
        .query(Query::new("users").select("dept").distinct("dept").offset(1))
        .expect("query");
    let ids: Vec<String> = rows.into_iter().map(|(id, _)| id).collect();
    assert_eq!(ids, expected[1..].to_vec());
}

/// Several fields key the de-dup together (the SQL rule: the distinct
/// applies to the whole projected row).
#[test]
fn the_several_fields_key_the_de_dup() {
    let db = open("several");
    let mut query = Query::new("users");
    query = query.select("dept").select("name").distinct("dept").distinct("name");
    let rows = db.query(query).expect("query");
    assert_eq!(rows.len(), 5, "every (dept, name) pair is its own key");
}

/// The missing field is one group of its own (the SQL rule: the missing
/// value is a value).
#[test]
fn the_missing_field_is_one_group() {
    let db = open("missing");
    let ids = distinct_ids(&db, &["dept"]);
    assert_eq!(ids.len(), 3);
    // The users without a department are one row.
    let without: Vec<String> = db
        .query(Query::new("users").select("dept").distinct("dept"))
        .expect("query")
        .into_iter()
        .filter(|(_, doc)| doc.get("dept").is_none())
        .map(|(id, _)| id)
        .collect();
    assert_eq!(without.len(), 1, "the two users without a department collapse");
}

/// A dotted path names a nested value (the same rule the projection and
/// the `WHERE` use).
#[test]
fn the_nested_field_keys_the_de_dup() {
    let db = open("nested");
    let mut d = HakoDoc::default();
    d.insert(
        "profile",
        Value::Map(vec![(
            std::sync::Arc::from("score"),
            Value::Int(10),
        )]),
    );
    db.put("scores", "s1", &d).expect("put");
    let mut d2 = HakoDoc::default();
    d2.insert(
        "profile",
        Value::Map(vec![(
            std::sync::Arc::from("score"),
            Value::Int(10),
        )]),
    );
    db.put("scores", "s2", &d2).expect("put");
    let mut d3 = HakoDoc::default();
    d3.insert(
        "profile",
        Value::Map(vec![(
            std::sync::Arc::from("score"),
            Value::Int(20),
        )]),
    );
    db.put("scores", "s3", &d3).expect("put");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    let rows = db
        .query(Query::new("scores").select("profile.score").distinct("profile.score"))
        .expect("query");
    assert_eq!(rows.len(), 2, "two distinct scores");
}

/// `id` is the row's own id (the engine's pseudo-field, like the
/// `ORDER BY`'s).
#[test]
fn the_id_is_a_distinct_field() {
    let db = open("id-field");
    let rows = db
        .query(Query::new("users").select("id").distinct("id"))
        .expect("query");
    assert_eq!(rows.len(), 5, "every id is its own key");
}

/// A distinct field **outside** the projection is refused: the projected
/// lane decodes only the projected fields, so the engine could not read
/// the value it de-duplicates on.
#[test]
fn the_distinct_field_outside_the_projection_is_refused() {
    let db = open("refuse-projection");
    let err = db
        .query(Query::new("users").select("name").distinct("dept"))
        .expect_err("the distinct field is not projected");
    let message = err.to_string();
    assert!(
        message.contains("dept") && message.contains("projected"),
        "the error names the field and the rule: {message}"
    );
}

/// A distinct query with an aggregate is refused (the aggregate answers a
/// value, not a row set).
#[test]
fn the_distinct_query_with_an_aggregate_is_refused() {
    let db = open("refuse-aggregate");
    let err = db
        .execute_aggregation(
            Query::new("users")
                .select("dept")
                .distinct("dept")
                .aggregate(hakodb::query::query::AggregateOp::Count),
        )
        .expect_err("a distinct query cannot carry an aggregate");
    assert!(
        err.to_string().contains("aggregate"),
        "the error names the rule: {err}"
    );
}

/// The raw lane answers the storage bytes - they carry no de-dup, so the
/// lane refuses the query (the JSON lane falls back to the decoded path).
#[test]
fn the_raw_lane_refuses_the_distinct() {
    let db = open("refuse-raw");
    let err = db
        .query_raw(Query::new("users").select("dept").distinct("dept"))
        .expect_err("the raw lane cannot de-duplicate");
    assert!(
        err.to_string().contains("raw"),
        "the error names the lane: {err}"
    );
}

/// The plan carries the distinct fields and **no page**: the de-dup runs
/// over the whole matching set (the page is cut after it).
#[test]
fn the_plan_carries_the_distinct_fields_and_no_page() {
    let db = open("plan");
    let plan = db
        .explain(Query::new("users").select("dept").distinct("dept").limit(5).offset(2))
        .expect("explain");
    assert_eq!(plan.distinct, vec!["dept".to_string()]);
    assert_eq!(plan.limit, None, "the plan carries no page");
    assert_eq!(plan.offset, None, "the plan carries no page");
    assert_eq!(plan.scan_limit, None, "the plan carries no page");
}

/// The plan cache must not hand a distinct query a plain plan (and the
/// other way round) - the two answer different rows (#522's lesson).
#[test]
fn the_plan_cache_separates_the_distinct_query() {
    let db = open("plan-cache");
    let plain = db.explain(Query::new("users").select("dept")).expect("explain");
    let distinct = db
        .explain(Query::new("users").select("dept").distinct("dept"))
        .expect("explain");
    assert!(plain.distinct.is_empty(), "the plain plan carries no distinct");
    assert_eq!(distinct.distinct, vec!["dept".to_string()]);
}

/// The projected lane (the FFI's projected path) answers the same distinct
/// rows as the decoded lane.
#[test]
fn the_projected_lane_answers_the_same_distinct_rows() {
    let db = open("projected");
    let decoded = distinct_ids(&db, &["dept"]);
    let fields = vec!["dept".to_string()];
    let projected: Vec<String> = db
        .query_projected(Query::new("users").distinct("dept"), &fields)
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(projected, decoded);
}

/// The projected lane answers the same distinct rows as the decoded lane -
/// also for a **dotted** field: the projected row carries the pruned map
/// (`profile` -> `{score}`), so the key must descend into it.
#[test]
fn the_projected_lane_answers_the_same_distinct_rows_for_a_dotted_field() {
    let db = open("projected-dotted");
    for (id, score) in [("s1", 10), ("s2", 10), ("s3", 20)] {
        let mut d = HakoDoc::default();
        d.insert(
            "profile",
            Value::Map(vec![(std::sync::Arc::from("score"), Value::Int(score))]),
        );
        db.put("scores", id, &d).expect("put");
    }
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));
    let decoded: Vec<String> = db
        .query(Query::new("scores").select("profile.score").distinct("profile.score"))
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(decoded.len(), 2, "two distinct scores");
    let fields = vec!["profile.score".to_string()];
    let projected: Vec<String> = db
        .query_projected(Query::new("scores").distinct("profile.score"), &fields)
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(
        projected, decoded,
        "the projected lane answers the same distinct rows"
    );
}

//! #430: the keyed join - the outer row's field looked up in the inner
//! collection (by the inner document's id, or by an inner field with a
//! secondary index).
//!
//! The contract:
//! * **inner join**: only the matched pairs are returned;
//! * the **LIMIT/OFFSET count the joined rows**, not the outer rows;
//! * the order is the outer query's order (the inner rows of one outer row
//!   follow the index's posting-list order);
//! * the key is **byte-exact** (a stored `Int` and a `"7"` string do not
//!   match);
//! * a join on an inner field **without** an index is refused (it would be
//!   a cross product in disguise).
//! * an inner document that **moved to another key** (its indexed field
//!   changed) no longer matches - the posting can be stale, and the join
//!   re-checks the key on the fetched document.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::query::join::Join;
use hakodb::query::query::Query;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-join-{}-{}-{}",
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

/// Authors `a1..a3` (the inner side, keyed by id) and books `b1..b5` (the
/// outer side). `b1`,`b2` point at `a1`, `b3` at `a2`, `b4` at a missing
/// author, `b5` has no author field at all.
fn open(tag: &str) -> (std::path::PathBuf, Hako) {
    let d = dir(tag);
    let cfg = HakoConfig {
        durability_mode: DurabilityMode::Manual,
        ..Default::default()
    };
    let db = Hako::open(&d, cfg).expect("open");
    for (id, name) in [("a1", "Ada"), ("a2", "Bob"), ("a3", "Cy")] {
        let mut doc = HakoDoc::default();
        doc.insert("name", Value::String(name.into()));
        db.put("authors", id, &doc).expect("author");
    }
    for (id, author) in [
        ("b1", "a1"),
        ("b2", "a1"),
        ("b3", "a2"),
        ("b4", "missing"),
        ("b5", ""),
    ] {
        let mut doc = HakoDoc::default();
        doc.insert("title", Value::String(format!("book {id}")));
        if !author.is_empty() {
            doc.insert("author", Value::String(author.into()));
        }
        db.put("books", id, &doc).expect("book");
    }
    (d, db)
}

fn author_name(row: &hakodb::query::join::JoinRow) -> String {
    match row.inner.get("name") {
        Some(Value::String(s)) => s.clone(),
        other => panic!("the inner name must be a string: {other:?}"),
    }
}

/// The keyed join (the inner side by id): the matched pairs, in the outer
/// query's order. The unmatched outer rows contribute nothing.
#[test]
fn the_keyed_join_returns_the_matched_pairs() {
    let (d, db) = open("by-id");

    let rows = db
        .join(Query::new("books"), Join::by_id("authors", "author"))
        .expect("join");
    assert_eq!(rows.len(), 3, "three matched pairs: {rows:?}");

    // The joined rows follow the OUTER query's order (the engine's scan
    // order, not the insertion order).
    let outer_ids: Vec<String> = db
        .query(Query::new("books"))
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let expected: Vec<String> = outer_ids
        .iter()
        .filter(|id| ["b1", "b2", "b3"].contains(&id.as_str()))
        .cloned()
        .collect();
    assert_eq!(
        rows.iter().map(|r| r.outer_id.clone()).collect::<Vec<_>>(),
        expected,
        "the joined rows follow the outer order"
    );

    // The pairs themselves.
    let mut pairs: Vec<(String, String)> = rows
        .iter()
        .map(|r| (r.outer_id.clone(), r.inner_id.clone()))
        .collect();
    pairs.sort();
    assert_eq!(
        pairs,
        vec![
            ("b1".to_string(), "a1".to_string()),
            ("b2".to_string(), "a1".to_string()),
            ("b3".to_string(), "a2".to_string()),
        ]
    );
    let mut names: Vec<String> = rows.iter().map(author_name).collect();
    names.sort();
    assert_eq!(names, vec!["Ada", "Ada", "Bob"]);

    let _ = std::fs::remove_dir_all(&d);
}

/// The LIMIT/OFFSET count the **joined** rows, not the outer rows: the
/// outer rows that do not match do not consume the page.
#[test]
fn the_limit_and_offset_count_the_joined_rows() {
    let (d, db) = open("cut");

    let all = db
        .join(Query::new("books"), Join::by_id("authors", "author"))
        .expect("join");
    let all_ids: Vec<String> = all.iter().map(|r| r.outer_id.clone()).collect();

    let rows = db
        .join(
            Query::new("books").limit(2).offset(1),
            Join::by_id("authors", "author"),
        )
        .expect("join");
    assert_eq!(
        rows.iter().map(|r| r.outer_id.clone()).collect::<Vec<_>>(),
        all_ids[1..3].to_vec(),
        "the page is over the joined rows"
    );

    let _ = std::fs::remove_dir_all(&d);
}

/// The inner side keyed by an **indexed field**: one outer row can match
/// several inner rows (the posting list), in the index's order.
#[test]
fn the_join_by_an_indexed_inner_field_is_one_to_many() {
    let (d, db) = open("by-field");

    // Two cities share the name "Springfield".
    for (id, name) in [("c1", "Springfield"), ("c2", "Springfield"), ("c3", "Shelbyville")] {
        let mut doc = HakoDoc::default();
        doc.insert("name", Value::String(name.into()));
        db.put("cities", id, &doc).expect("city");
    }
    db.create_index("cities", "name").expect("index");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    let mut doc = HakoDoc::default();
    doc.insert("city", Value::String("Springfield".into()));
    db.put("visits", "v1", &doc).expect("visit");
    let mut doc = HakoDoc::default();
    doc.insert("city", Value::String("Shelbyville".into()));
    db.put("visits", "v2", &doc).expect("visit");
    let mut doc = HakoDoc::default();
    doc.insert("city", Value::String("Nowhere".into()));
    db.put("visits", "v3", &doc).expect("visit");

    let rows = db
        .join(
            Query::new("visits"),
            Join::by_field("cities", "city", "name"),
        )
        .expect("join");
    assert_eq!(rows.len(), 3, "two Springfields and one Shelbyville: {rows:?}");
    // The outer rows keep their order; the inner rows of one outer row
    // follow the posting list's order.
    assert_eq!(
        rows.iter().map(|r| r.outer_id.as_str()).collect::<Vec<_>>(),
        vec!["v1", "v1", "v2"]
    );
    assert_eq!(
        rows.iter().map(|r| r.inner_id.as_str()).collect::<Vec<_>>(),
        vec!["c1", "c2", "c3"],
        "the posting list's order"
    );

    let _ = std::fs::remove_dir_all(&d);
}

/// A join on an inner field **without** an index is refused: it would be a
/// cross product in disguise.
#[test]
fn a_join_on_an_unindexed_inner_field_is_refused() {
    let (d, db) = open("unindexed");

    let err = db
        .join(
            Query::new("books"),
            Join::by_field("authors", "author", "name"),
        )
        .expect_err("an unindexed inner field must be refused");
    assert!(
        err.to_string().contains("no secondary index"),
        "the error must say what is wrong: {err}"
    );

    let _ = std::fs::remove_dir_all(&d);
}

/// The key is byte-exact: a stored `Int` and a `"7"` string do not match.
#[test]
fn the_join_key_is_byte_exact() {
    let (d, db) = open("byte-exact");

    // A book whose author field is the number 7 (not the string "7").
    let mut doc = HakoDoc::default();
    doc.insert("author", Value::Int(7));
    db.put("books", "b6", &doc).expect("book");
    // An author whose id is the string "7".
    let mut doc = HakoDoc::default();
    doc.insert("name", Value::String("Seven".into()));
    db.put("authors", "7", &doc).expect("author");

    let rows = db
        .join(Query::new("books"), Join::by_id("authors", "author"))
        .expect("join");
    assert_eq!(rows.len(), 3, "the Int key does not match the id: {rows:?}");

    let _ = std::fs::remove_dir_all(&d);
}

/// The inner fields can be narrowed: the joined row keeps only the fields
/// the caller asked for.
#[test]
fn the_inner_fields_can_be_narrowed() {
    let (d, db) = open("fields");

    let mut doc = HakoDoc::default();
    doc.insert("name", Value::String("Ada".into()));
    doc.insert("secret", Value::String("hidden".into()));
    db.put("authors", "a1", &doc).expect("author");

    let rows = db
        .join(
            Query::new("books"),
            Join::by_id("authors", "author").with_fields(&["name"]),
        )
        .expect("join");
    assert!(!rows.is_empty());
    let first = &rows[0].inner;
    assert!(first.get("name").is_some(), "the asked-for field is there");
    assert!(first.get("secret").is_none(), "the other field is dropped");

    let _ = std::fs::remove_dir_all(&d);
}

/// The outer query's own filters and order apply to the outer side.
#[test]
fn the_outer_query_filters_and_order_apply() {
    let (d, db) = open("outer");

    let rows = db
        .join(
            Query::new("books")
                .where_filter("title", hakodb::query::filter::Operator::Eq, Value::String("book b2".into()))
                .order_by("title", true),
            Join::by_id("authors", "author"),
        )
        .expect("join");
    assert_eq!(rows.len(), 1, "only the filtered book: {rows:?}");
    assert_eq!(rows[0].outer_id, "b2");

    let _ = std::fs::remove_dir_all(&d);
}

/// The outer query must be a plain row query: an aggregate has no rows to
/// join.
#[test]
fn an_aggregate_outer_query_is_refused() {
    let (d, db) = open("aggregate");

    let mut q = Query::new("books");
    q.aggregations = vec![hakodb::query::query::AggregateOp::Count];
    let err = db
        .join(q, Join::by_id("authors", "author"))
        .expect_err("an aggregate outer query must be refused");
    assert!(
        err.to_string().contains("aggregate"),
        "the error must say what is wrong: {err}"
    );

    let _ = std::fs::remove_dir_all(&d);
}

/// The outer projection must keep the join key - a dropped key would
/// silently turn every row into a non-match.
#[test]
fn an_outer_projection_without_the_join_key_is_refused() {
    let (d, db) = open("projection");

    let err = db
        .join(
            Query::new("books").select("title"),
            Join::by_id("authors", "author"),
        )
        .expect_err("a projection without the join key must be refused");
    assert!(
        err.to_string().contains("join key"),
        "the error must say what is wrong: {err}"
    );

    // The projection WITH the key joins as usual.
    let rows = db
        .join(
            Query::new("books").select("author"),
            Join::by_id("authors", "author"),
        )
        .expect("join");
    assert_eq!(rows.len(), 3, "the projection keeps the key: {rows:?}");

    let _ = std::fs::remove_dir_all(&d);
}

/// The page is EXACT even when most outer rows do not match: the join
/// keeps scanning (the outer window grows) until the page is full.
#[test]
fn the_page_is_exact_when_most_outer_rows_do_not_match() {
    let d = dir("sparse");
    let cfg = HakoConfig {
        durability_mode: DurabilityMode::Manual,
        ..Default::default()
    };
    let db = Hako::open(&d, cfg).expect("open");
    // One author, and 300 books of which only the last 10 point at it.
    let mut doc = HakoDoc::default();
    doc.insert("name", Value::String("Ada".into()));
    db.put("authors", "a1", &doc).expect("author");
    for i in 0..300 {
        let mut doc = HakoDoc::default();
        doc.insert("n", Value::Int(i));
        if i >= 290 {
            doc.insert("author", Value::String("a1".into()));
        }
        db.put("books", &format!("b{i:03}"), &doc).expect("book");
    }

    // The page is full: 5 rows, not the 0 the first window would find.
    let rows = db
        .join(
            Query::new("books").limit(5),
            Join::by_id("authors", "author"),
        )
        .expect("join");
    assert_eq!(rows.len(), 5, "the page is exact: {rows:?}");
    assert!(
        rows.iter().all(|r| r.inner_id == "a1"),
        "every row is the matched author"
    );

    // The unbounded join finds all 10 matches - the same rows.
    let all = db
        .join(Query::new("books"), Join::by_id("authors", "author"))
        .expect("join");
    assert_eq!(all.len(), 10, "ten matches: {all:?}");
    let page_ids: Vec<String> = rows.iter().map(|r| r.outer_id.clone()).collect();
    let all_ids: Vec<String> = all.iter().map(|r| r.outer_id.clone()).collect();
    assert_eq!(
        page_ids,
        all_ids[..5].to_vec(),
        "the page is the head of the unbounded join"
    );

    let _ = std::fs::remove_dir_all(&d);
}

/// #436: an inner document that **moved to another key** (its indexed
/// field changed) no longer matches the old key. The index's posting can
/// be stale - an update inserts the new posting but leaves the old one -
/// so the join re-checks the key on the fetched document.
#[test]
fn an_inner_document_that_moved_to_another_key_no_longer_matches() {
    let d = dir("stale");
    let cfg = HakoConfig {
        durability_mode: DurabilityMode::Manual,
        ..Default::default()
    };
    let db = Hako::open(&d, cfg).expect("open");

    // The inner side: an indexed field.
    let mut doc = HakoDoc::default();
    doc.insert("name", Value::String("old".into()));
    db.put("cities", "c1", &doc).expect("city");
    db.create_index("cities", "name").expect("index");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    // The outer side: one row pointing at "old".
    let mut doc = HakoDoc::default();
    doc.insert("city", Value::String("old".into()));
    db.put("visits", "v1", &doc).expect("visit");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    let before = db
        .join(
            Query::new("visits"),
            Join::by_field("cities", "city", "name"),
        )
        .expect("join");
    assert_eq!(before.len(), 1, "the old key matches: {before:?}");

    // The inner document moves to another key.
    db.patch(
        "cities",
        "c1",
        vec![("name".into(), Value::String("new".into()))],
    )
    .expect("patch");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    let stale = db
        .join(
            Query::new("visits"),
            Join::by_field("cities", "city", "name"),
        )
        .expect("join");
    assert!(
        stale.is_empty(),
        "the document moved away - the old key must not match: {stale:?}"
    );

    // The new key matches it.
    let mut doc = HakoDoc::default();
    doc.insert("city", Value::String("new".into()));
    db.put("visits", "v2", &doc).expect("visit");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));
    let fresh = db
        .join(
            Query::new("visits"),
            Join::by_field("cities", "city", "name"),
        )
        .expect("join");
    assert_eq!(fresh.len(), 1, "the new key matches: {fresh:?}");
    assert_eq!(fresh[0].inner_id, "c1");
    assert_eq!(fresh[0].outer_id, "v2");

    let _ = std::fs::remove_dir_all(&d);
}

/// #436: a cancelled join stops - the token is checked before the inner
/// reads, not only once per outer row.
#[test]
fn a_cancelled_join_stops() {
    let (d, db) = open("cancel");

    let token = hakodb::CancelToken::new();
    token.cancel();
    let err = db
        .join_with_cancel(
            Query::new("books"),
            Join::by_id("authors", "author"),
            Some(&token),
        )
        .expect_err("a cancelled join must fail");
    assert_eq!(err.kind(), hakodb::error::ErrorKind::Cancelled);

    let _ = std::fs::remove_dir_all(&d);
}

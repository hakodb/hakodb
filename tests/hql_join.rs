//! #685: the HQL **`JOIN`** command answers the **same rows** as the
//! equivalent Rust API call (`Hako::join`), lowers to the **expected
//! `Query` + `Join`**, and refuses every shape the engine cannot answer -
//! loudly.
//!
//! The discipline is the study's §18: a differential test per statement
//! shape, a plan-parity test per lowering, and a rejection test per refusal.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::hql::{lower, parse, Command, HqlError, HqlParams, HqlRow, Lowered};
use hakodb::query::join::Join;
use hakodb::query::query::Query;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "hako-hql-join-{tag}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn open(dir: &std::path::Path) -> Hako {
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    Hako::open(dir, cfg).expect("open")
}

fn doc(fields: Vec<(&str, Value)>) -> HakoDoc {
    let mut doc = HakoDoc::default();
    for (name, value) in fields {
        doc.insert(name, value);
    }
    doc
}

/// The fixture: two authors, two publishers, three books.
///
/// `b3` points at an author that does not exist - the join is an **inner**
/// join, so it contributes no row.
fn fixture(tag: &str) -> (Hako, std::path::PathBuf) {
    let dir = temp_dir(tag);
    let db = open(&dir);
    for (id, name) in [("a1", "alice"), ("a2", "bob")] {
        db.put_owned(
            "authors",
            id,
            doc(vec![("name", Value::String(name.into()))]),
        )
        .expect("put");
    }
    for (id, name, code) in [("p1", "Acme", "AC"), ("p2", "Beta", "BT")] {
        db.put_owned(
            "publishers",
            id,
            doc(vec![
                ("name", Value::String(name.into())),
                ("code", Value::String(code.into())),
            ]),
        )
        .expect("put");
    }
    for (id, title, author, publisher) in [
        ("b1", "Rust", "a1", "AC"),
        ("b2", "Go", "a2", "BT"),
        ("b3", "Orphan", "a3", "AC"),
    ] {
        db.put_owned(
            "books",
            id,
            doc(vec![
                ("title", Value::String(title.into())),
                ("author", Value::String(author.into())),
                ("publisher", Value::String(publisher.into())),
            ]),
        )
        .expect("put");
    }
    (db, dir)
}

/// The lowered statement of a one-statement script.
fn lower_one(script: &str, params: &HqlParams) -> Lowered {
    let statements = parse(script).expect("parse");
    assert_eq!(statements.len(), 1, "the script must hold one statement");
    lower(&statements[0], params).expect("lower")
}

/// The row with the given id.
///
/// The engine's row order is the engine's own (not the insertion order), so
/// the tests look the row up by its id.
fn row<'a>(rows: &'a [HqlRow], id: &str) -> &'a HqlRow {
    rows.iter()
        .find(|row| row.id == id)
        .unwrap_or_else(|| panic!("the row `{id}`"))
}

/// The ids of the rows, sorted - the order is the engine's own.
fn sorted_ids(rows: &[HqlRow]) -> Vec<&str> {
    let mut ids: Vec<&str> = rows.iter().map(|row| row.id.as_str()).collect();
    ids.sort_unstable();
    ids
}

/// The column with the given name.
///
/// The document's fields come in the engine's order (sorted by name), so
/// the tests look the column up by its name.
fn column<'a>(row: &'a HqlRow, name: &str) -> &'a Value {
    row.fields
        .iter()
        .find(|(column, _)| column == name)
        .map(|(_, value)| value)
        .unwrap_or_else(|| panic!("the column `{name}`"))
}

/// The script must fail with a **plan** error carrying the needle.
fn assert_plan_error(db: &Hako, script: &str, needle: &str) {
    match db.hql(script, &HqlParams::new()) {
        Err(HqlError::Plan { message }) => {
            assert!(message.contains(needle), "the message: {message}");
        }
        other => panic!("expected a plan error, got {other:?}"),
    }
}

/// The HQL rows and the engine's joined rows must be the same rows - the
/// same values, in the same order.
fn assert_same_join(hql: &[HqlRow], rust: &[hakodb::query::join::JoinRow]) {
    assert_eq!(hql.len(), rust.len(), "the row count");
    for (row, joined) in hql.iter().zip(rust.iter()) {
        assert_eq!(row.id, joined.outer_id, "the outer document's id");
        // The outer document's fields, then the inner's (the reserved
        // namespace: `_inner_id`, `_inner_<field>`).
        let expected = joined.outer.fields.len() + 1 + joined.inner.fields.len();
        assert_eq!(row.fields.len(), expected, "the row's columns");
        for (index, (name, value)) in joined.outer.fields.iter().enumerate() {
            assert_eq!(
                row.fields[index],
                (name.to_string(), value.clone()),
                "the outer column"
            );
        }
        assert_eq!(
            row.fields[joined.outer.fields.len()],
            ("_inner_id".to_string(), Value::String(joined.inner_id.clone())),
            "the inner document's id"
        );
        for (index, (name, value)) in joined.inner.fields.iter().enumerate() {
            assert_eq!(
                row.fields[joined.outer.fields.len() + 1 + index],
                (format!("_inner_{name}"), value.clone()),
                "the inner column"
            );
        }
    }
}

// ------------------------------------------------------------- the command

#[test]
fn the_join_answers_the_engines_rows() {
    let (db, dir) = fixture("rows");
    let hql = db
        .hql(
            "JOIN books authors ON author = _id",
            &HqlParams::new(),
        )
        .expect("hql");
    // The inner join: `b3` points at an author that does not exist.
    assert_eq!(hql.len(), 2);
    assert_eq!(sorted_ids(&hql), vec!["b1", "b2"]);
    // The differential: the engine's join, on the same data.
    let mut query = Query::new("books");
    let rust = db
        .join(query.clone(), Join::by_id("authors", "author"))
        .expect("join");
    assert_same_join(&hql, &rust);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_join_row_carries_both_sides() {
    let (db, dir) = fixture("shape");
    let hql = db
        .hql("JOIN books authors ON author = _id", &HqlParams::new())
        .expect("hql");
    // The outer document's fields keep their names; the inner's ride in the
    // reserved namespace.
    let book = row(&hql, "b1");
    assert_eq!(column(book, "title"), &Value::String("Rust".into()));
    assert_eq!(column(book, "author"), &Value::String("a1".into()));
    assert_eq!(column(book, "_inner_id"), &Value::String("a1".into()));
    assert_eq!(column(book, "_inner_name"), &Value::String("alice".into()));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_join_by_the_inner_field_shape() {
    let (db, dir) = fixture("byfield");
    // The inner side is keyed by an **indexed** field - the engine refuses
    // a join on an unindexed inner field (it would be a cross product).
    db.create_index("publishers", "code").expect("index");
    let hql = db
        .hql(
            "JOIN books publishers ON publisher = code",
            &HqlParams::new(),
        )
        .expect("hql");
    // Every book carries a publisher - `b3` has no **author**, but its
    // publisher matches.
    assert_eq!(sorted_ids(&hql), vec!["b1", "b2", "b3"]);
    let book = row(&hql, "b1");
    assert_eq!(column(book, "_inner_name"), &Value::String("Acme".into()));
    assert_eq!(column(book, "_inner_code"), &Value::String("AC".into()));
    // The differential: the engine's join, on the same data.
    let mut query = Query::new("books");
    let rust = db
        .join(
            query.clone(),
            Join::by_field("publishers", "publisher", "code"),
        )
        .expect("join");
    assert_same_join(&hql, &rust);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_where_filters_the_outer_rows() {
    let (db, dir) = fixture("where");
    let hql = db
        .hql(
            "JOIN books authors ON author = _id WHERE title = 'Go'",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(hql.len(), 1);
    assert_eq!(hql[0].id, "b2");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_limit_cuts_the_joined_rows() {
    let (db, dir) = fixture("limit");
    let hql = db
        .hql(
            "JOIN books authors ON author = _id ORDER BY title LIMIT 1",
            &HqlParams::new(),
        )
        .expect("hql");
    // The limit counts the **joined** rows, not the outer ones: the title
    // order puts "Go" (b2) first.
    assert_eq!(hql.len(), 1);
    assert_eq!(hql[0].id, "b2");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_order_by_keeps_the_outer_querys_order() {
    let (db, dir) = fixture("order");
    let hql = db
        .hql(
            "JOIN books authors ON author = _id ORDER BY title DESC",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(hql.len(), 2);
    assert_eq!(hql[0].id, "b1");
    assert_eq!(hql[1].id, "b2");
    std::fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------- the plan parity

#[test]
fn the_plan_carries_the_query_and_the_join() {
    let lowered = lower_one(
        "JOIN books authors ON author = _id WHERE title = 'Go' ORDER BY title LIMIT 2 OFFSET 1",
        &HqlParams::new(),
    );
    // The outer query: the filters, the order and the limit/offset ride in
    // it (the engine's join takes them over the joined rows).
    assert_eq!(lowered.query.collection, "books");
    assert_eq!(lowered.query.filters.len(), 1);
    assert_eq!(lowered.query.order_by.len(), 1);
    assert_eq!(lowered.query.order_by[0].field, "title");
    assert_eq!(lowered.query.limit, Some(2));
    assert_eq!(lowered.query.offset, Some(1));
    // The join clause: the inner side and the two keys.
    let Command::Join(plan) = &lowered.command else {
        panic!("the join command");
    };
    assert_eq!(plan.join.collection, "authors");
    assert_eq!(plan.join.on_outer, "author");
    // The by-id shape: the inner field is empty.
    assert_eq!(plan.join.on_inner, "");
}

#[test]
fn the_plan_carries_the_inner_field() {
    let lowered = lower_one(
        "JOIN books publishers ON publisher = code",
        &HqlParams::new(),
    );
    let Command::Join(plan) = &lowered.command else {
        panic!("the join command");
    };
    assert_eq!(plan.join.collection, "publishers");
    assert_eq!(plan.join.on_outer, "publisher");
    assert_eq!(plan.join.on_inner, "code");
}

// -------------------------------------------------------------- the refusals

#[test]
fn a_point_read_side_is_refused() {
    let (db, dir) = fixture("point");
    assert_plan_error(
        &db,
        "JOIN books authors/a1 ON author = _id",
        "must be a collection",
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_dotted_key_is_refused() {
    let (db, dir) = fixture("dotted");
    // The engine reads the outer row's key with a **top-level** fetch, so a
    // dotted path would never match - it is refused, not silently empty.
    assert_plan_error(
        &db,
        "JOIN books authors ON profile.author = _id",
        "the join's outer key must be a top-level field",
    );
    assert_plan_error(
        &db,
        "JOIN books authors ON author = profile.code",
        "the join's inner key must be a top-level field",
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn an_unindexed_inner_field_is_refused() {
    let (db, dir) = fixture("unindexed");
    // The engine refuses it (the join would be a cross product) - the
    // refusal is the engine's, and it is loud.
    match db.hql(
        "JOIN books publishers ON publisher = code",
        &HqlParams::new(),
    ) {
        Err(HqlError::Runtime { message, .. }) => {
            assert!(
                message.contains("no secondary index"),
                "the message: {message}"
            );
        }
        other => panic!("expected a runtime error, got {other:?}"),
    }
    std::fs::remove_dir_all(&dir).ok();
}

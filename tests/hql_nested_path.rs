//! #638: the HQL path model, completed - the unquoted multi-segment `FROM`
//! is the **nested collection path** (the full path), the quoted literal
//! still addresses the legacy derived collection, and the two never alias.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::hql::{lower, parse, HqlError, HqlParams, HqlRow, Lowered};

fn temp_dir(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "hako-hql-nested-{tag}-{}",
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

fn doc(code: &str, rev: i64) -> HakoDoc {
    let mut d = HakoDoc::default();
    d.insert("code", Value::String(code.into()));
    d.insert("rev", Value::Int(rev));
    d
}

/// The fixture: the nested collection of `posts/abc/revisions` (through the
/// **Rust nested API**), plus the legacy derived collection `u1/orders`
/// (through the legacy `put_subdocument`).
fn fixture(tag: &str) -> (Hako, std::path::PathBuf) {
    let dir = temp_dir(tag);
    let db = open(&dir);
    db.put_nested_document("posts", "abc", "revisions", "r1", &doc("X1", 1))
        .expect("put nested");
    db.put_nested_document("posts", "abc", "revisions", "r2", &doc("X2", 2))
        .expect("put nested");
    db.put_nested_document("comments", "abc", "revisions", "r3", &doc("C3", 3))
        .expect("put nested");
    // The legacy derived collection: `{document_id}/{subcollection}` - the
    // parent collection is ignored.
    db.put_subdocument("users", "u1", "orders", "o1", &doc("LEGACY", 9))
        .expect("put legacy");
    (db, dir)
}

fn lower_one(script: &str) -> Lowered {
    let statements = parse(script).expect("parse");
    assert_eq!(statements.len(), 1, "the script must hold one statement");
    lower(&statements[0], &HqlParams::new()).expect("lower")
}

fn column(row: &HqlRow, name: &str) -> Option<Value> {
    row.fields
        .iter()
        .find(|(field, _)| field == name)
        .map(|(_, value)| value.clone())
}

fn ids(rows: Vec<HqlRow>) -> Vec<String> {
    let mut ids: Vec<String> = rows.into_iter().map(|row| row.id).collect();
    ids.sort();
    ids
}

fn error_of(db: &Hako, script: &str) -> HqlError {
    db.hql(script, &HqlParams::new()).expect_err("the script must fail")
}

// ------------------------------------------------------- the nested path

/// The 3+-segment spelling is **not** a parse error any more - it is the
/// nested collection path (the full path).
#[test]
fn the_multi_segment_path_is_not_a_parse_error() {
    let (db, dir) = fixture("parse");
    let lowered = lower_one("SELECT * FROM posts/abc/revisions");
    assert_eq!(lowered.query.collection, "posts/abc/revisions");
    assert!(
        lowered.point_read.is_none(),
        "the 3-segment path is a collection, not a point read"
    );
    // The same name the nested API builds.
    assert_eq!(
        Hako::nested_collection("posts", "abc", "revisions").unwrap(),
        lowered.query.collection
    );
    // And it answers the rows.
    let rows = db
        .hql("SELECT * FROM posts/abc/revisions", &HqlParams::new())
        .expect("hql");
    assert_eq!(ids(rows), vec!["r1".to_string(), "r2".to_string()]);
    std::fs::remove_dir_all(&dir).ok();
}

/// The **differential test**: the HQL statement and the Rust nested API
/// address the same collection and answer the same rows on the same
/// fixture.
#[test]
fn the_statement_and_the_nested_api_answer_the_same_rows() {
    let (db, dir) = fixture("differential");
    let script = "SELECT code, rev FROM posts/abc/revisions ORDER BY rev";
    let hql = db.hql(script, &HqlParams::new()).expect("hql");

    // The engine's own nested query - the same collection, the engine's
    // query.
    let mut engine_rows = db
        .query_nested(
            "posts",
            "abc",
            "revisions",
            hakodb::query::query::Query::new("ignored"),
        )
        .expect("query nested");
    engine_rows.sort_by(|a, b| a.0.cmp(&b.0));

    assert_eq!(hql.len(), engine_rows.len());
    for (row, (id, doc)) in hql.iter().zip(engine_rows.iter()) {
        assert_eq!(row.id, *id);
        assert_eq!(column(row, "code"), doc.get("code").cloned());
        assert_eq!(column(row, "rev"), doc.get("rev").cloned());
    }
    assert_eq!(ids(hql), vec!["r1".to_string(), "r2".to_string()]);
    std::fs::remove_dir_all(&dir).ok();
}

/// The two parents' nested collections are two different collections - the
/// path carries the parent.
#[test]
fn the_two_parents_nested_collections_do_not_alias() {
    let (db, dir) = fixture("parents");
    let posts = db
        .hql("SELECT code FROM posts/abc/revisions", &HqlParams::new())
        .expect("hql");
    let comments = db
        .hql("SELECT code FROM comments/abc/revisions", &HqlParams::new())
        .expect("hql");
    assert_eq!(ids(posts.clone()), vec!["r1".to_string(), "r2".to_string()]);
    assert_eq!(ids(comments), vec!["r3".to_string()]);
    assert_eq!(
        column(&posts[0], "code"),
        Some(Value::String("X1".into())),
        "the posts' collection holds the posts' revisions"
    );
    std::fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------- the quoted literal

/// The **quoted literal** still addresses the legacy derived collection -
/// and it never aliases the full path.
#[test]
fn the_quoted_literal_addresses_the_legacy_collection() {
    let (db, dir) = fixture("quoted");
    let rows = db
        .hql("SELECT code FROM \"u1/orders\"", &HqlParams::new())
        .expect("hql");
    assert_eq!(ids(rows.clone()), vec!["o1".to_string()]);
    assert_eq!(
        column(&rows[0], "code"),
        Some(Value::String("LEGACY".into()))
    );

    // The legacy derived name is **not** the full path: the unquoted
    // 3-segment spelling never means it.
    let lowered = lower_one("SELECT * FROM users/u1/orders");
    assert_eq!(lowered.query.collection, "users/u1/orders");
    assert!(
        lowered.point_read.is_none(),
        "the 3-segment spelling is a collection, not a point read"
    );
    // The unquoted 3-segment spelling answers nothing here (the legacy
    // rows live in `u1/orders`), so the two never alias.
    let rows = db
        .hql("SELECT * FROM users/u1/orders", &HqlParams::new())
        .expect("hql");
    assert!(rows.is_empty(), "the rows: {rows:?}");

    // And the 2-segment spelling is the **point read** (the document
    // `orders` in the collection `users`), never the legacy collection.
    let lowered = lower_one("SELECT * FROM u1/orders");
    assert_eq!(lowered.query.collection, "u1");
    let point_read = lowered.point_read.expect("the point read");
    assert_eq!(point_read.collection, "u1");
    assert_eq!(point_read.doc_id, "orders");
    std::fs::remove_dir_all(&dir).ok();
}

// ------------------------------------------------------------ the refusals

/// The point read's refusals are unchanged - exactly two segments are the
/// point read, and it carries no `WHERE`, no `ORDER BY` and no cursor.
#[test]
fn the_point_read_refusals_are_unchanged() {
    let (db, dir) = fixture("refusals");
    for script in [
        "SELECT * FROM posts/abc WHERE rev = 1",
        "SELECT * FROM posts/abc ORDER BY rev",
    ] {
        let err = error_of(&db, script);
        assert!(
            matches!(err, HqlError::Plan { .. }),
            "the point read must refuse it: {script} -> {err:?}"
        );
    }
    // The 3+-segment spelling is a **collection**, so it carries the
    // `WHERE` and the `ORDER BY` like any collection read.
    let rows = db
        .hql(
            "SELECT code FROM posts/abc/revisions WHERE rev >= 2 ORDER BY rev",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(ids(rows), vec!["r2".to_string()]);
    std::fs::remove_dir_all(&dir).ok();
}

/// A 4-segment path is the nested collection path too - the joined name is
/// the collection's name (the storage's rule: a slash-name is one
/// collection).
#[test]
fn a_four_segment_path_is_the_nested_collection_path() {
    let (db, dir) = fixture("four");
    let lowered = lower_one("SELECT * FROM posts/abc/revisions/extra");
    assert_eq!(lowered.query.collection, "posts/abc/revisions/extra");
    assert!(lowered.point_read.is_none());
    // No such collection - the read answers no rows, it does not fail.
    let rows = db
        .hql("SELECT * FROM posts/abc/revisions/extra", &HqlParams::new())
        .expect("hql");
    assert!(rows.is_empty());
    std::fs::remove_dir_all(&dir).ok();
}

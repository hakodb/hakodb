//! #650: the traverse scan's residual filters must decide a blob-backed
//! value the way the sweep does - by the FILTER's type.
//!
//! The traverse scan applies its residual filters over the **decoded**
//! document: the walk hands the executor the decoded hits, so a
//! blob-backed field arrives **inflated** - a `Value::String` when the
//! bytes are valid UTF-8, a `Value::Binary` otherwise (the blob store is
//! type-erased raw bytes, so the original type is not recoverable).
//!
//! The **sweep** applies the same filter over the **raw** bytes and
//! resolves a blob **per the filter's type** (`blob_compare`): a
//! `Binary` filter compares `Binary(bytes)`, a `String` filter compares
//! `String(text)`.
//!
//! So a `Binary` filter over a blob-backed field whose bytes are valid
//! UTF-8 disagrees: the sweep matches the row, the traverse scan drops
//! it - and a `NotIn` filter goes the other way.
//!
//! Every case below is a **differential**: the traverse scan and the
//! sweep must answer the same rows (the walk's hits are the collection's
//! rows minus the start node).

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::index::traverse::TraverseDir;
use hakodb::query::builder::traverse_filter;
use hakodb::query::filter::{Filter, Operator};
use hakodb::query::query::Query;
use std::path::PathBuf;
use std::time::Duration;

const NODES: usize = 6;
const START: &str = "n00";

/// The blob's bytes: **valid UTF-8** (0x07 is a control character), so
/// the inflate makes a `Value::String` of them - the shape that made the
/// two lanes disagree.
fn blob_bytes() -> Vec<u8> {
    vec![7u8; 1024 * 1024]
}

fn open_db(name: &str) -> (PathBuf, Hako) {
    let dir = std::env::temp_dir().join(format!(
        "hakodb-650-{}-{}",
        name,
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");
    (dir, db)
}

/// The chain n00 -> n01 -> ... -> n05. Every node carries a `payload`
/// (a Binary value) and a `text` (an inline String). The **last** node
/// carries the blob.
fn seed(db: &Hako) {
    db.create_traverse_index("users").expect("traverse index");
    for i in 0..NODES {
        let mut doc = HakoDoc::default();
        if i + 1 < NODES {
            doc.insert(
                "link",
                Value::Reference {
                    collection: "users".into(),
                    doc_id: format!("n{:02}", i + 1),
                },
            );
        }
        let payload = if i == NODES - 1 {
            blob_bytes()
        } else {
            format!("tok{i:06}").into_bytes()
        };
        doc.insert("payload", Value::Binary(payload));
        doc.insert("text", Value::String(format!("txt{i:06}")));
        db.put_owned("users", &format!("n{i:02}"), doc).expect("put");
    }
    // The blob bytes drain on flush/quiesce (Manual durability); the
    // comparisons read the stored bytes, so settle first.
    assert!(db.await_quiescent(Duration::from_secs(60)), "quiescent");
}

fn trav() -> Query {
    let f = traverse_filter("users", START, TraverseDir::Outgoing, None, NODES);
    Query::new("users").where_filter(&f.field, f.op, f.value)
}

fn ids(db: &Hako, q: Query) -> Vec<String> {
    let mut out: Vec<String> = db
        .query(q)
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    out.sort();
    out
}

/// The differential: the traverse scan's answer and the sweep's answer
/// over the same filter must be the same rows - the walk's hits are the
/// collection's rows minus the start node (the walk does not answer the
/// node it starts from).
fn assert_lanes_agree(db: &Hako, filter: &Filter) {
    let mut sweep = ids(
        db,
        Query::new("users").where_filter(&filter.field, filter.op, filter.value.clone()),
    );
    sweep.retain(|id| id != START);
    let walked = ids(
        db,
        trav().where_filter(&filter.field, filter.op, filter.value.clone()),
    );
    assert_eq!(
        walked, sweep,
        "the traverse scan and the sweep must answer the same rows for {:?} {:?}",
        filter.field, filter.op
    );
}

/// The `Binary` filter over the blob-backed field: the sweep matches the
/// row (the filter's type reads the bytes), so the traverse scan must
/// match it too.
#[test]
fn the_binary_filter_answers_the_blob_row() {
    let (dir, db) = open_db("binary-eq");
    seed(&db);

    let filter = Filter {
        field: "payload".into(),
        op: Operator::Eq,
        value: Value::Binary(blob_bytes()),
    };
    assert_lanes_agree(&db, &filter);
    assert_eq!(
        ids(&db, trav().where_filter("payload", Operator::Eq, Value::Binary(blob_bytes()))),
        vec!["n05".to_string()],
        "the blob-backed row must match the Binary filter"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The `NotIn` filter: the blob's bytes ARE the filter's bytes, so the
/// row is **rejected** - the decoded lane's inflated String could not
/// see that, so it kept the row.
#[test]
fn the_not_in_filter_drops_the_blob_row() {
    let (dir, db) = open_db("binary-notin");
    seed(&db);

    let filter = Filter {
        field: "payload".into(),
        op: Operator::NotIn,
        value: Value::Array(vec![Value::Binary(blob_bytes())]),
    };
    assert_lanes_agree(&db, &filter);

    let _ = std::fs::remove_dir_all(&dir);
}

/// The `In` filter: the same shape as the Eq, through the array arm.
#[test]
fn the_in_filter_answers_the_blob_row() {
    let (dir, db) = open_db("binary-in");
    seed(&db);

    let filter = Filter {
        field: "payload".into(),
        op: Operator::In,
        value: Value::Array(vec![Value::Binary(blob_bytes())]),
    };
    assert_lanes_agree(&db, &filter);

    let _ = std::fs::remove_dir_all(&dir);
}

/// The control: an **inline** String field with a Binary filter stays a
/// non-match - the fix must not turn every Binary filter into a match.
#[test]
fn the_inline_string_field_with_a_binary_filter_stays_a_non_match() {
    let (dir, db) = open_db("inline-control");
    seed(&db);

    let filter = Filter {
        field: "text".into(),
        op: Operator::Eq,
        value: Value::Binary(b"txt000001".to_vec()),
    };
    assert_lanes_agree(&db, &filter);
    assert!(
        ids(&db, trav().where_filter("text", Operator::Eq, Value::Binary(b"txt000001".to_vec())))
            .is_empty(),
        "an inline String must not match a Binary filter"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The `String` filter over the blob-backed field: the filter's type is
/// the String, so the bytes are read as text - the two lanes already
/// agree here (the fix must not change it).
#[test]
fn the_string_filter_agrees_with_the_sweep() {
    let (dir, db) = open_db("string-eq");
    seed(&db);

    let filter = Filter {
        field: "payload".into(),
        op: Operator::Eq,
        value: Value::String("tok000001".into()),
    };
    assert_lanes_agree(&db, &filter);

    let _ = std::fs::remove_dir_all(&dir);
}

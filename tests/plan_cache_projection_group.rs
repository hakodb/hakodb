//! #522: the plan-cache key must separate the **projection** from the
//! **GROUP BY fields**.
//!
//! The tail sections used to hash as one flat sequence, so a projected
//! query and a grouped query produced the same key: the second query
//! reused the first query's plan and answered with the first query's
//! **document shape** (fields missing).

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::query::query::Query;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-plan-proj-group-{}-{}-{}",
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

/// One document with the fields `tenant` and `other`.
fn open(tag: &str) -> Hako {
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(dir(tag), cfg).expect("open");
    let mut d = HakoDoc::default();
    d.insert("tenant", Value::String("t1".into()));
    d.insert("other", Value::String("o1".into()));
    db.put("recs", "d1", &d).expect("put");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));
    db
}

/// The field names of every returned document, sorted.
fn fields(db: &Hako, q: &Query) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = db
        .query(q.clone())
        .expect("query")
        .into_iter()
        .map(|(_id, doc)| {
            let mut f: Vec<String> = doc.fields.iter().map(|(k, _)| k.to_string()).collect();
            f.sort();
            f
        })
        .collect();
    out.sort();
    out
}

/// The same, through the API that does **not** apply the query's own
/// projection as a post-pass (`query_arc`) - the shape the FFI/SDK path
/// sees.
fn fields_arc(db: &Hako, q: &Query) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = db
        .query_arc(q.clone())
        .expect("query")
        .into_iter()
        .map(|(_id, doc)| {
            let mut f: Vec<String> = doc.fields.iter().map(|(k, _)| k.to_string()).collect();
            f.sort();
            f
        })
        .collect();
    out.sort();
    out
}

/// The projected query first: the grouped query must not inherit the
/// projection (its document would lose the `other` field).
#[test]
fn the_grouped_query_does_not_inherit_the_projection() {
    let db = open("proj-first");
    let q_proj = Query::new("recs").select("tenant");
    let q_group = Query::new("recs").group_by("tenant");

    assert_eq!(fields(&db, &q_proj), vec![vec!["tenant".to_string()]]);
    // The plan cache lives for a second - the two queries must run
    // back-to-back for the collision to happen.
    assert_eq!(
        fields(&db, &q_group),
        vec![vec!["other".to_string(), "tenant".to_string()]]
    );
}

/// The grouped query first: the projected query must keep its projection
/// (the plan it would inherit carries no projection, so the documents
/// would come back whole).
#[test]
fn the_projected_query_does_not_inherit_the_group_by_shape() {
    let db = open("group-first");
    let q_proj = Query::new("recs").select("tenant");
    let q_group = Query::new("recs").group_by("tenant");

    assert_eq!(
        fields(&db, &q_group),
        vec![vec!["other".to_string(), "tenant".to_string()]]
    );
    assert_eq!(fields_arc(&db, &q_proj), vec![vec!["tenant".to_string()]]);
}

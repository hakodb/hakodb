//! #421: a projected query with a residual filter and an offset must cut
//! over the **matches**, not over the candidates.
//!
//! The projected lane drained the offset from the candidate pointers before
//! the filters ran, so a residual filter made the page start at the
//! (offset)-th *candidate* instead of the (offset)-th *match*. The decoded
//! lane counts the matches - the two lanes must return the same page.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;

const DOCS: usize = 400;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-proj-offset-{}-{}-{}",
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

/// Doc `i` carries `key = "{i:010}"`, `score = i` and `name = "name-{i % 5}"`.
fn open(path: &std::path::Path) -> Hako {
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(path, cfg).expect("open");
    let mut batch = Vec::new();
    for i in 0..DOCS {
        let mut doc = HakoDoc::default();
        doc.insert("key", Value::String(format!("{i:010}")));
        doc.insert("name", Value::String(format!("name-{}", i % 5)));
        doc.insert("score", Value::Int(i as i64));
        batch.push(BatchMutation::Put {
            collection: "records".into(),
            doc_id: format!("r{i:04}"),
            doc,
        });
    }
    db.write_batch(batch).expect("seed");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));
    db
}

fn decoded_ids(db: &Hako, q: &Query) -> Vec<String> {
    db.query(q.clone())
        .expect("decoded")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

fn projected_ids(db: &Hako, q: &Query) -> Vec<String> {
    db.query_projected(q.clone(), &["key".to_string()])
        .expect("projected")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

/// The residual shapes: a filter the index cannot answer, so the lane has
/// to filter the candidates itself.
fn residual_shapes() -> Vec<(&'static str, Query)> {
    vec![
        (
            "one range",
            Query::new("records").where_filter("score", Operator::Gte, Value::Int(100)),
        ),
        (
            "a range pair",
            Query::new("records")
                .where_filter("score", Operator::Gte, Value::Int(100))
                .where_filter("score", Operator::Lte, Value::Int(199)),
        ),
        (
            "eq + range",
            Query::new("records")
                .where_filter("name", Operator::Eq, Value::String("name-2".into()))
                .where_filter("score", Operator::Gte, Value::Int(100)),
        ),
        (
            "ne",
            Query::new("records").where_filter("score", Operator::Ne, Value::Int(100)),
        ),
    ]
}

/// The page cuts over the matches: the projected lane must agree with the
/// decoded lane, row for row.
#[test]
fn the_projected_page_cuts_over_the_matches() {
    let d = dir("matches");
    let db = open(&d);

    for (what, shape) in residual_shapes() {
        let all = decoded_ids(&db, &shape);
        for (limit, offset) in [(1usize, 0usize), (10, 0), (10, 1), (10, 5), (10, 37), (50, 50)] {
            let q = shape.clone().limit(limit).offset(offset);
            let want: Vec<String> = all.iter().skip(offset).take(limit).cloned().collect();
            assert_eq!(
                decoded_ids(&db, &q),
                want,
                "{what}: decoded limit={limit} offset={offset} cuts over the matches"
            );
            assert_eq!(
                projected_ids(&db, &q),
                want,
                "{what}: projected limit={limit} offset={offset} cuts over the matches"
            );
        }
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// The index-satisfied shape is untouched: the early drain may still run
/// there (every candidate is a match). The ORDER BY on the indexed field
/// is what makes the plan a range scan with index-satisfied filters.
#[test]
fn the_index_satisfied_page_is_unchanged() {
    let d = dir("indexed");
    let db = open(&d);
    db.create_index("records", "score").expect("secondary");

    let shape = Query::new("records")
        .where_filter("score", Operator::Gte, Value::Int(100))
        .where_filter("score", Operator::Lte, Value::Int(199))
        .order_by("score", true);
    let all = decoded_ids(&db, &shape);
    for (limit, offset) in [(10usize, 0usize), (10, 5), (50, 50)] {
        let q = shape.clone().limit(limit).offset(offset);
        let want: Vec<String> = all.iter().skip(offset).take(limit).cloned().collect();
        assert_eq!(decoded_ids(&db, &q), want, "decoded: limit={limit} offset={offset}");
        assert_eq!(projected_ids(&db, &q), want, "projected: limit={limit} offset={offset}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// No filter, no offset: the page is the first rows of the scan.
#[test]
fn an_unfiltered_page_is_unchanged() {
    let d = dir("unfiltered");
    let db = open(&d);

    let all = decoded_ids(&db, &Query::new("records"));
    for (limit, offset) in [(10usize, 0usize), (10, 5)] {
        let q = Query::new("records").limit(limit).offset(offset);
        let want: Vec<String> = all.iter().skip(offset).take(limit).cloned().collect();
        assert_eq!(decoded_ids(&db, &q), want, "decoded: limit={limit} offset={offset}");
        assert_eq!(projected_ids(&db, &q), want, "projected: limit={limit} offset={offset}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

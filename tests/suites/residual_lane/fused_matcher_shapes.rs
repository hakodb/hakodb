//! #579 (#407 G7): the fused residual lane serves the OR groups, the
//! elemMatch clauses and the NOT groups.
//!
//! The lane is an optimization: its page must be row-for-row identical to
//! the materialising lane's. The reference here is the **truth computed in
//! Rust** from the seeded rows - the engine's own lanes are not the
//! reference, and the page's ORDER matters: the secondary index's posting
//! list is walked in ascending doc id, so the expected page is the truth
//! sorted by id.
//!
//! The shapes ride the lane because the plan is an index scan with a
//! residual matcher (`filters_satisfied_by_index` is false and no scan
//! budget is pushed). The gate's own proof is the unit test in
//! `src/query/executor/executor.rs`; the win is the measurement.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::query::filter::{Filter, Operator};
use hakodb::query::query::Query;
use std::sync::Arc;
use std::time::Duration;

const ROWS: usize = 600;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-g7-{}-{}-{}",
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

fn id(i: usize) -> String {
    format!("r{i:06}")
}

/// `x` is "yes" on every third row, "maybe" on every seventh; every fifth
/// row carries a `tags` array with one element `{"sub": "a"}`.
fn seed(tag: &str) -> Hako {
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(dir(tag), cfg).expect("open");
    let mut batch = Vec::new();
    for i in 0..ROWS {
        let mut d = HakoDoc::default();
        d.insert("tenant", Value::String("t07".into()));
        let x = if i % 3 == 0 {
            "yes"
        } else if i % 7 == 0 {
            "maybe"
        } else {
            "no"
        };
        d.insert("x", Value::String(x.into()));
        if i % 5 == 0 {
            d.insert(
                "tags",
                Value::Array(vec![Value::Map(vec![(
                    Arc::from("sub"),
                    Value::String("a".into()),
                )])]),
            );
        }
        batch.push(BatchMutation::Put {
            collection: "recs".into(),
            doc_id: id(i),
            doc: d,
        });
    }
    db.write_batch(batch).expect("seed");
    // The indexed field: the OR group's field (`x`) and the elemMatch's
    // field (`tags`) stay unindexed, so the plan is the index scan on
    // `tenant` plus the residual matcher.
    db.create_index("recs", "tenant").expect("index");
    while !db.is_indexes_ready() {
        std::thread::sleep(Duration::from_millis(10));
    }
    db.await_quiescent(Duration::from_secs(10));
    db
}

fn ids(rows: &[(String, HakoDoc)]) -> Vec<String> {
    rows.iter().map(|(id, _)| id.clone()).collect()
}

/// The truth: the rows the shape matches, in ascending id (the posting
/// list's order), sliced by the page.
fn truth<F: Fn(usize) -> bool>(matches: F, offset: usize, limit: usize) -> Vec<String> {
    let all: Vec<String> = (0..ROWS).filter(|i| matches(*i)).map(id).collect();
    all.into_iter().skip(offset).take(limit).collect()
}

fn page(db: &Hako, q: Query, offset: usize, limit: usize) -> Vec<String> {
    let q = q.offset(offset).limit(limit);
    ids(&db.query(q).expect("query"))
}

fn eq(field: &str, value: &str) -> Filter {
    Filter {
        field: field.into(),
        op: Operator::Eq,
        value: Value::String(value.into()),
    }
}

/// The OR group: the residual is a group of alternatives, and the row
/// matches when ANY group holds.
#[test]
fn the_or_group_page_matches_the_truth() {
    let db = seed("or");

    // One group, one member.
    let q = Query::new("recs")
        .where_filter("tenant", Operator::Eq, Value::String("t07".into()))
        .or_where("x", Operator::Eq, Value::String("yes".into()));
    for (offset, limit) in [(0usize, 10usize), (0, 50), (5, 10), (100, 25), (0, 1000)] {
        assert_eq!(
            page(&db, q.clone(), offset, limit),
            truth(|i| i % 3 == 0, offset, limit),
            "one group: offset={offset} limit={limit}"
        );
    }

    // One group, two members: the row matches when either holds.
    let mut q = Query::new("recs")
        .where_filter("tenant", Operator::Eq, Value::String("t07".into()));
    q.or_groups.push(vec![eq("x", "yes"), eq("x", "maybe")]);
    for (offset, limit) in [(0usize, 10usize), (0, 100), (7, 13)] {
        assert_eq!(
            page(&db, q.clone(), offset, limit),
            truth(|i| i % 3 == 0 || i % 7 == 0, offset, limit),
            "two members: offset={offset} limit={limit}"
        );
    }

    // Two groups: the groups are alternatives too (any group holds).
    let q = Query::new("recs")
        .where_filter("tenant", Operator::Eq, Value::String("t07".into()))
        .or_where("x", Operator::Eq, Value::String("yes".into()))
        .or_where("x", Operator::Eq, Value::String("maybe".into()));
    for (offset, limit) in [(0usize, 10usize), (0, 100), (3, 17)] {
        assert_eq!(
            page(&db, q.clone(), offset, limit),
            truth(|i| i % 3 == 0 || i % 7 == 0, offset, limit),
            "two groups: offset={offset} limit={limit}"
        );
    }

    // A group nobody matches: the page is empty.
    let q = Query::new("recs")
        .where_filter("tenant", Operator::Eq, Value::String("t07".into()))
        .or_where("x", Operator::Eq, Value::String("nobody".into()));
    assert!(page(&db, q, 0, 10).is_empty());
}

/// The NOT group: the negated group is three-valued - a value predicate
/// over an absent field is UNKNOWN and rejects the row.
#[test]
fn the_not_group_page_matches_the_truth() {
    let db = seed("not");

    // NOT (x = 'yes') - the field is always present, so the rule is the
    // plain one.
    let q = Query::new("recs")
        .where_filter("tenant", Operator::Eq, Value::String("t07".into()))
        .where_not(vec![eq("x", "yes")]);
    for (offset, limit) in [(0usize, 10usize), (0, 100), (11, 23)] {
        assert_eq!(
            page(&db, q.clone(), offset, limit),
            truth(|i| i % 3 != 0, offset, limit),
            "NOT (x = yes): offset={offset} limit={limit}"
        );
    }

    // NOT (x = 'yes' OR x = 'maybe') - the group's own logic is OR.
    let q = Query::new("recs")
        .where_filter("tenant", Operator::Eq, Value::String("t07".into()))
        .where_not_any(vec![eq("x", "yes"), eq("x", "maybe")]);
    for (offset, limit) in [(0usize, 10usize), (0, 100)] {
        assert_eq!(
            page(&db, q.clone(), offset, limit),
            truth(|i| i % 3 != 0 && i % 7 != 0, offset, limit),
            "NOT (x = yes OR x = maybe): offset={offset} limit={limit}"
        );
    }

    // NOT (x = 'yes' AND x = 'maybe') - the group's own logic is AND, and
    // no row holds both, so the group is FALSE everywhere.
    let q = Query::new("recs")
        .where_filter("tenant", Operator::Eq, Value::String("t07".into()))
        .where_not(vec![eq("x", "yes"), eq("x", "maybe")]);
    let got = page(&db, q, 0, 1000);
    assert_eq!(got.len(), ROWS, "the AND group holds nowhere");
}

/// The elemMatch clause: an element of the array must hold all the
/// sub-filters; a row without the field matches nothing.
#[test]
fn the_elem_match_page_matches_the_truth() {
    let db = seed("elem");

    let q = Query::new("recs")
        .where_filter("tenant", Operator::Eq, Value::String("t07".into()))
        .elem_match("tags", vec![eq("sub", "a")]);
    for (offset, limit) in [(0usize, 10usize), (0, 100), (4, 9)] {
        assert_eq!(
            page(&db, q.clone(), offset, limit),
            truth(|i| i % 5 == 0, offset, limit),
            "elemMatch: offset={offset} limit={limit}"
        );
    }

    // A clause no element holds: the page is empty.
    let q = Query::new("recs")
        .where_filter("tenant", Operator::Eq, Value::String("t07".into()))
        .elem_match("tags", vec![eq("sub", "b")]);
    assert!(page(&db, q, 0, 10).is_empty());
}

/// The projected lane serves the same shapes: the page's rows are the
/// truth's, and only the asked fields come back.
#[test]
fn the_projected_page_matches_the_truth() {
    let db = seed("projected");

    let q = Query::new("recs")
        .where_filter("tenant", Operator::Eq, Value::String("t07".into()))
        .or_where("x", Operator::Eq, Value::String("yes".into()))
        .select("x");
    let rows = db.query(q.offset(3).limit(11)).expect("query");
    assert_eq!(
        ids(&rows),
        truth(|i| i % 3 == 0, 3, 11),
        "the projected page must hold the truth's rows"
    );
    for (_, doc) in &rows {
        let fields: Vec<&str> = doc.fields.iter().map(|(k, _)| k.as_ref()).collect();
        assert_eq!(fields, vec!["x"], "the projection is the contract");
    }
}

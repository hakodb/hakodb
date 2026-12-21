//! The `id`-order SortedKeys scan applies the offset over the **raw** rows,
//! while the sweep applies it over the **matches**. A residual matcher (a
//! NOT group, an elemMatch) on an `ORDER BY id` query therefore answers a
//! different page than the same query without the `id` order.
//!
//! The matrix at the bottom pins the shape across the lanes (the decoded and
//! the projected), the directions (ascending and descending), the cursor
//! bound (none and `start_after`) and the plan shape (the scan must stay
//! `SortedKeys` - the fix changes WHERE the offset is applied, never WHICH
//! scan runs).

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::query::filter::{Filter, Operator};
use hakodb::query::plan::ScanType;
use hakodb::query::query::Query;

/// The small path: the sequential branch (the offset is applied at the
/// branch's own skip).
const DOCS: usize = 10;
/// The general path: past the sequential cap, the offset is applied by the
/// late skip.
const BIG_DOCS: usize = 300;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-sortedkeys-offset-{}-{}-{}",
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

/// Doc `i` carries `keep = (i % 2 == 0)` and `ord = i`.
fn open(path: &std::path::Path, docs: usize) -> Hako {
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(path, cfg).expect("open");
    let mut batch = Vec::new();
    for i in 0..docs {
        let mut doc = HakoDoc::default();
        doc.insert("keep", Value::Bool(i % 2 == 0));
        doc.insert("ord", Value::Int(i as i64));
        let mut tag = HakoDoc::default();
        tag.insert("v", Value::Bool(i % 2 == 0));
        doc.insert("tags", Value::Array(vec![Value::Map(tag.fields)]));
        batch.push(BatchMutation::Put {
            collection: "records".into(),
            doc_id: format!("r{i:02}"),
            doc,
        });
    }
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
    db.query_projected(q.clone(), &["ord".to_string()])
        .expect("projected")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

fn not_keep() -> Filter {
    Filter { field: "keep".into(), op: Operator::Eq, value: Value::Bool(true) }
}

#[test]
fn the_offset_cuts_over_the_matches_not_the_raw_rows() {
    let d = dir("not-group");
    let db = open(&d, DOCS);

    let shape = Query::new("records").where_not(vec![not_keep()]).order_by("id", true);
    let all = ids(&db, &shape);
    assert_eq!(all, vec!["r01", "r03", "r05", "r07", "r09"], "the matching rows");

    for (limit, offset) in [(1usize, 0usize), (3, 2), (2, 1), (2, 4)] {
        let want: Vec<String> = all.iter().skip(offset).take(limit).cloned().collect();
        let got = ids(&db, &shape.clone().limit(limit).offset(offset));
        assert_eq!(got, want, "limit={limit} offset={offset} cuts over the matches");
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn the_elem_match_page_cuts_over_the_matches_too() {
    let d = dir("elem-match");
    let db = open(&d, DOCS);

    // The matching rows are the EVEN ids - a non-contiguous set, so a page
    // that cuts over the candidates (instead of the matches) differs.
    let shape = Query::new("records")
        .elem_match("tags", vec![Filter { field: "v".into(), op: Operator::Eq, value: Value::Bool(true) }])
        .order_by("id", true);
    let all = ids(&db, &shape);
    assert_eq!(all, vec!["r00", "r02", "r04", "r06", "r08"], "the matching rows");

    for (limit, offset) in [(1usize, 0usize), (2, 1), (2, 2), (3, 4)] {
        let want: Vec<String> = all.iter().skip(offset).take(limit).cloned().collect();
        let got = ids(&db, &shape.clone().limit(limit).offset(offset));
        assert_eq!(got, want, "limit={limit} offset={offset} cuts over the matches");
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// The fast path is untouched: with no residual matcher every scanned row is
/// a match, so the offset may skip the scan's own prefix (the deep-offset
/// lane, #389).
#[test]
fn the_unfiltered_page_is_unchanged() {
    let d = dir("unfiltered");
    let db = open(&d, DOCS);

    let shape = Query::new("records").order_by("id", true);
    let all = ids(&db, &shape);
    for (limit, offset) in [(1usize, 0usize), (3, 2), (4, 6)] {
        let want: Vec<String> = all.iter().skip(offset).take(limit).cloned().collect();
        let got = ids(&db, &shape.clone().limit(limit).offset(offset));
        assert_eq!(got, want, "limit={limit} offset={offset} cuts over the rows");
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// The matrix: both matcher shapes, both directions, the cursor bound and
/// not, both lanes (the decoded and the projected), and the plan shape.
///
/// The page must be the SAME page in every lane: the matching rows (the
/// query without the offset), sliced. The plan must stay `SortedKeys` - the
/// fix moves WHERE the offset is applied, never WHICH scan runs.
#[test]
fn every_lane_and_direction_cuts_over_the_matches() {
    let d = dir("matrix");
    let db = open(&d, BIG_DOCS);

    let shapes: Vec<(&str, Query)> = vec![
        ("not-group", Query::new("records").where_not(vec![not_keep()])),
        (
            "elem-match",
            Query::new("records").elem_match(
                "tags",
                vec![Filter { field: "v".into(), op: Operator::Eq, value: Value::Bool(true) }],
            ),
        ),
    ];

    for (tag, shape) in &shapes {
        for ascending in [true, false] {
            for anchor in [None, Some("r100")] {
                let base = shape.clone().order_by("id", ascending);
                let base = match anchor {
                    Some(a) => base.start_after(vec![Value::String(a.into())]),
                    None => base,
                };
                let plan = db.explain(base.clone()).expect("explain");
                assert!(
                    matches!(plan.scan, ScanType::SortedKeys { .. }),
                    "{tag} asc={ascending} anchor={anchor:?}: the scan shape changed: {:?}",
                    plan.scan
                );
                let all = ids(&db, &base);
                assert_eq!(all, projected_ids(&db, &base), "{tag}: the lanes differ");
                for (limit, offset) in [(1usize, 0usize), (3, 2), (2, 1), (2, 4)] {
                    let want: Vec<String> =
                        all.iter().skip(offset).take(limit).cloned().collect();
                    assert_eq!(
                        ids(&db, &base.clone().limit(limit).offset(offset)),
                        want,
                        "{tag} asc={ascending} anchor={anchor:?}: decoded limit={limit} offset={offset}"
                    );
                    assert_eq!(
                        projected_ids(&db, &base.clone().limit(limit).offset(offset)),
                        want,
                        "{tag} asc={ascending} anchor={anchor:?}: projected limit={limit} offset={offset}"
                    );
                }
            }
        }
    }
    let _ = std::fs::remove_dir_all(&d);
}

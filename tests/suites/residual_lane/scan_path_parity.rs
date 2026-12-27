//! #789: the shared candidate stream and rule set - differential parity
//! across the decoded, projected, raw, JSON, TopN and walk lanes.
//!
//! One seed, one rule set: cursor windows (exclusive bound semantics),
//! dotted paths, `_time`, offset over deleted rows and projection
//! completeness must answer the same rows in the same order on every lane
//! that can serve the shape. Traverse is checked against its own oracle (the
//! raw/projected/walk lanes refuse a traverse scan loudly, #53).

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::index::traverse::TraverseDir;
use hakodb::query::builder::traverse_filter;
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;
use std::time::Duration;

const COLL: &str = "records";
const DOCS: usize = 210;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-789-parity-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&p);
    p
}

fn doc(i: usize) -> HakoDoc {
    let mut d = HakoDoc::default();
    d.insert("key", Value::String(format!("k{i:05}")));
    d.insert("name", Value::String(format!("name-{}", i % 15)));
    d.insert("score", Value::Int(i as i64));
    d.insert("rating", Value::Int(((i * 37) % 100) as i64));
    let mut profile = Vec::new();
    profile.push((std::sync::Arc::from("city"), Value::String(format!("c{}", i % 7))));
    profile.push((std::sync::Arc::from("rank"), Value::Int(((i * 13) % 50) as i64)));
    d.insert("profile", Value::Map(profile));
    d
}

/// Three write batches so `_time` has three distinct tie groups and the
/// ordering/cursor rule has a real key-space to work in.
fn open(tag: &str) -> Hako {
    let db = Hako::open(
        dir(tag),
        HakoConfig {
            durability_mode: DurabilityMode::Manual,
            background_maintenance: false,
            ..Default::default()
        },
    )
    .expect("open");
    for chunk in (0..DOCS).collect::<Vec<_>>().chunks(DOCS / 3) {
        let batch: Vec<BatchMutation> = chunk
            .iter()
            .map(|&i| BatchMutation::Put {
                collection: COLL.to_string(),
                doc_id: format!("d{i:05}"),
                doc: doc(i),
            })
            .collect();
        db.write_batch(batch).expect("seed batch");
    }
    db.create_index(COLL, "key").expect("key index");
    db.create_index(COLL, "score").expect("score index");
    assert!(db.await_quiescent(Duration::from_secs(60)));
    db
}

fn ids(rows: &[(String, HakoDoc)]) -> Vec<String> {
    rows.iter().map(|(id, _)| id.clone()).collect()
}

fn decoded_ids(db: &Hako, q: Query) -> Vec<String> {
    ids(&db.query(q).expect("decoded query"))
}

fn projected_ids(db: &Hako, q: Query, fields: &[&str]) -> Vec<String> {
    let fields: Vec<String> = fields.iter().map(|f| (*f).to_string()).collect();
    db.query_projected(q, &fields)
        .expect("projected query")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

fn raw_ids(db: &Hako, q: Query) -> Vec<String> {
    db.query_raw(q)
        .expect("raw query")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

fn json_ids(db: &Hako, q: Query) -> Vec<String> {
    db.query_json(q)
        .expect("json query")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

fn assert_projection_contract(db: &Hako, q: Query, fields: &[&str]) {
    let rows = db.query(q.clone()).expect("decoded");
    let want: Vec<String> = rows.iter().map(|(id, _)| id.clone()).collect();
    let projected = db
        .query_projected(q, &fields.iter().map(|f| f.to_string()).collect::<Vec<_>>())
        .expect("projected");
    assert_eq!(
        projected.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(),
        want
    );
    for ((id, doc), (pid, pfields)) in rows.iter().zip(projected.iter()) {
        assert_eq!(id, pid);
        let names: Vec<&str> = pfields.iter().map(|(k, _)| k.as_str()).collect();
        let mut expected_names: Vec<&str> = fields.to_vec();
        expected_names.sort_unstable();
        assert_eq!(names, expected_names, "projection field order/completeness");
        for field in fields {
            assert_eq!(
                pfields.iter().find(|(k, _)| k == field).map(|(_, v)| v),
                doc.fields.iter().find(|(k, _)| k.as_ref() == *field).map(|(_, v)| v),
                "field {field} value"
            );
        }
    }
}

#[test]
fn cursor_window_and_offset_agree_across_decoded_projected_raw_json() {
    let db = open("cursor");
    let anchor = "k00020";
    let base = Query::new(COLL)
        .where_filter("name", Operator::Eq, Value::String("name-7".into()))
        .order_by("key", true)
        .start_after(vec![Value::String(anchor.into())]);
    let all = db
        .query(base.clone().limit(1000))
        .expect("reference");
    let all_ids = ids(&all);
    assert!(all_ids.len() > 8, "need a cursor window with matches");
    assert!(all_ids.iter().all(|id| id.as_str() > "d00020"));

    for (offset, limit) in [(0usize, 1usize), (0, 10), (3, 5), (7, 20)] {
        let q = base.clone().offset(offset).limit(limit);
        let expected: Vec<String> = all_ids.iter().skip(offset).take(limit).cloned().collect();
        assert_eq!(decoded_ids(&db, q.clone()), expected, "decoded offset={offset}");
        assert_eq!(
            projected_ids(&db, q.clone(), &["key", "score"]),
            expected,
            "projected offset={offset}"
        );
        assert_eq!(raw_ids(&db, q.clone()), expected, "raw offset={offset}");
        assert_eq!(json_ids(&db, q.clone()), expected, "json offset={offset}");
        assert_projection_contract(&db, q, &["key", "score"]);
    }
    // The inclusive bound keeps the anchor's whole tie group.
    let mut inclusive = base.clone();
    inclusive.start_after = None;
    inclusive.start_at = Some(vec![Value::String("k00020".into())]);
    let inclusive_ids = decoded_ids(&db, inclusive.clone().limit(5));
    assert_eq!(inclusive_ids.len(), 5);
    assert_eq!(
        projected_ids(&db, inclusive.clone().limit(5), &["key", "score"]),
        inclusive_ids
    );
    assert_eq!(raw_ids(&db, inclusive.clone().limit(5)), inclusive_ids);
    assert_eq!(json_ids(&db, inclusive.limit(5)), inclusive_ids);
}

#[test]
fn dotted_paths_agree_across_decoded_projected_raw_json() {
    let db = open("dotted");
    let base = Query::new(COLL)
        .where_filter("profile.city", Operator::Eq, Value::String("c3".into()))
        .order_by("key", true);
    let all = decoded_ids(&db, base.clone().limit(1000));
    assert!(all.len() > 20);
    for (offset, limit) in [(0usize, 5usize), (3, 10), (15, 20)] {
        let q = base.clone().offset(offset).limit(limit);
        let expected: Vec<String> = all.iter().skip(offset).take(limit).cloned().collect();
        assert_eq!(decoded_ids(&db, q.clone()), expected);
        assert_eq!(projected_ids(&db, q.clone(), &["key", "score"]), expected);
        assert_eq!(raw_ids(&db, q.clone()), expected);
        assert_eq!(json_ids(&db, q.clone()), expected);
        let rank_all = decoded_ids(
            &db,
            Query::new(COLL)
                .where_filter("profile.rank", Operator::Gte, Value::Int(25))
                .order_by("key", true)
                .limit(1000),
        );
        let rank_q = Query::new(COLL)
            .where_filter("profile.rank", Operator::Gte, Value::Int(25))
            .order_by("key", true)
            .limit(limit)
            .offset(offset);
        let rank_want: Vec<String> = rank_all
            .iter()
            .skip(offset)
            .take(limit)
            .cloned()
            .collect();
        assert_eq!(decoded_ids(&db, rank_q.clone()), rank_want);
        assert_eq!(projected_ids(&db, rank_q, &["key", "score"]), rank_want);
    }
    // A dotted ORDER BY ranks the whole set on the decoded and projected
    // lanes; raw refuses an unsatisfied ORDER BY loudly.
    let mut sorted = Query::new(COLL)
        .where_filter("profile.city", Operator::Eq, Value::String("c2".into()))
        .order_by("profile.rank", true)
        .limit(1000);
    let order = decoded_ids(&db, sorted.clone());
    sorted = sorted.limit(12).offset(4);
    let expected: Vec<String> = order.iter().skip(4).take(12).cloned().collect();
    assert_eq!(decoded_ids(&db, sorted.clone()), expected);
    assert_eq!(
        projected_ids(&db, sorted.clone(), &["key", "score"]),
        expected
    );
    let err = db.query_raw(sorted).expect_err("raw cannot sort");
    assert!(err.to_string().contains("index-satisfied"), "loud refusal: {err}");
}

#[test]
fn time_order_topn_and_projection_agree_with_the_decoded_oracle() {
    let db = open("time");
    let base = Query::new(COLL)
        .where_filter("name", Operator::Eq, Value::String("name-5".into()))
        .order_by("_time", true);
    let all = db.query(base.clone().limit(1000)).expect("oracle");
    let all_ids = ids(&all);
    assert!(all_ids.len() > 6);
    // The three write batches give the `_time` order real tie groups.
    let mut groups = 1usize;
    for pair in all.windows(2) {
        if pair[0].1._time != pair[1].1._time {
            groups += 1;
        }
    }
    assert!(groups > 1, "need distinct _time groups");

    for (offset, limit) in [(0usize, 4usize), (2, 7), (5, 3)] {
        let q = base.clone().offset(offset).limit(limit);
        let expected: Vec<String> = all_ids.iter().skip(offset).take(limit).cloned().collect();
        assert_eq!(decoded_ids(&db, q.clone()), expected, "decoded topn offset={offset}");
        assert_eq!(
            projected_ids(&db, q.clone(), &["key", "score"]),
            expected,
            "projected topn offset={offset}"
        );
        assert_projection_contract(&db, q, &["key", "score"]);
    }
    // TopN over an unindexed ORDER BY field with a residual filter.
    let base = Query::new(COLL)
        .where_filter("name", Operator::Eq, Value::String("name-2".into()))
        .order_by("rating", false);
    let all = db.query(base.clone().limit(1000)).expect("rating oracle");
    let all_ids = ids(&all);
    for (offset, limit) in [(0usize, 5usize), (4, 9)] {
        let q = base.clone().offset(offset).limit(limit);
        let expected: Vec<String> = all_ids.iter().skip(offset).take(limit).cloned().collect();
        assert_eq!(decoded_ids(&db, q.clone()), expected);
        assert_eq!(projected_ids(&db, q.clone(), &["key", "score"]), expected);
    }
}

#[test]
fn deleted_rows_and_walk_view_follow_the_same_offset_page() {
    let db = open("deleted");
    for i in [3usize, 11, 40, 77, 100, 133, 180] {
        db.delete(COLL, &format!("d{i:05}")).expect("delete");
    }
    assert!(db.await_quiescent(Duration::from_secs(60)));

    // Residual page: offset cuts over the live matches.
    let base = Query::new(COLL)
        .where_filter("name", Operator::Eq, Value::String("name-4".into()))
        .order_by("key", true);
    let all = decoded_ids(&db, base.clone().limit(1000));
    for (offset, limit) in [(0usize, 5usize), (2, 10)] {
        let q = base.clone().offset(offset).limit(limit);
        let expected: Vec<String> = all.iter().skip(offset).take(limit).cloned().collect();
        assert_eq!(decoded_ids(&db, q.clone()), expected);
        assert_eq!(projected_ids(&db, q.clone(), &["key", "score"]), expected);
        assert_eq!(raw_ids(&db, q.clone()), expected);
        assert_eq!(json_ids(&db, q), expected);
    }

    // SortedKeys page over deleted rows: decoded, projected, raw and the
    // borrowed walk/view walk agree.
    let q = Query::new(COLL).order_by("id", true).offset(5).limit(8);
    let expected = decoded_ids(&db, q.clone());
    assert_eq!(expected.len(), 8);
    assert_eq!(projected_ids(&db, q.clone(), &["key", "score"]), expected);
    assert_eq!(raw_ids(&db, q.clone()), expected);
    assert_eq!(json_ids(&db, q.clone()), expected);

    let mut walked = Vec::new();
    let n = db
        .walk(q.clone(), &mut |id: &str, _bytes: &[u8]| {
            walked.push(id.to_string());
            true
        })
        .expect("walk");
    assert_eq!(n, expected.len());
    assert_eq!(walked, expected);

    let mut viewed = Vec::new();
    let n = db
        .walk_view(q, &mut |id: &str, view: &hakodb::document::hako_doc::DocView| {
            let key = view.get_path_str("key").unwrap_or_default().to_string();
            viewed.push((id.to_string(), key));
            true
        })
        .expect("walk_view");
    assert_eq!(n, expected.len());
    assert_eq!(
        viewed.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(),
        expected
    );
    for (i, (_, key)) in viewed.iter().enumerate() {
        assert_eq!(key, &format!("k{:05}", expected[i][1..].parse::<usize>().unwrap()));
    }
}

#[test]
fn satisfied_parallel_scan_applies_the_pushed_offset_once() {
    let db = Hako::open(
        dir("satisfied-offset"),
        HakoConfig {
            durability_mode: DurabilityMode::Manual,
            background_maintenance: false,
            ..Default::default()
        },
    )
    .expect("open");
    let batch: Vec<BatchMutation> = (0..2105usize)
        .map(|i| {
            let mut d = HakoDoc::default();
            d.insert("key", Value::String(format!("k{i:05}")));
            d.insert("score", Value::Int(i as i64));
            BatchMutation::Put {
                collection: "large".into(),
                doc_id: format!("d{i:05}"),
                doc: d,
            }
        })
        .collect();
    db.write_batch(batch).expect("seed");
    db.create_index("large", "key").expect("index");
    assert!(db.await_quiescent(Duration::from_secs(60)));

    // 2005 rows after the offset: past the 2000-row satisfied sequential cap,
    // so the satisfied parallel lane answers. The range walk already skipped
    // the 10-row offset; the page must not skip it again.
    let q = Query::new("large")
        .order_by("key", true)
        .limit(2005)
        .offset(10);
    let rows = db.query(q.clone()).expect("decoded");
    assert_eq!(rows.len(), 2005);
    assert_eq!(rows.first().map(|(id, _)| id.as_str()), Some("d00010"));
    assert_eq!(rows.last().map(|(id, _)| id.as_str()), Some("d02014"));
    let projected = db
        .query_projected(q, &["key".to_string()])
        .expect("projected");
    assert_eq!(projected.len(), 2005);
    assert_eq!(projected.first().map(|(id, _)| id.as_str()), Some("d00010"));
    assert_eq!(projected.last().map(|(id, _)| id.as_str()), Some("d02014"));
}

/// Traverse uses the same ordered page rules (cursored dotted ORDER BY over
/// the walk hits), checked against a hand-computed oracle.
#[test]
fn traverse_cursor_over_dotted_order_matches_the_oracle() {
    let db = Hako::open(
        dir("traverse"),
        HakoConfig {
            durability_mode: DurabilityMode::Manual,
            background_maintenance: false,
            ..Default::default()
        },
    )
    .expect("open");
    db.create_traverse_index("docs").expect("traverse index");
    for (id, next, rank) in [
        ("a", Some("b"), 4),
        ("b", Some("c"), 1),
        ("c", Some("d"), 3),
        ("d", Some("e"), 3),
        ("e", None, 2),
    ] {
        let mut d = HakoDoc::default();
        if let Some(next) = next {
            d.insert(
                "link",
                Value::Reference {
                    collection: "docs".into(),
                    doc_id: next.into(),
                },
            );
        }
        let profile = vec![(std::sync::Arc::from("rank"), Value::Int(rank))];
        d.insert("profile", Value::Map(profile));
        db.put("docs", id, &d).expect("put");
    }
    assert!(db.await_quiescent(Duration::from_secs(30)));

    let f = traverse_filter("docs", "a", TraverseDir::Outgoing, None, 5);
    let mut q = Query::new("docs")
        .where_filter(&f.field, f.op, f.value)
        .order_by("profile.rank", true)
        .order_by("id", true)
        .limit(2)
        .offset(1);
    let ids = |q: Query| {
        db.query(q)
            .expect("traverse")
            .into_iter()
            .map(|(id, _)| id)
            .collect::<Vec<_>>()
    };
    // The full dotted order is a(4), e(2), b(1), c(3), d(3) - the tie on
    // rank 3 breaks by id (c, d) through the stable sort's scan order.
    let full = ids(q.clone().limit(10).offset(0));
    assert_eq!(full, vec!["b", "e", "c", "d"]);
    assert_eq!(ids(q.clone()), full.iter().skip(1).take(2).cloned().collect::<Vec<_>>());

    // Exclusive cursor bound skips the whole tie group of rank 1 (b); the
    // page's offset (1) still cuts over the windowed matches.
    q.start_after = Some(vec![Value::Int(1)]);
    assert_eq!(ids(q), vec!["c", "d"]);
}

#[test]
fn pushed_offset_range_skips_whole_postings_and_slices_the_boundary_bucket() {
    let db = open("offset-buckets");
    // Duplicate keys put several docs in one posting bucket; the query is
    // index-satisfied so the OFFSET rides the range walk (skip_in_scan > 0).
    for i in 0..90usize {
        let mut d = HakoDoc::default();
        d.insert("key", Value::String(format!("k{:02}", i / 6)));
        d.insert("score", Value::Int(i as i64));
        db.put(COLL, &format!("q{i:03}"), &d).expect("put");
    }
    assert!(db.await_quiescent(Duration::from_secs(60)));

    // Oracle: the unpaged ordered scan (id order for ties within each key).
    let full_asc = decoded_ids(
        &db,
        Query::new(COLL).order_by("key", true).limit(500),
    );
    let full_desc = decoded_ids(
        &db,
        Query::new(COLL).order_by("key", false).limit(500),
    );
    assert_eq!(full_asc.len(), DOCS + 90);
    assert_eq!(full_desc.len(), DOCS + 90);
    for (offset, limit) in [
        (0usize, 5usize),
        (1, 4),
        (6, 7),
        (35, 10),
        (89, 5),
        (500, 5),
    ] {
        let q_asc = Query::new(COLL)
            .order_by("key", true)
            .offset(offset)
            .limit(limit);
        let want_asc: Vec<String> = full_asc.iter().skip(offset).take(limit).cloned().collect();
        assert_eq!(decoded_ids(&db, q_asc.clone()), want_asc, "asc offset={offset}");
        assert_eq!(
            projected_ids(&db, q_asc, &["key", "score"]),
            want_asc,
            "asc projected offset={offset}"
        );
        let q_desc = Query::new(COLL)
            .order_by("key", false)
            .offset(offset)
            .limit(limit);
        let want_desc: Vec<String> = full_desc.iter().skip(offset).take(limit).cloned().collect();
        assert_eq!(decoded_ids(&db, q_desc.clone()), want_desc, "desc offset={offset}");
        assert_eq!(
            projected_ids(&db, q_desc, &["key", "score"]),
            want_desc,
            "desc projected offset={offset}"
        );
    }
}

#[test]
fn blob_link_filter_agrees_on_inlined_segment_and_blob_docs() {
    let dir = dir("blob-link");
    let cfg = HakoConfig {
        durability_mode: DurabilityMode::Manual,
        background_maintenance: false,
        value_blob_threshold_bytes: 64,
        max_inlined_memory_bytes: 4096,
        ..Default::default()
    };
    let db = Hako::open(&dir, cfg).expect("open");
    let blob = vec![9u8; 256];
    let mut batch = Vec::new();
    for i in 0..80usize {
        let mut d = doc(i);
        // Out-of-line blob on every row (over the 64-byte threshold); the
        // filter below compares the resolved bytes, so only the i%5==0 rows
        // carry the target content.
        let mut bytes = vec![7u8; 256];
        if i % 5 == 0 {
            bytes = blob.clone();
        }
        d.insert("token", Value::Binary(bytes));
        if i % 5 == 0 {
            d.insert("label", Value::String("hit".into()));
        }
        batch.push(BatchMutation::Put {
            collection: COLL.to_string(),
            doc_id: format!("b{i:04}"),
            doc: d,
        });
    }
    db.write_batch(batch).expect("seed");
    db.create_index(COLL, "key").expect("key index");
    assert!(db.await_quiescent(Duration::from_secs(60)));

    let q = Query::new(COLL)
        .where_filter("token", Operator::Eq, Value::Binary(blob.clone()))
        .order_by("key", true)
        .limit(25)
        .offset(2);
    let query_all = |label: &str| {
        let rows = db.query(q.clone()).expect("decoded");
        let proj = db
            .query_projected(q.clone(), &["key".to_string(), "score".to_string()])
            .expect("projected");
        let raw = db.query_raw(q.clone()).expect("raw");
        let json = db.query_json(q.clone()).expect("json");
        let got: Vec<String> = rows.iter().map(|(id, _)| id.clone()).collect();
        assert_eq!(got.len(), 14, "{label}: page size (16 matches, offset 2)");
        assert!(got.iter().all(|id| {
            let n: usize = id[1..].parse().unwrap();
            n.is_multiple_of(5)
        }));
        assert_eq!(
            proj.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(),
            got,
            "{label}: projected"
        );
        assert_eq!(
            raw.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(),
            got,
            "{label}: raw"
        );
        assert_eq!(
            json.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(),
            got,
            "{label}: json"
        );
        got
    };
    let inlined = query_all("inlined");
    // Compact moves rows into segments; the same page must come back.
    db.compact().expect("compact");
    assert!(db.await_quiescent(Duration::from_secs(60)));
    assert_eq!(query_all("segment"), inlined);
    let _ = std::fs::remove_dir_all(&dir);
}

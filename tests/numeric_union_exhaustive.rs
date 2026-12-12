//! #526: the numeric-alternatives index union must be exhaustive.
//!
//! `Eq Int(5)` semantically matches a stored `"0005"` (the cross-type
//! numeric rule in `compare_values`), but the index union only probes
//! the canonical spellings (`Int(5)`, `String("5")`, `Float(5.0)`).
//! When a canonical row exists the union is non-empty, so the executor's
//! empty-union sweep never fires and the non-canonical row is lost.
//! The indexed answer must equal the scan answer.
use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::query::filter::Operator;
use hakodb::query::plan::ScanType;
use hakodb::query::query::{AggregateOp, Query};

fn open_db(dir: &std::path::Path) -> Hako {
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    Hako::open(dir, cfg).expect("open")
}

fn tmp(label: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "hakodb-526-{}-{}",
        label,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

/// `n` rows with `s = "{i:04}"` (so row `0005` carries the non-canonical
/// spelling of 5), plus the given extra `(id, s)` string rows.
fn seed_strings(db: &Hako, n: usize, extra: &[(&str, &str)]) {
    let mut batch = Vec::with_capacity(n + extra.len());
    for i in 0..n {
        let mut d = HakoDoc::default();
        d.insert("s", Value::String(format!("{i:04}")));
        d.insert("n", Value::Int(i as i64));
        batch.push(BatchMutation::Put {
            collection: "recs".into(),
            doc_id: format!("{i:04}"),
            doc: d,
        });
    }
    for (id, s) in extra {
        let mut d = HakoDoc::default();
        d.insert("s", Value::String(s.to_string()));
        d.insert("n", Value::Int(9999));
        batch.push(BatchMutation::Put {
            collection: "recs".into(),
            doc_id: id.to_string(),
            doc: d,
        });
    }
    db.write_batch(batch).expect("seed");
}

fn wait_quiescent(db: &Hako) {
    assert!(
        db.await_quiescent(std::time::Duration::from_secs(60)),
        "the engine never went quiescent"
    );
}

fn indexed_strings(label: &str, n: usize, extra: &[(&str, &str)]) -> (std::path::PathBuf, Hako) {
    let dir = tmp(label);
    let db = open_db(&dir);
    seed_strings(&db, n, extra);
    db.create_index("recs", "s").expect("index");
    wait_quiescent(&db);
    (dir, db)
}

fn scan_strings(label: &str, n: usize, extra: &[(&str, &str)]) -> (std::path::PathBuf, Hako) {
    let dir = tmp(label);
    let db = open_db(&dir);
    seed_strings(&db, n, extra);
    (dir, db)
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

fn eq_s(v: Value) -> Query {
    Query::new("recs").where_filter("s", Operator::Eq, v)
}

#[test]
fn eq_int_indexed_matches_scan_with_canonical_and_noncanonical() {
    let extra = [("canonical", "5")];
    let (ds, scan) = scan_strings("scan-int", 2000, &extra);
    let (di, idx) = indexed_strings("idx-int", 2000, &extra);

    let truth = ids(&scan, eq_s(Value::Int(5)));
    assert_eq!(truth, vec!["0005", "canonical"], "scan truth");
    assert_eq!(
        ids(&idx, eq_s(Value::Int(5))),
        truth,
        "indexed Eq Int(5) must not lose the non-canonical \"0005\" row"
    );

    let _ = std::fs::remove_dir_all(&ds);
    let _ = std::fs::remove_dir_all(&di);
}

#[test]
fn eq_float_indexed_matches_scan_with_noncanonical_spellings() {
    let extra = [("canonical", "5"), ("floaty", "5.0")];
    let (ds, scan) = scan_strings("scan-float", 500, &extra);
    let (di, idx) = indexed_strings("idx-float", 500, &extra);

    let truth = ids(&scan, eq_s(Value::Float(5.0)));
    assert_eq!(truth, vec!["0005", "canonical", "floaty"], "scan truth");
    assert_eq!(
        ids(&idx, eq_s(Value::Float(5.0))),
        truth,
        "indexed Eq Float(5.0) must not lose \"0005\" / \"5.0\" rows"
    );

    let _ = std::fs::remove_dir_all(&ds);
    let _ = std::fs::remove_dir_all(&di);
}

#[test]
fn eq_int_indexed_only_noncanonical_row_still_found() {
    // Empty-union case: the pre-existing sweep fallback must keep working.
    let (di, idx) = indexed_strings("idx-only", 500, &[]);
    assert_eq!(ids(&idx, eq_s(Value::Int(5))), vec!["0005"]);
    let _ = std::fs::remove_dir_all(&di);
}

#[test]
fn eq_int_ordered_indexed_matches_scan() {
    // ORDER BY + LIMIT rides the P3 cost shortcut / TopN lanes.
    let extra = [("canonical", "5")];
    let (ds, scan) = scan_strings("scan-ord", 500, &extra);
    let (di, idx) = indexed_strings("idx-ord", 500, &extra);

    let q = || {
        Query::new("recs")
            .where_filter("s", Operator::Eq, Value::Int(5))
            .order_by("n", true)
            .limit(10)
    };
    let truth_raw = scan.query(q()).expect("scan query");
    let truth: Vec<String> = truth_raw.iter().map(|(id, _)| id.clone()).collect();
    assert_eq!(truth, vec!["0005", "canonical"], "scan truth (ordered)");
    let got: Vec<String> = idx.query(q()).expect("indexed query").into_iter().map(|(id, _)| id).collect();
    assert_eq!(got, truth, "indexed ordered Eq Int(5) diverged");

    let _ = std::fs::remove_dir_all(&ds);
    let _ = std::fs::remove_dir_all(&di);
}

#[test]
fn same_type_int_stored_keeps_index_path() {
    // Contract (#526 §4): the common same-type shape (stored Int vs Int
    // filter) must keep riding the index, not degrade to a full sweep.
    let dir = tmp("same-type");
    let db = open_db(&dir);
    let mut batch = Vec::new();
    for i in 0..500i64 {
        let mut d = HakoDoc::default();
        d.insert("s", Value::Int(i));
        batch.push(BatchMutation::Put {
            collection: "recs".into(),
            doc_id: format!("{i:04}"),
            doc: d,
        });
    }
    db.write_batch(batch).expect("seed");
    db.create_index("recs", "s").expect("index");
    wait_quiescent(&db);

    let q = eq_s(Value::Int(5));
    assert!(
        matches!(
            db.explain(q.clone()).expect("explain").scan,
            ScanType::SecondaryIndex { .. } | ScanType::UnionIndex { .. }
        ),
        "same-type Eq Int must keep an index plan"
    );
    assert_eq!(ids(&db, q), vec!["0005"]);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn projected_and_aggregation_lanes_match_scan() {
    // The guard's successor lives in the planner, so the projected
    // (FFI/SDK) lane and the aggregation lane — which never saw the old
    // executor-side check — must answer the scan's rows too.
    let extra = [("canonical", "5")];
    let (di, idx) = indexed_strings("idx-lanes", 500, &extra);

    let mut proj: Vec<String> = idx
        .query_projected(eq_s(Value::Int(5)), &["s".to_string()])
        .expect("projected")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    proj.sort();
    assert_eq!(proj, vec!["0005", "canonical"], "projected lane");

    let agg = idx
        .execute_aggregation(eq_s(Value::Int(5)).aggregate(AggregateOp::Count))
        .expect("aggregate");
    assert_eq!(agg.get("count"), Some(&2.0), "aggregation lane");

    let _ = std::fs::remove_dir_all(&di);
}

#[test]
fn ordered_and_cursor_with_order_index_match_scan() {
    // The reviewer's shapes: ORDER BY rides another indexed field, and a
    // cursor page rides it too. A fail-closed sweep must keep both the
    // order and the page (the old executor rewrite dropped both).
    let extra = [("canonical", "5")];
    let (ds, scan) = scan_strings("scan-ordidx", 500, &extra);
    let dir = tmp("idx-ordidx");
    let idx = open_db(&dir);
    seed_strings(&idx, 500, &extra);
    idx.create_index("recs", "s").expect("index s");
    idx.create_index("recs", "n").expect("index n");
    wait_quiescent(&idx);

    let ordered = || {
        Query::new("recs")
            .where_filter("s", Operator::Eq, Value::Int(5))
            .order_by("n", true)
    };
    let truth: Vec<String> = scan
        .query(ordered())
        .expect("scan")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(truth, vec!["0005", "canonical"], "ordered scan truth");
    let got: Vec<String> = idx
        .query(ordered())
        .expect("indexed")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(got, truth, "indexed ORDER BY must keep the order");

    let page = || {
        Query::new("recs")
            .where_filter("s", Operator::Eq, Value::Int(5))
            .order_by("n", true)
            .limit(1)
            .start_after(vec![Value::Int(1)])
    };
    let truth_page: Vec<String> = scan
        .query(page())
        .expect("scan page")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(truth_page, vec!["0005"], "cursor scan truth");
    let got_page: Vec<String> = idx
        .query(page())
        .expect("indexed page")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(got_page, truth_page, "indexed cursor page diverged");

    let _ = std::fs::remove_dir_all(&ds);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bool_bridge_eq_int_matches_scan() {
    // `compare_values` accepts Bool(true) against Eq Int(1) (the bridge);
    // the index path must not lose the Bool row behind a canonical Int.
    let dir = tmp("idx-bool");
    let db = open_db(&dir);
    let mut batch = Vec::new();
    for i in 0..500usize {
        let mut d = HakoDoc::default();
        d.insert("s", Value::String(format!("x{i}")));
        d.insert("n", Value::Int(i as i64));
        batch.push(BatchMutation::Put {
            collection: "recs".into(),
            doc_id: format!("d{i:04}"),
            doc: d,
        });
    }
    for (id, s) in [("canonical_int", Value::Int(1)), ("booly", Value::Bool(true))] {
        let mut d = HakoDoc::default();
        d.insert("s", s);
        d.insert("n", Value::Int(9999));
        batch.push(BatchMutation::Put {
            collection: "recs".into(),
            doc_id: id.to_string(),
            doc: d,
        });
    }
    db.write_batch(batch).expect("seed");
    db.create_index("recs", "s").expect("index");
    wait_quiescent(&db);

    assert_eq!(
        ids(&db, eq_s(Value::Int(1))),
        vec!["booly", "canonical_int"],
        "the Bool bridge row must not vanish behind the canonical Int"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn flag_flip_after_cached_plan_replans() {
    // First query caches an index plan while the field is Int-only; a
    // later numeric-string insert flips the flag — the cached plan must
    // not serve the stale union.
    let dir = tmp("same-type-flip");
    let db = open_db(&dir);
    let mut batch = Vec::new();
    for i in 0..500i64 {
        let mut d = HakoDoc::default();
        d.insert("s", Value::Int(i));
        batch.push(BatchMutation::Put {
            collection: "recs".into(),
            doc_id: format!("{i:04}"),
            doc: d,
        });
    }
    db.write_batch(batch).expect("seed");
    db.create_index("recs", "s").expect("index");
    wait_quiescent(&db);
    assert_eq!(ids(&db, eq_s(Value::Int(5))), vec!["0005"], "before the flip");

    let mut late = HakoDoc::default();
    late.insert("s", Value::String("0005".into()));
    db.put("recs", "late", &late).expect("put late");
    wait_quiescent(&db);

    assert_eq!(
        ids(&db, eq_s(Value::Int(5))),
        vec!["0005", "late"],
        "after the flip the cached plan must replan to the sweep"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn composite_only_ambiguous_matches_scan() {
    // No secondary map to carry flags: a composite-claimed ambiguous Eq
    // fails closed to the sweep (correct rows; index speed traded away
    // until composite-tree enumeration exists).
    use hakodb::index::composite::definition::SortDirection;
    let extra = [("canonical", "5")];
    let (ds, scan) = scan_strings("scan-comp", 500, &extra);
    let dir = tmp("idx-comp");
    let db = open_db(&dir);
    seed_strings(&db, 500, &extra);
    db.create_composite_index(
        "recs",
        vec![
            ("s".to_string(), SortDirection::Asc),
            ("n".to_string(), SortDirection::Asc),
        ],
    )
    .expect("composite index");
    wait_quiescent(&db);

    assert_eq!(
        ids(&db, eq_s(Value::Int(5))),
        ids(&scan, eq_s(Value::Int(5))),
        "composite-only Eq Int(5) must match the scan"
    );
    let _ = std::fs::remove_dir_all(&ds);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Shared seed for the range/bool-like shapes: one row per stored type.
fn seed_mixed_scores(db: &Hako) {
    let rows: [(&str, Value); 5] = [
        ("b1", Value::Bool(true)),
        ("s4", Value::String("4".into())),
        ("s0005", Value::String("0005".into())),
        ("i3", Value::Int(3)),
        ("i7", Value::Int(7)),
    ];
    let mut batch = Vec::new();
    for (id, score) in rows {
        let mut d = HakoDoc::default();
        d.insert("score", score);
        batch.push(BatchMutation::Put {
            collection: "recs".into(),
            doc_id: id.into(),
            doc: d,
        });
    }
    db.write_batch(batch).expect("seed");
    wait_quiescent(db);
}

/// #548: a range filter over an Int bound claims the tagged index range
/// (`filters_empty`), but the scan's bridged compare disagrees on Bool
/// and numeric-String rows in both directions. ORDER BY on the field
/// is what rides the claiming range plan.
#[test]
fn range_bounds_match_scan_despite_bridge_types() {
    let (ds, scan) = {
        let dir = tmp("range548-scan");
        let db = open_db(&dir);
        seed_mixed_scores(&db);
        (dir, db)
    };
    let (di, idx) = {
        let dir = tmp("range548-idx");
        let db = open_db(&dir);
        seed_mixed_scores(&db);
        db.create_index("recs", "score").expect("index");
        wait_quiescent(&db);
        (dir, db)
    };

    let cases: [(Operator, Value, Vec<&str>); 4] = [
        // Bool(true) reads as 1 > 0 for the scan; the Bool group sorts
        // before Int(0), so the tagged range drops it.
        (Operator::Gt, Value::Int(0), vec!["b1", "i3", "i7", "s0005", "s4"]),
        // 1 < 1 is false for the scan; the tagged range keeps the Bool group.
        (Operator::Lt, Value::Int(1), vec![]),
        // "4" reads as 4 < 5; the String group sorts after Int(5), dropped.
        (Operator::Lt, Value::Int(5), vec!["b1", "i3", "s4"]),
        // "0005" reads as 5, not > 5; the whole String group is inside.
        (Operator::Gt, Value::Int(5), vec!["i7"]),
    ];
    for (op, bound, expected) in cases {
        let q = || {
            Query::new("recs")
                .where_filter("score", op, bound.clone())
                .order_by("score", true)
        };
        let mut truth: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
        truth.sort();
        assert_eq!(
            ids(&scan, q()),
            truth,
            "scan truth changed for {op:?} {bound:?} (test seed wrong)"
        );
        assert_eq!(
            ids(&idx, q()),
            truth,
            "indexed range {op:?} {bound:?} must match the scan (the #548 hole)"
        );
    }

    let _ = std::fs::remove_dir_all(&ds);
    let _ = std::fs::remove_dir_all(&di);
}

/// #542 (bool-like String): `Eq String("true")` keeps a stored
/// `Bool(true)` under the scan's bridge rule; the exact-key claim
/// probes only the String spelling and misses it.
#[test]
fn bool_like_string_eq_matches_scan() {
    let (di, idx) = {
        let dir = tmp("boollike-idx");
        let db = open_db(&dir);
        seed_mixed_scores(&db);
        db.create_index("recs", "score").expect("index");
        wait_quiescent(&db);
        (dir, db)
    };
    let q = || {
        Query::new("recs")
            .where_filter("score", Operator::Eq, Value::String("true".into()))
            .order_by("score", true)
    };
    assert_eq!(
        ids(&idx, q()),
        vec!["b1"],
        "Eq String(\"true\") must keep the Bool(true) row (the bridge)"
    );
    let _ = std::fs::remove_dir_all(&di);
}

#[test]
fn string_filter_stays_lexical_with_index() {
    // String vs String Eq is lexical in the scan semantics: "5" must NOT
    // match a "0005" filter. The index path must agree.
    let extra = [("canonical", "5")];
    let (di, idx) = indexed_strings("idx-str", 500, &extra);
    assert_eq!(
        ids(&idx, eq_s(Value::String("0005".into()))),
        vec!["0005"],
        "String/String Eq stays lexical"
    );
    let _ = std::fs::remove_dir_all(&di);
}

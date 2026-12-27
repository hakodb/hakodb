//! Regression (issue #798): the per-document family-delta helper must keep
//! all five index families (secondary incl. virtual id/_time, composite +
//! log, FTS, vector HNSW, traverse) equal to a fresh full rebuild after a
//! deterministic write sequence and after close/reopen.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::index::composite::definition::SortDirection;
use hakodb::index::traverse::{TraverseDir, TraverseSpec};
use hakodb::index::vector::{encode_f32s, Metric};
use hakodb::query::filter::Operator;
use hakodb::query::query::{AggregateOp, Query};
use std::time::Duration;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-delta-{}-{}-{}",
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

fn open(path: &std::path::Path) -> Hako {
    Hako::open(
        path,
        HakoConfig {
            durability_mode: DurabilityMode::Manual,
            ..Default::default()
        },
    )
    .expect("open")
}

fn settle(db: &Hako) {
    assert!(db.await_quiescent(Duration::from_secs(30)), "quiescence");
}

fn doc(tenant: &str, score: i64, text: &str, vec: [f32; 4], linked: bool) -> HakoDoc {
    let mut d = HakoDoc::default();
    d.insert("tenant", Value::String(tenant.to_string()));
    d.insert("score", Value::Int(score));
    d.insert("text", Value::String(text.to_string()));
    d.insert("emb", Value::Binary(encode_f32s(&vec)));
    if linked {
        d.insert(
            "link",
            Value::Reference {
                collection: "targets".to_string(),
                doc_id: "target".to_string(),
            },
        );
    }
    d
}

fn declare(db: &Hako) {
    db.create_index("records", "tenant").expect("secondary tenant");
    db.create_index("records", "id").expect("secondary id");
    db.create_index("records", "_time").expect("secondary _time");
    db.create_composite_index(
        "records",
        vec![
            ("tenant".into(), SortDirection::Asc),
            ("score".into(), SortDirection::Asc),
        ],
    )
    .expect("composite");
    db.create_fts_index("records", "text").expect("fts");
    db.create_vector_index("records", "emb", 4, Metric::Cosine)
        .expect("vector");
    db.create_traverse_index("targets").expect("traverse");
}

fn seed(db: &Hako) {
    db.put("targets", "target", &HakoDoc::default()).expect("target");
    for i in 0..8usize {
        let vec = [i as f32 / 8.0 + 0.5, 0.5, 0.25, 0.125];
        db.put(
            "records",
            &format!("r{i}"),
            &doc(
                &format!("t{}", i % 3),
                i as i64,
                &format!("alpha{} common", i % 2),
                vec,
                i % 2 == 0,
            ),
        )
        .expect("seed");
    }
    settle(db);
}

fn apply_sequence(db: &Hako) {
    // Update: fields change, outbound reference stays.
    db.put(
        "records",
        "r0",
        &doc("t1", 100, "changed brandnew", [0.9, 0.1, 0.2, 0.3], true),
    )
    .expect("update r0");
    // Update that drops the old outbound reference.
    db.put(
        "records",
        "r2",
        &doc("t2", 200, "moved elsewhere", [0.1, 0.9, 0.2, 0.3], false),
    )
    .expect("update r2");
    // Patch touching only an indexed text field.
    db.patch(
        "records",
        "r1",
        vec![("text".into(), Value::String("patched text".into()))],
    )
    .expect("patch r1");
    // Delete a doc carrying virtual id/_time postings and a reference.
    db.delete("records", "r4").expect("delete r4");
    // Recreate a deleted id (new postings).
    db.put(
        "records",
        "r4",
        &doc("t0", 400, "reborn text", [0.4, 0.4, 0.4, 0.4], false),
    )
    .expect("recreate r4");
    settle(db);
}

fn indexed_answers(db: &Hako) -> Vec<String> {
    let mut out = Vec::new();
    let qs = vec![
        Query::new("records").where_filter("tenant", Operator::Eq, Value::String("t0".into())),
        Query::new("records").where_filter("text", Operator::Match, Value::String("changed".into())),
        Query::new("records").where_filter("text", Operator::Match, Value::String("alpha0".into())),
        Query::new("records").where_filter("text", Operator::Match, Value::String("patched".into())),
        Query::new("records").where_filter("text", Operator::Match, Value::String("reborn".into())),
        Query::new("records")
            .where_filter("tenant", Operator::Eq, Value::String("t1".into()))
            .where_filter("score", Operator::Gte, Value::Int(0))
            .order_by("score", true),
    ];
    for q in qs {
        let mut ids: Vec<String> = db
            .query(q)
            .expect("query")
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        ids.sort();
        out.push(format!("{ids:?}"));
    }
    // Virtual-field index-only counts.
    let mut id_q = Query::new("records")
        .where_filter("id", Operator::Eq, Value::String("r4".into()));
    id_q.aggregations = vec![AggregateOp::Count];
    out.push(format!(
        "id={}",
        db.execute_aggregation(id_q).expect("id count")["count"]
    ));
    let mut time_q = Query::new("records")
        .where_filter("_time", Operator::Gte, Value::Int(i64::MIN));
    time_q.aggregations = vec![AggregateOp::Count];
    out.push(format!(
        "time={}",
        db.execute_aggregation(time_q).expect("time count")["count"]
    ));
    // Vector: a filtered Near query takes the exact hybrid path, so the
    // answer is independent of HNSW graph construction order.
    let knn: Vec<String> = db
        .query(
            Query::new("records")
                .where_filter("emb", Operator::Near, Value::Binary(encode_f32s(&[0.9, 0.1, 0.2, 0.3])))
                .where_filter("tenant", Operator::Eq, Value::String("t1".into()))
                .limit(3),
        )
        .expect("near")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    out.push(format!("knn={knn:?}"));
    // Traverse: incoming into target must match live references only.
    let spec = TraverseSpec {
        direction: TraverseDir::Incoming,
        edge_field: None,
        max_depth: 1,
        limit: 100,
        via_edge: None,
        weight_field: None,
        node_match: None,
        edge_type: None,
        edge_match: None,
        include_path: false,
        include_via: false,
    };
    let mut incoming: Vec<String> = db
        .find_paths("targets", "target", &spec)
        .expect("traverse")
        .into_iter()
        .map(|h| format!("{}/{}", h.collection, h.id))
        .collect();
    incoming.sort();
    out.push(format!("incoming={incoming:?}"));
    out
}

#[test]
fn delta_sequence_matches_full_rebuild_across_all_families() {
    let d_inc = dir("incr");
    let d_ref = dir("ref");

    let db = open(&d_inc);
    declare(&db);
    seed(&db);
    apply_sequence(&db);
    let got = indexed_answers(&db);

    // Reference: same final live documents, with indexes declared after
    // the writes so the full backfill path fills every family from scratch.
    let rdb = open(&d_ref);
    rdb.put("targets", "target", &HakoDoc::default()).expect("target");
    for i in 0..8usize {
        if i == 4 {
            continue; // r4 was deleted and recreated; handled below
        }
        let d = db.get("records", &format!("r{i}")).expect("get").expect("live");
        rdb.put("records", &format!("r{i}"), &d).expect("ref put");
    }
    let reborn = db.get("records", "r4").expect("get").expect("live");
    rdb.put("records", "r4", &reborn).expect("ref put r4");
    declare(&rdb);
    settle(&rdb);
    let want = indexed_answers(&rdb);

    assert_eq!(got, want, "delta state must equal a full rebuild");
    // The dropped outbound reference must not survive; the kept one must.
    let incoming = got.last().unwrap();
    assert!(!incoming.contains("r2"), "stale outbound edge survived: {incoming}");
    assert!(incoming.contains("r0"), "live outbound edge missing: {incoming}");

    // Reopen: WAL replay + composite log replay must reproduce the state.
    // Manual durability: flush first so WAL + snapshot cover the writes.
    db.flush().expect("flush");
    drop(db);
    let db = open(&d_inc);
    settle(&db);
    assert_eq!(indexed_answers(&db), want, "reopen parity");

    drop(rdb);
    let _ = std::fs::remove_dir_all(&d_inc);
    let _ = std::fs::remove_dir_all(&d_ref);
}

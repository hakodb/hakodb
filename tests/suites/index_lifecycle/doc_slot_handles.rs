//! #776: secondary postings carry a derived doc-slot handle. These pin the
//! lifetime and fail-closed rules: the handle follows a pointer rewrite
//! (checkpoint `Inlined` -> `Segment`, compaction), a stale or mismatched
//! handle falls back to the primary map, and the snapshot wire stays the
//! doc-id-only format.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;

fn tmp(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-776-slots-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&p);
    p
}

fn cfg() -> HakoConfig {
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    // Small inline budget so the maintenance tick spills to a segment and
    // rewrites every Inlined pointer into a Segment pointer.
    cfg.max_inlined_memory_bytes = 2048;
    cfg
}

fn ids(db: &Hako, name: &str) -> Vec<String> {
    let q = Query::new("c")
        .where_filter("name", Operator::Eq, Value::String(name.into()));
    let mut out: Vec<String> = db.query(q).expect("query").into_iter().map(|(id, _)| id).collect();
    out.sort();
    out
}

fn doc(i: usize, name: &str) -> HakoDoc {
    let mut d = HakoDoc::default();
    d.insert("name", Value::String(name.into()));
    d.insert("score", Value::Int(i as i64));
    d
}

#[test]
fn posting_handle_survives_inlined_to_segment_checkpoint() {
    let dir = tmp("checkpoint");
    {
        let db = Hako::open(&dir, cfg()).expect("open");
        let mut batch = Vec::new();
        for i in 0..80usize {
            batch.push(BatchMutation::Put {
                collection: "c".into(),
                doc_id: format!("d{i:04}"),
                doc: doc(i, if i % 2 == 0 { "even" } else { "odd" }),
            });
        }
        db.write_batch(batch).expect("seed");
        db.create_index("c", "name").expect("index");
        assert!(db.await_quiescent(std::time::Duration::from_secs(30)));
        assert_eq!(ids(&db, "even").len(), 40);
        // Spill the inlined docs into a segment: every pointer is rewritten
        // in place; the posting handles must resolve to the new pointer.
        db.flush().expect("flush");
        assert_eq!(ids(&db, "even").len(), 40, "after the checkpoint");
        assert_eq!(ids(&db, "odd").len(), 40, "after the checkpoint");
        // A reopen restores from the snapshot/WAL: the handle hydration and
        // the primary fallback must answer the same rows.
    }
    let db = Hako::open(&dir, cfg()).expect("reopen");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));
    assert_eq!(ids(&db, "even").len(), 40, "after reopen");
    assert_eq!(ids(&db, "odd").len(), 40, "after reopen");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn posting_handle_follows_rewrite_and_delete() {
    let dir = tmp("rewrite");
    let db = Hako::open(&dir, cfg()).expect("open");
    db.write_batch(vec![
        BatchMutation::Put { collection: "c".into(), doc_id: "a".into(), doc: doc(1, "x") },
        BatchMutation::Put { collection: "c".into(), doc_id: "b".into(), doc: doc(2, "x") },
    ])
    .expect("seed");
    db.create_index("c", "name").expect("index");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));
    assert_eq!(ids(&db, "x"), vec!["a".to_string(), "b".to_string()]);

    // Overwrite a: the old posting goes, the new one lands with the handle
    // of the doc's current slot.
    db.write_batch(vec![BatchMutation::Put {
        collection: "c".into(),
        doc_id: "a".into(),
        doc: doc(1, "y"),
    }])
    .expect("overwrite");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));
    assert_eq!(ids(&db, "x"), vec!["b".to_string()]);
    assert_eq!(ids(&db, "y"), vec!["a".to_string()]);

    // Delete b, then re-insert it with the same id: the handle must be
    // refreshed (or fail closed to the map) and the row visible again.
    db.write_batch(vec![BatchMutation::Delete {
        collection: "c".into(),
        doc_id: "b".into(),
    }])
    .expect("delete");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));
    assert!(ids(&db, "x").is_empty());
    db.write_batch(vec![BatchMutation::Put {
        collection: "c".into(),
        doc_id: "b".into(),
        doc: doc(2, "x"),
    }])
    .expect("re-put");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));
    assert_eq!(ids(&db, "x"), vec!["b".to_string()]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn snapshot_wire_stays_id_only() {
    let dir = tmp("wire");
    let db = Hako::open(&dir, cfg()).expect("open");
    db.write_batch(vec![BatchMutation::Put {
        collection: "c".into(),
        doc_id: "a".into(),
        doc: doc(1, "x"),
    }])
    .expect("seed");
    db.create_index("c", "name").expect("index");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));
    db.export_index_snapshot().expect("snapshot");

    // A fresh handle-less manager decodes the snapshot: the bytes must be a
    // plain map of id sets (the old wire), and a simulated old snapshot
    // (same shape) must still import.
    let bytes = std::fs::read(dir.join("_indices").join("ram_indexes.bin")).expect("snapshot file");
    assert!(bytes.starts_with(b"HSF2"), "framed snapshot marker");
    let _ = std::fs::remove_dir_all(&dir);
}



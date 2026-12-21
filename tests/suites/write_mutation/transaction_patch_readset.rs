//! Transaction patch must keep its read-set for conflict detection without
//! decoding the whole document up front.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use std::time::Duration;

fn dir() -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let p = std::env::temp_dir().join(format!("hako-txn-patch-{}-{nanos}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    p
}

#[test]
fn transaction_patch_still_detects_concurrent_write() {
    let d = dir();
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(&d, cfg).expect("open");
    let mut doc = HakoDoc::default();
    doc.insert("active", Value::Bool(true));
    doc.insert("score", Value::Int(1));
    db.write_batch(vec![BatchMutation::Put {
        collection: "records".into(),
        doc_id: "k1".into(),
        doc,
    }]).expect("seed");
    assert!(db.await_quiescent(Duration::from_secs(30)));

    let mut tx = db.begin_serializable_transaction();
    tx.patch(&db, "records", "k1", vec![("active".into(), Value::Bool(false))])
        .expect("queue patch");

    // External writer bumps the version after the read-set was registered.
    let mut concurrent = HakoDoc::default();
    concurrent.insert("active", Value::Bool(true));
    concurrent.insert("score", Value::Int(2));
    db.write_batch(vec![BatchMutation::Put {
        collection: "records".into(),
        doc_id: "k1".into(),
        doc: concurrent,
    }]).expect("concurrent write");

    assert!(tx.commit(&db).is_err(), "stale transaction must conflict");
    let _ = std::fs::remove_dir_all(&d);
}

/// #691: a batch inside a transaction commits with the transaction's
/// guarantees - the batch's mutations and the transaction's own writes land
/// together, in the commit's one batch.
#[test]
fn the_transaction_batch_commits_with_the_transactions_writes() {
    let d = dir();
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(&d, cfg).expect("open");
    let mut seeded = HakoDoc::default();
    seeded.insert("active", Value::Bool(true));
    db.write_batch(vec![
        BatchMutation::Put { collection: "records".into(), doc_id: "k1".into(), doc: seeded.clone() },
        BatchMutation::Put { collection: "records".into(), doc_id: "k2".into(), doc: seeded },
    ]).expect("seed");

    let mut own = HakoDoc::default();
    own.insert("active", Value::Bool(true));
    let mut batched = HakoDoc::default();
    batched.insert("active", Value::Bool(true));

    let mut tx = db.begin_serializable_transaction();
    tx.put("records", "k3", own);
    tx.write_batch(&db, vec![
        BatchMutation::Put { collection: "records".into(), doc_id: "k4".into(), doc: batched },
        BatchMutation::Patch {
            collection: "records".into(),
            doc_id: "k1".into(),
            updates: vec![("active".into(), Value::Bool(false))],
        },
        BatchMutation::Delete { collection: "records".into(), doc_id: "k2".into() },
    ]).expect("queue the batch");
    tx.commit(&db).expect("commit");

    assert!(db.exists("records", "k3").expect("exists"), "the transaction's own write");
    assert!(db.exists("records", "k4").expect("exists"), "the batch's put");
    assert!(!db.exists("records", "k2").expect("exists"), "the batch's delete");
    let patched = db.get("records", "k1").expect("get").expect("the patched doc");
    assert_eq!(patched.get("active"), Some(&Value::Bool(false)), "the batch's patch");
    let _ = std::fs::remove_dir_all(&d);
}

/// #691: the batch inside a transaction keeps the conflict detection - a
/// concurrent write between the buffer and the commit conflicts, exactly
/// like the per-document patch.
#[test]
fn the_transaction_batch_still_detects_a_concurrent_write() {
    let d = dir();
    let cfg = HakoConfig { durability_mode: DurabilityMode::Manual, ..Default::default() };
    let db = Hako::open(&d, cfg).expect("open");
    let mut seeded = HakoDoc::default();
    seeded.insert("active", Value::Bool(true));
    db.write_batch(vec![BatchMutation::Put {
        collection: "records".into(),
        doc_id: "k1".into(),
        doc: seeded,
    }]).expect("seed");

    let mut tx = db.begin_serializable_transaction();
    tx.write_batch(&db, vec![BatchMutation::Patch {
        collection: "records".into(),
        doc_id: "k1".into(),
        updates: vec![("active".into(), Value::Bool(false))],
    }]).expect("queue the batch");

    let mut concurrent = HakoDoc::default();
    concurrent.insert("active", Value::Bool(true));
    concurrent.insert("score", Value::Int(2));
    db.write_batch(vec![BatchMutation::Put {
        collection: "records".into(),
        doc_id: "k1".into(),
        doc: concurrent,
    }]).expect("concurrent write");

    assert!(tx.commit(&db).is_err(), "stale transaction must conflict");
    let _ = std::fs::remove_dir_all(&d);
}


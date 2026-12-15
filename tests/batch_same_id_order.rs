//! #619: a same-id delete+put inside ONE `write_batch` follows the
//! caller's order — the last operation for an id wins — in the storage,
//! in the index and in the version slot, and the WAL replay lands on the
//! same state after a reopen.
//!
//! Before the fix the live apply was TWO passes (every put, then every
//! delete), so the delete always won and the put was silently dropped,
//! while the WAL (one pass, in the caller's order) replayed to the
//! opposite state — the live state and the replayed state diverged.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::query::query::Query;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "hako-batch-order-{tag}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn doc(v: &str) -> HakoDoc {
    let mut d = HakoDoc::default();
    d.insert("v", Value::String(v.into()));
    d
}

fn open(dir: &std::path::Path) -> Hako {
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    Hako::open(dir, cfg).expect("open")
}

fn value_of(d: &HakoDoc) -> String {
    match d.get("v") {
        Some(Value::String(s)) => s.clone(),
        other => panic!("v is not a string: {other:?}"),
    }
}

/// Wait for the async index worker to settle (the index update is queued).
fn wait_index(db: &Hako) {
    let t0 = std::time::Instant::now();
    loop {
        let q = db.quiescence_status();
        if db.is_indexes_ready() && q.pending_index_ops == 0 && q.index_backfills == 0 {
            return;
        }
        assert!(
            t0.elapsed() < std::time::Duration::from_secs(30),
            "the index never settled"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

fn ids(db: &Hako, q: Query) -> Vec<String> {
    db.query(q)
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

#[test]
fn soft_delete_then_put_keeps_the_put() {
    let dir = temp_dir("sd-put");
    let db = open(&dir);
    db.put_owned("c", "r1", doc("one")).expect("put");

    db.write_batch(vec![
        BatchMutation::SoftDelete {
            collection: "c".into(),
            doc_id: "r1".into(),
        },
        BatchMutation::Put {
            collection: "c".into(),
            doc_id: "r1".into(),
            doc: doc("two"),
        },
    ])
    .expect("batch");

    let got = db.get("c", "r1").expect("get").expect("the put is the last op");
    assert_eq!(value_of(&got), "two", "the put's value is the live one");
    assert!(
        db.current_version_in("c", "r1").is_some(),
        "the live doc keeps its version slot"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn put_then_soft_delete_keeps_the_delete() {
    let dir = temp_dir("put-sd");
    let db = open(&dir);
    db.put_owned("c", "r1", doc("one")).expect("put");

    db.write_batch(vec![
        BatchMutation::Put {
            collection: "c".into(),
            doc_id: "r1".into(),
            doc: doc("two"),
        },
        BatchMutation::SoftDelete {
            collection: "c".into(),
            doc_id: "r1".into(),
        },
    ])
    .expect("batch");

    assert!(
        db.get("c", "r1").expect("get").is_none(),
        "the delete is the last op: the doc is gone"
    );
    assert!(
        db.current_version_in("c", "r1").is_none(),
        "the deleted doc has no version slot"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn hard_delete_then_put_keeps_the_put() {
    let dir = temp_dir("del-put");
    let db = open(&dir);
    db.put_owned("c", "r1", doc("one")).expect("put");

    db.write_batch(vec![
        BatchMutation::Delete {
            collection: "c".into(),
            doc_id: "r1".into(),
        },
        BatchMutation::Put {
            collection: "c".into(),
            doc_id: "r1".into(),
            doc: doc("two"),
        },
    ])
    .expect("batch");

    let got = db.get("c", "r1").expect("get").expect("the put is the last op");
    assert_eq!(value_of(&got), "two");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn two_puts_keep_the_last_value() {
    let dir = temp_dir("put-put");
    let db = open(&dir);
    db.put_owned("c", "r1", doc("one")).expect("put");

    db.write_batch(vec![
        BatchMutation::Put {
            collection: "c".into(),
            doc_id: "r1".into(),
            doc: doc("two"),
        },
        BatchMutation::Put {
            collection: "c".into(),
            doc_id: "r1".into(),
            doc: doc("three"),
        },
    ])
    .expect("batch");

    let got = db.get("c", "r1").expect("get").expect("live");
    assert_eq!(value_of(&got), "three", "the last put wins");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn soft_delete_put_soft_delete_ends_absent() {
    let dir = temp_dir("sd-put-sd");
    let db = open(&dir);
    db.put_owned("c", "r1", doc("one")).expect("put");

    db.write_batch(vec![
        BatchMutation::SoftDelete {
            collection: "c".into(),
            doc_id: "r1".into(),
        },
        BatchMutation::Put {
            collection: "c".into(),
            doc_id: "r1".into(),
            doc: doc("two"),
        },
        BatchMutation::SoftDelete {
            collection: "c".into(),
            doc_id: "r1".into(),
        },
    ])
    .expect("batch");

    assert!(
        db.get("c", "r1").expect("get").is_none(),
        "the last op is a delete: the doc is gone"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_index_follows_the_last_operation() {
    let dir = temp_dir("index");
    let db = open(&dir);
    db.create_index("c", "v").expect("index");
    db.put_owned("c", "r1", doc("one")).expect("put");
    wait_index(&db);

    // The put is last: the index must serve the row.
    db.write_batch(vec![
        BatchMutation::SoftDelete {
            collection: "c".into(),
            doc_id: "r1".into(),
        },
        BatchMutation::Put {
            collection: "c".into(),
            doc_id: "r1".into(),
            doc: doc("two"),
        },
    ])
    .expect("batch");
    wait_index(&db);
    assert_eq!(
        ids(&db, Query::new("c").where_eq("v", Value::String("two".into()))),
        vec!["r1".to_string()],
        "the index must serve the re-put row"
    );

    // The delete is last: the index must not serve the row.
    db.write_batch(vec![
        BatchMutation::Put {
            collection: "c".into(),
            doc_id: "r1".into(),
            doc: doc("three"),
        },
        BatchMutation::SoftDelete {
            collection: "c".into(),
            doc_id: "r1".into(),
        },
    ])
    .expect("batch");
    wait_index(&db);
    assert!(
        ids(&db, Query::new("c").where_eq("v", Value::String("three".into()))).is_empty(),
        "the index must not serve the deleted row"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn delete_then_put_the_same_content_keeps_the_index_row() {
    // The index worker applies the deletes AFTER the puts, so a delete
    // whose captured document carries the SAME values as the put removes
    // the live row's postings. The row is live - the index must serve it.
    let dir = temp_dir("same-content");
    let db = open(&dir);
    db.create_index("c", "v").expect("index");
    db.put_owned("c", "r1", doc("one")).expect("put");
    wait_index(&db);

    db.write_batch(vec![
        BatchMutation::Delete {
            collection: "c".into(),
            doc_id: "r1".into(),
        },
        BatchMutation::Put {
            collection: "c".into(),
            doc_id: "r1".into(),
            doc: doc("one"),
        },
    ])
    .expect("batch");
    wait_index(&db);

    assert!(
        db.get("c", "r1").expect("get").is_some(),
        "the put is the last op: the doc is live"
    );
    assert_eq!(
        ids(&db, Query::new("c").where_eq("v", Value::String("one".into()))),
        vec!["r1".to_string()],
        "the index must serve the live row"
    );
    // The index-ONLY count (the posting lists, no scan fallback) must see
    // the live row too.
    let count = db
        .collection("c")
        .where_eq("v", Value::String("one".into()))
        .count()
        .expect("count");
    assert_eq!(count, 1.0, "the posting list must hold the live row");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_unique_claim_follows_the_last_operation() {
    // The unique gate releases the claims on a delete and admits them on a
    // put - in the caller's order, in the staging phase. The claim must
    // therefore follow the LAST operation for the id.
    use hakodb::index::composite::definition::SortDirection;

    fn doc_u(v: &str, u: &str) -> HakoDoc {
        let mut d = HakoDoc::default();
        d.insert("v", Value::String(v.into()));
        d.insert("u", Value::String(u.into()));
        d
    }

    let dir = temp_dir("unique");
    let db = open(&dir);
    db.create_composite_index_ex(
        "c",
        vec![("u".to_string(), SortDirection::Asc)],
        true,
        true,
        None,
    )
    .expect("unique index");
    db.put_owned("c", "r1", doc_u("one", "x")).expect("put");

    // [Delete, Put]: the put is last -> the claim is held by r1.
    db.write_batch(vec![
        BatchMutation::Delete {
            collection: "c".into(),
            doc_id: "r1".into(),
        },
        BatchMutation::Put {
            collection: "c".into(),
            doc_id: "r1".into(),
            doc: doc_u("two", "x"),
        },
    ])
    .expect("batch");
    assert!(
        db.put_owned("c", "r2", doc_u("three", "x")).is_err(),
        "the live row holds the unique claim"
    );

    // [Put, Delete]: the delete is last -> the claim is released.
    db.write_batch(vec![
        BatchMutation::Put {
            collection: "c".into(),
            doc_id: "r1".into(),
            doc: doc_u("four", "x"),
        },
        BatchMutation::Delete {
            collection: "c".into(),
            doc_id: "r1".into(),
        },
    ])
    .expect("batch");
    db.put_owned("c", "r3", doc_u("five", "x"))
        .expect("the delete released the unique claim");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_replay_lands_on_the_same_state() {
    // Both same-id orders: the WAL carries the ops in the caller's order,
    // so the replay must land on the same state the live apply produced.
    for put_last in [true, false] {
        let tag = if put_last { "replay-sd-put" } else { "replay-put-sd" };
        let dir = temp_dir(tag);
        {
            let db = open(&dir);
            db.put_owned("c", "r1", doc("one")).expect("put");
            let soft = BatchMutation::SoftDelete {
                collection: "c".into(),
                doc_id: "r1".into(),
            };
            let put = BatchMutation::Put {
                collection: "c".into(),
                doc_id: "r1".into(),
                doc: doc("two"),
            };
            let batch = if put_last {
                vec![soft, put]
            } else {
                vec![put, soft]
            };
            db.write_batch(batch).expect("batch");
            db.flush().expect("flush");
        }
        let db = open(&dir);
        let got = db.get("c", "r1").expect("get");
        if put_last {
            let got = got.expect("the put is the last op: live after the replay");
            assert_eq!(value_of(&got), "two");
        } else {
            assert!(
                got.is_none(),
                "the delete is the last op: absent after the replay"
            );
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}

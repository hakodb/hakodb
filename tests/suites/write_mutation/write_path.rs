use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};

#[test]
fn write_path_nofsync_modes() {
    // Skip DurabilityMode::Always here — it does a full fsync per write
    // batch which makes the test take many seconds on slow disks. The
    // Always path is exercised by the criterion bench suite instead.
    for mode in [
        DurabilityMode::Interval,
        DurabilityMode::Manual,
        DurabilityMode::OnCommit,
    ] {
        let dir = std::env::temp_dir().join(format!(
            "fl-test-wpm-{:?}-{}",
            mode,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut cfg = HakoConfig::default();
        cfg.durability_mode = mode;
        let db = Hako::open(&dir, cfg).expect("open");

        let mut mutations = Vec::with_capacity(100);
        for i in 0..100 {
            let mut doc = HakoDoc::default();
            doc.insert("v", Value::Int(i as i64));
            mutations.push(BatchMutation::Put {
                collection: "bench".into(),
                doc_id: format!("k_{}", i),
                doc,
            });
        }
        db.write_batch(mutations).expect("write");
        for i in 0..100 {
            let got = db.get("bench", &format!("k_{}", i)).expect("get");
            assert!(got.is_some(), "doc {i} missing after write in {mode:?}");
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[test]
fn blob_write_path() {
    let dir = std::env::temp_dir().join(format!(
        "fl-test-blob-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    cfg.value_blob_threshold_bytes = 1024;
    let db = Hako::open(&dir, cfg).expect("open");

    let mut small = HakoDoc::default();
    small.insert("k", Value::Int(1));
    db.write_batch(vec![BatchMutation::Put {
        collection: "bench".into(),
        doc_id: "small_doc".into(),
        doc: small,
    }])
    .expect("small write");
    assert!(db.get("bench", "small_doc").expect("get").is_some(), "small_doc visible");

    let mut doc = HakoDoc::default();
    doc.insert("blob", Value::String("x".repeat(4096)));
    db.write_batch(vec![BatchMutation::Put {
        collection: "bench".into(),
        doc_id: "blob_doc".into(),
        doc: doc.clone(),
    }])
    .expect("blob write");

    // Let the async blob worker land the blob and the recovery thread finish.
    // Both run in the background; without this sleep, a race between
    // recovery's unconditional shard replace and the blob worker's pointer
    // transition used to lose the previous writes (see comment on
    // shards.entry().or_insert_with in engine.rs).
    std::thread::sleep(std::time::Duration::from_millis(500));

    let small = db.get("bench", "small_doc").expect("get").expect("small_doc still present after sleep");
    assert_eq!(small.get("k"), Some(&Value::Int(1)), "small_doc value preserved");

    let blob = db.get("bench", "blob_doc").expect("get").expect("blob_doc present");
    // db.get internally calls resolve_doc which replaces BlobLink with the
    // full String from the blob manager — so we get the resolved value back,
    // not the skeleton BlobLink.
    match blob.get("blob") {
        Some(Value::String(s)) => assert_eq!(s.len(), 4096, "blob string round-trip length"),
        other => panic!("expected resolved String after worker flush, got {:?}", other),
    }

    // get_json must resolve blobs too: same bytes as get().to_json_bytes(),
    // including the logical-time fallback for the ETag.
    let (json_time, json) = db.get_json("bench", "blob_doc").expect("get_json").expect("blob json");
    assert_eq!(json_time, blob._time);
    assert_eq!(json, blob.to_json_bytes());
    let (_, small_json) = db.get_json("bench", "small_doc").expect("get_json").expect("small json");
    assert_eq!(small_json, small.to_json_bytes());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn tx_get_put_commit() {
    let dir = std::env::temp_dir().join(format!(
        "fl-test-tx-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");

    let mut initial = HakoDoc::default();
    initial.insert("counter", Value::Int(0));
    db.write_batch(vec![BatchMutation::Put {
        collection: "bench".into(),
        doc_id: "target".into(),
        doc: initial,
    }])
    .expect("seed");

    let mut tx = db.begin_serializable_transaction();
    let doc = tx.get(&db, "bench", "target").expect("tx get").expect("present");
    let mut next = doc.clone();
    next.insert("counter", Value::Int(42));
    tx.put("bench", "target", next);
    tx.commit(&db).expect("tx commit");

    let after = db.get("bench", "target").expect("get").expect("present");
    assert_eq!(after.get("counter"), Some(&Value::Int(42)));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn wal_snapshot_reclaims_stale_history() {
    // Hot-small workload: 20 keys overwritten 200x. Live set is ~3KB but
    // the WAL holds every version. compact() must rewrite it down to live.
    let dir = std::env::temp_dir().join(format!(
        "fl-test-walcompact-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut cfg = HakoConfig::default();
    // Interval (not Manual): Manual buffers everything in RAM and the WAL
    // file stays empty until flush — history must reach disk for this test.
    cfg.durability_mode = DurabilityMode::Interval;
    cfg.auto_compaction_threshold_bytes = 256 * 1024;
    // Small reserve: file length only reflects real content once writes
    // overflow the headroom (length never moves inside the reservation).
    cfg.wal_reserve_bytes = 65536;
    let db = Hako::open(&dir, cfg).expect("open");

    for round in 0..200 {
        for i in 0..20 {
            let mut doc = HakoDoc::default();
            doc.insert("v", Value::Int(round));
            doc.insert("pad", Value::String("x".repeat(500)));
            db.put("bench", &format!("k_{i}"), &doc).expect("put");
        }
    }
    // Group commit is now asynchronous: make the setup observable on disk
    // before measuring the snapshot size, without changing the durability
    // semantics under test.
    db.flush().expect("flush setup");
    let wal_path = dir.join("bench").join("wal.log");
    let before = std::fs::metadata(&wal_path).expect("wal").len();
    assert!(before > 500_000, "test setup too small: {before} bytes");

    db.compact().expect("compact");

    let after = std::fs::metadata(&wal_path).expect("wal").len();
    assert!(
        after < before / 10,
        "WAL not reclaimed: {before} -> {after} bytes"
    );

    // Live data intact (last round wins on every key).
    for i in 0..20 {
        let got = db.get("bench", &format!("k_{i}")).expect("get").expect("present");
        assert_eq!(got.get("v"), Some(&Value::Int(199)));
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn wal_reserve_skipped_for_internal_collections() {
    // The 4MB WAL headroom must not inflate system shards (checkpoints,
    // scope markers): sparse zeros still count in logical file length,
    // which is what users and the benchmark Size column see.
    let dir = std::env::temp_dir().join(format!(
        "fl-test-reserve-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Always;
    // Exercise the reserve mechanism explicitly (default is off/0).
    cfg.wal_reserve_bytes = 4 * 1024 * 1024;
    let db = Hako::open(&dir, cfg).expect("open");

    let mut doc = HakoDoc::default();
    doc.insert("v", Value::Int(1));
    db.put("user_data", "a", &doc).expect("put");
    db.put("__hako_system", "probe", &doc).expect("put");
    db.flush().ok();

    let wal_len = |col: &str| {
        std::fs::metadata(dir.join(col).join("wal.log"))
            .map(|m| m.len())
            .unwrap_or(u64::MAX)
    };
    assert!(wal_len("user_data") >= 4 * 1024 * 1024, "user shard lost its reserve");
    assert!(
        wal_len("__hako_system") < 1024 * 1024,
        "system shard carries phantom reserve: {} bytes",
        wal_len("__hako_system")
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn delete_clears_version_for_absent_tx_reads() {
    let dir = std::env::temp_dir().join(format!(
        "fl-test-tx-recreate-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");

    let mut doc = HakoDoc::default();
    doc.insert("v", Value::Int(1));
    db.put("c", "k", &doc).expect("put");
    db.delete("c", "k").expect("delete");
    assert!(
        db.current_version_in("c", "k").is_none(),
        "tombstone must read as absent"
    );

    let mut tx = db.begin_serializable_transaction();
    assert!(tx.get(&db, "c", "k").expect("tx get").is_none());
    tx.put("c", "k", doc);
    tx.commit(&db).expect("recreate after delete");
    assert!(db.get("c", "k").expect("get").is_some());

    std::fs::remove_dir_all(&dir).ok();
}

// #718: the pointer the batch write installs owns its document bytes, so the
// cold scan after a reopen reads the same rows the warm scan does.
#[test]
fn the_cold_scan_after_a_batch_write_reads_the_written_rows() {
    let dir = std::env::temp_dir().join(format!(
        "fl-test-cold-scan-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Interval;
    {
        let db = Hako::open(&dir, cfg.clone()).expect("open");
        let mut mutations = Vec::new();
        for i in 0..200 {
            let mut doc = HakoDoc::default();
            doc.insert("name", Value::String(format!("name {i}")));
            doc.insert("score", Value::Int(i as i64));
            mutations.push(BatchMutation::Put {
                collection: "bench".into(),
                doc_id: format!("b_{i}"),
                doc,
            });
        }
        db.write_batch(mutations).expect("write");
        db.await_quiescent(std::time::Duration::from_secs(10));
        db.flush().expect("flush");
        drop(db);
    }
    let reopened = Hako::open(&dir, cfg).expect("reopen");
    let mut q = hakodb::query::query::Query::new("bench");
    q.filters.push(hakodb::query::filter::Filter {
        field: "name".into(),
        op: hakodb::query::filter::Operator::Eq,
        value: Value::String("name 7".into()),
    });
    let rows = reopened.query(q).expect("scan");
    assert_eq!(rows.len(), 1, "the cold scan finds the written row");
    assert_eq!(rows[0].0, "b_7");
    assert_eq!(rows[0].1.get("score"), Some(&Value::Int(7)));
    // The full point read agrees with the scan.
    let doc = reopened.get("bench", "b_7").expect("get").expect("doc");
    assert_eq!(doc.get("name"), Some(&Value::String("name 7".into())));
    std::fs::remove_dir_all(&dir).ok();
}

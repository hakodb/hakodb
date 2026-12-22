//! #729: concurrent `put_owned` + `get` must never wedge.
//!
//! A point read used to hold the shard read guard while `resolve_doc`
//! re-acquired the same shard read lock. On a writer-preferring RwLock a
//! queued writer between the two reads turns the pair into a cycle that
//! parks every writer and reader forever. The threads run detached and the
//! main thread waits on a channel with a timeout, so a regression fails
//! the test instead of hanging it.

use hakodb::config::HakoConfig;
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier};
use std::time::Duration;

fn doc(n: usize) -> HakoDoc {
    let mut d = HakoDoc::default();
    d.insert("name", Value::String(format!("doc-{n}")));
    d.insert("counter", Value::Int(n as i64));
    d.insert("tags", Value::Array(vec![Value::String("a".into())]));
    d
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "hakodb-concurrent-put-read-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

#[test]
fn concurrent_put_owned_and_get_does_not_wedge() {
    const DOCS: usize = 128;
    const WRITERS: usize = 4;
    const READERS: usize = 4;
    const ROUNDS: usize = 400;

    let dir = temp_dir("wedge");
    let mut cfg = HakoConfig::default();
    cfg.background_maintenance = false;
    let db = Arc::new(Hako::open(&dir, cfg).expect("open"));
    for i in 0..DOCS {
        db.put_owned("c", &format!("d{i}"), doc(i)).expect("seed");
    }

    let stop = Arc::new(AtomicBool::new(false));
    let start = Arc::new(Barrier::new(WRITERS + READERS + 1));
    let (tx, rx) = std::sync::mpsc::channel::<&'static str>();

    for w in 0..WRITERS {
        let (db, start, tx) = (Arc::clone(&db), Arc::clone(&start), tx.clone());
        std::thread::spawn(move || {
            start.wait();
            for round in 0..ROUNDS {
                let id = format!("d{}", (w * 31 + round) % DOCS);
                db.put_owned("c", &id, doc(round)).expect("put_owned");
            }
            let _ = tx.send("writer");
        });
    }
    for r in 0..READERS {
        let (db, start, stop, tx) = (Arc::clone(&db), Arc::clone(&start), Arc::clone(&stop), tx.clone());
        std::thread::spawn(move || {
            start.wait();
            let mut seen = 0usize;
            while !stop.load(Ordering::Relaxed) {
                let id = format!("d{}", (r * 17 + seen) % DOCS);
                if db.get("c", &id).expect("get").is_some() {
                    seen += 1;
                }
            }
            let _ = tx.send("reader");
        });
    }
    drop(tx);
    start.wait();

    let mut writers_done = 0;
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    // Wait until every writer reports done (readers run until stop is set).
    while writers_done < WRITERS {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        match rx.recv_timeout(remaining) {
            Ok("writer") => writers_done += 1,
            Ok(_) => {}
            Err(_) => {
                panic!(
                    "concurrent put_owned/get wedged: {writers_done}/{WRITERS} writers finished"
                );
            }
        }
    }
    stop.store(true, Ordering::Relaxed);
    // Drain the readers' completion signals with the same bounded wait.
    let mut readers_done = 0;
    while readers_done < READERS {
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok("reader") => readers_done += 1,
            Ok(_) => {}
            Err(_) => panic!("readers wedged after the writers finished"),
        }
    }

    let _ = std::fs::remove_dir_all(&dir);
}

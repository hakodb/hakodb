//! The projected point read vs the full point read (issue #630's pushdown
//! evidence).
//!
//! Run from the hakodb root:
//!   cargo run --release --example projected_point_read
//!
//! 20_000 wide documents (8 x 512 B fields). Every measurement pass reads
//! its **own** id range, so no measured read is served by the document
//! cache: each read pays the storage read + the decode - the shape the
//! projection pushdown is about. The full read decodes every field, the
//! projected read decodes only the three small ones.
use std::time::Instant;

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};

const DOCS: usize = 20_000;
/// The ids per pass - the four passes take four disjoint ranges.
const LOOPS: usize = 5_000;

fn main() {
    let dir = std::env::temp_dir().join(format!("hako-projected-read-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");

    for chunk in (0..DOCS).collect::<Vec<_>>().chunks(200) {
        let mut batch = Vec::with_capacity(chunk.len());
        for &i in chunk {
            let mut doc = HakoDoc::default();
            doc.insert("tenant", Value::String(format!("tenant-{}", i % 40)));
            doc.insert("active", Value::Bool(i % 2 == 0));
            doc.insert("extra", Value::Int(i as i64));
            for f in 0..8 {
                doc.insert(format!("pad{f}"), Value::String(format!("{:0512}", i)));
            }
            batch.push(BatchMutation::Put {
                collection: "bench".into(),
                doc_id: format!("b_{i:05}"),
                doc,
            });
        }
        db.write_batch(batch).expect("seed");
    }
    while !db.is_indexes_ready() {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    let measure = |label: &str, projected: bool, base: usize| {
        let started = Instant::now();
        for offset in 0..LOOPS {
            let id = format!("b_{:05}", base + offset);
            if projected {
                let fields = db
                    .get_projected(
                        "bench",
                        &id,
                        &["tenant".to_string(), "active".to_string(), "extra".to_string()],
                    )
                    .expect("get_projected")
                    .expect("the document");
                assert_eq!(fields.len(), 3, "{label}: wrong field count");
            } else {
                let doc = db.get("bench", &id).expect("get").expect("the document");
                assert_eq!(doc.fields.len(), 11, "{label}: wrong field count");
            }
        }
        let secs = started.elapsed().as_secs_f64();
        println!(
            "{label}: {} reads/s ({} loops in {:.3}s)",
            (LOOPS as f64 / secs) as u64,
            LOOPS,
            secs
        );
    };

    // Four disjoint id ranges: every measured read misses the document cache.
    measure("warm full", false, 0);
    measure("warm projected", true, LOOPS);
    measure("full", false, 2 * LOOPS);
    measure("projected", true, 3 * LOOPS);
}

//! Phase 1 gate for #369: v6 field-id documents via the public engine API.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::query::query::Query;
use std::time::Duration;

fn cfg() -> HakoConfig {
    HakoConfig {
        doc_format_v6: true,
        durability_mode: DurabilityMode::Manual,
        background_maintenance: false,
        ..Default::default()
    }
}

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-v6-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&p);
    p
}

#[test]
fn v6_roundtrip_through_engine() {
    let d = dir("engine");
    let mut doc = HakoDoc::default();
    doc.insert("key", Value::String("k1".into()));
    doc.insert("score", Value::Int(7));
    doc.insert("tenant", Value::String("t07".into()));
    {
        let db = Hako::open(&d, cfg()).expect("open");
        db.put("docs", "d1", &doc).expect("put");
        let raw = db.get_raw_bytes("docs", "d1").expect("raw").expect("present");
        assert_eq!(raw[0], 0xF1);
        assert_eq!(raw[1], 8, "storage should write the v8 u16 layout when enabled");
        let got = db.get("docs", "d1").expect("get").expect("present");
        assert_eq!(got.fields, doc.fields);
        assert_eq!(db.get_view("docs", "d1").expect("view").unwrap().get("score"), Some(Value::Int(7)));
        assert!(db.await_quiescent(Duration::from_secs(30)));
    }
    {
        let db = Hako::open(&d, cfg()).expect("reopen");
        let after = db.get("docs", "d1").expect("get after reopen").expect("present");
        assert_eq!(after.fields, doc.fields);
        let rows = db.query(Query::new("docs")).expect("query");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].1.get("key"), Some(&Value::String("k1".into())));
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn v5_default_remains_bitwise_v5() {
    let d = dir("v5");
    let mut doc = HakoDoc::default();
    doc.insert("key", Value::String("k1".into()));
    {
        let db = Hako::open(&d, HakoConfig {
            durability_mode: DurabilityMode::Manual,
            background_maintenance: false,
            ..Default::default()
        }).expect("open");
        db.put("docs", "d1", &doc).expect("put");
        let raw = db.get_raw_bytes("docs", "d1").expect("raw").expect("present");
        assert_eq!(raw[1], 5, "default config must stay v5");
    }
    let _ = std::fs::remove_dir_all(&d);
}

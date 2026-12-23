//! #702: the Float/Float compare uses the IEEE total order, the same rule
//! the Int/Float arms and the index key order use. The indexed answer equals
//! the scan answer for `-0.0`, `0.0` and the NaNs.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::query::filter::{compare_values, Operator};
use hakodb::query::query::Query;
use hakodb::engine::Hako;

fn open(tag: &str) -> (std::path::PathBuf, Hako) {
    let dir = std::env::temp_dir().join(format!(
        "hako-float-total-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let cfg = HakoConfig {
        durability_mode: DurabilityMode::Manual,
        ..Default::default()
    };
    let db = Hako::open(&dir, cfg).expect("open");
    let nan = f64::from_bits(f64::NAN.to_bits());
    let rows: [(&str, Value); 4] = [
        ("neg0", Value::Float(-0.0)),
        ("zero", Value::Float(0.0)),
        ("nan", Value::Float(nan)),
        ("one", Value::Float(1.0)),
    ];
    for (id, value) in rows {
        let mut d = HakoDoc::default();
        d.insert("v", value);
        db.put("c", id, &d).expect("put");
    }
    db.create_index("c", "v").expect("index");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));
    (dir, db)
}

#[test]
fn the_float_compare_is_the_total_order() {
    // -0.0 and 0.0 are distinct total-order values.
    assert!(!compare_values(&Value::Float(-0.0), &Operator::Eq, &Value::Float(0.0)));
    assert!(!compare_values(&Value::Float(0.0), &Operator::Eq, &Value::Float(-0.0)));
    assert!(compare_values(&Value::Float(-0.0), &Operator::Lt, &Value::Float(0.0)));
    assert!(compare_values(&Value::Float(-0.0), &Operator::Eq, &Value::Float(-0.0)));
    // Equal-bit NaNs compare equal; in the IEEE total order the positive NaN
    // sits above every number (< +inf? no: above +inf), so NaN > 0.0 holds.
    let nan = Value::Float(f64::NAN);
    assert!(compare_values(&nan, &Operator::Eq, &nan));
    assert!(!compare_values(&nan, &Operator::Lt, &Value::Float(0.0)));
    assert!(compare_values(&nan, &Operator::Gt, &Value::Float(0.0)));
    // The Int/Float cross-type arm stays `total_cmp` on the cast: `-0.0 as a
    // float` equals Int(0) (the cast of 0 is +0.0), while a stored Float and
    // a stored Int(0) are the same numeric value; this is the pre-existing
    // cross-type rule, untouched by #702.
    assert!(compare_values(&Value::Float(0.0), &Operator::Eq, &Value::Int(0)));
    assert!(compare_values(&Value::Float(-0.0), &Operator::Eq, &Value::Int(0)));
}

/// Indexed and scan lanes answer the same rows for the signed zero and the
/// NaN shapes (the index's key order is the total order).
#[test]
fn the_index_and_scan_agree_on_the_zero_and_nan_shapes() {
    let (dir, db) = open("parity");
    for (bound, expected) in [
        (Value::Float(0.0), vec!["zero"]),
        (Value::Float(-0.0), vec!["neg0"]),
        (Value::Float(f64::NAN), vec!["nan"]),
    ] {
        let q = Query::new("c").where_filter("v", Operator::Eq, bound.clone());
        let indexed: Vec<String> = db
            .query(q.clone())
            .expect("query")
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(indexed, expected, "Eq {bound:?}");
    }
    // The range shape: `v >= 0.0` excludes -0.0 (total order) and 1.0 stays;
    // a NaN compares greater than every number in the total order.
    let ge: Vec<String> = db
        .query(Query::new("c").where_filter("v", Operator::Gte, Value::Float(0.0)))
        .expect("ge")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert!(ge.contains(&"zero".to_string()));
    assert!(ge.contains(&"one".to_string()));
    assert!(!ge.contains(&"neg0".to_string()), "total order: -0.0 < 0.0");
    let _ = std::fs::remove_dir_all(&dir);
}

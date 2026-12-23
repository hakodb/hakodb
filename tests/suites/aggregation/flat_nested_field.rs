//! #681: the flat aggregation reads a nested field through `get_path`, the
//! same rule the grouped fold uses - `SUM(profile.score)` answers the sum,
//! not 0, and flat + grouped agree.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::query::query::{AggregateOp, Query};
use std::sync::Arc;

fn open(tag: &str) -> (std::path::PathBuf, Hako) {
    let dir = std::env::temp_dir().join(format!(
        "hako-flat-nested-{tag}-{}-{}",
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
    for (id, dept, score) in [
        ("u1", "eng", 10i64),
        ("u2", "ops", 20),
        ("u3", "eng", 30),
        ("u4", "ops", 40),
    ] {
        let mut d = HakoDoc::default();
        d.insert("dept", Value::String(dept.into()));
        d.insert(
            "profile",
            Value::Map(vec![(Arc::from("score"), Value::Int(score))]),
        );
        db.put("users", id, &d).expect("put");
    }
    (dir, db)
}

#[test]
fn the_flat_aggregation_reads_the_nested_field() {
    let (dir, db) = open("flat");
    let got = db
        .execute_aggregation(Query::new("users").aggregate(AggregateOp::Sum("profile.score".into())))
        .expect("agg");
    assert_eq!(got.get("sum_profile.score"), Some(&100.0), "10+20+30+40");
    let avg = db
        .execute_aggregation(Query::new("users").aggregate(AggregateOp::Avg("profile.score".into())))
        .expect("avg");
    assert_eq!(avg.get("avg_profile.score"), Some(&25.0));
    let min = db
        .execute_aggregation(Query::new("users").aggregate(AggregateOp::Min("profile.score".into())))
        .expect("min");
    assert_eq!(min.get("min_profile.score"), Some(&10.0));
    let max = db
        .execute_aggregation(Query::new("users").aggregate(AggregateOp::Max("profile.score".into())))
        .expect("max");
    assert_eq!(max.get("max_profile.score"), Some(&40.0));

    // The grouped path answers the same question per group.
    let groups = db
        .execute_grouped_aggregation(
            Query::new("users")
                .group_by("dept")
                .aggregate(AggregateOp::Sum("profile.score".into())),
        )
        .expect("grouped");
    let eng = groups
        .iter()
        .find(|g| matches!(&g.key[0].1, Value::String(s) if s == "eng"))
        .expect("eng");
    let ops = groups
        .iter()
        .find(|g| matches!(&g.key[0].1, Value::String(s) if s == "ops"))
        .expect("ops");
    assert_eq!(eng.values.get("sum_profile.score"), Some(&40.0));
    assert_eq!(ops.values.get("sum_profile.score"), Some(&60.0));
    assert_eq!(
        eng.values["sum_profile.score"] + ops.values["sum_profile.score"],
        100.0,
        "the grouped sums add up to the flat sum"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

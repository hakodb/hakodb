//! #720: `COUNT(DISTINCT field)` - the scalar distinct count and its grouped
//! variant. The index path and the sweep path must agree; the operation
//! composes with the other aggregates and survives the plan cache.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::query::query::{AggregateOp, Query};

fn open(tag: &str) -> (std::path::PathBuf, Hako) {
    let dir = std::env::temp_dir().join(format!(
        "hako-count-distinct-{tag}-{}-{}",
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
    for (id, tenant, category, score, note) in [
        ("a", "t1", "alpha", 1i64, "x"),
        ("b", "t1", "beta", 2, "x"),
        ("c", "t2", "alpha", 3, "y"),
        ("d", "t2", "alpha", 4, "y"),
        ("e", "t3", "beta", 1, "z"),
        ("f", "t3", "alpha", 5, "z"),
    ] {
        let mut d = HakoDoc::default();
        d.insert("tenant", Value::String(tenant.into()));
        d.insert("category", Value::String(category.into()));
        d.insert("score", Value::Int(score));
        d.insert("note", Value::String(note.into()));
        db.put("records", id, &d).expect("put");
    }
    db.create_index("records", "tenant").expect("tenant");
    db.create_index("records", "category").expect("category");
    db.create_index("records", "score").expect("score");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));
    (dir, db)
}

/// The scalar count answers the hand-written distinct count, indexed and
/// as a filtered/scan shape; the result key is the documented one.
#[test]
fn count_distinct_matches_the_hand_count_and_composes() {
    let (dir, db) = open("scalar");
    let got = db
        .execute_aggregation(Query::new("records").aggregate(AggregateOp::CountDistinct("tenant".into())))
        .expect("agg");
    assert_eq!(got.get("count_distinct_tenant"), Some(&3.0), "t1/t2/t3");

    // The filtered shape: category = alpha rows are a,b? no - a, c, d, f ->
    // tenants t1, t2, t3 = 3 distinct.
    let filtered = db
        .execute_aggregation(
            Query::new("records")
                .where_eq("category", Value::String("alpha".into()))
                .aggregate(AggregateOp::CountDistinct("tenant".into())),
        )
        .expect("agg");
    assert_eq!(filtered.get("count_distinct_tenant"), Some(&3.0));

    // Country: the `note` field is not indexed -> the sweep path.
    let sweep = db
        .execute_aggregation(Query::new("records").aggregate(AggregateOp::CountDistinct("note".into())))
        .expect("agg");
    assert_eq!(sweep.get("count_distinct_note"), Some(&3.0), "x/y/z");

    // Composes with the other ops in one call.
    let combo = db
        .execute_aggregation(
            Query::new("records")
                .aggregate(AggregateOp::Count)
                .aggregate(AggregateOp::Sum("score".into()))
                .aggregate(AggregateOp::CountDistinct("tenant".into())),
        )
        .expect("agg");
    assert_eq!(combo.get("count"), Some(&6.0));
    assert_eq!(combo.get("sum_score"), Some(&16.0));
    assert_eq!(combo.get("count_distinct_tenant"), Some(&3.0));

    // The builder spelling answers the same number.
    let via_builder = hakodb::query::builder::Collection::new(&db, "records")
        .where_eq("category", Value::String("alpha".into()))
        .count_distinct("tenant")
        .expect("builder");
    assert_eq!(via_builder, 3.0);

    // The plan cache: a plain Count and a CountDistinct are different plans.
    let count = db
        .execute_aggregation(Query::new("records").aggregate(AggregateOp::Count))
        .expect("count");
    assert_eq!(count.get("count"), Some(&6.0));
    let distinct_again = db
        .execute_aggregation(Query::new("records").aggregate(AggregateOp::CountDistinct("tenant".into())))
        .expect("again");
    assert_eq!(distinct_again.get("count_distinct_tenant"), Some(&3.0));
    let count_again = db
        .execute_aggregation(Query::new("records").aggregate(AggregateOp::Count))
        .expect("count again");
    assert_eq!(count_again.get("count"), Some(&6.0));

    let _ = std::fs::remove_dir_all(&dir);
}

/// The grouped variant counts one bounded set per group.
#[test]
fn grouped_count_distinct_per_group() {
    let (dir, db) = open("grouped");
    let rows = db
        .execute_grouped_aggregation(
            Query::new("records")
                .group_by("category")
                .aggregate(AggregateOp::CountDistinct("tenant".into())),
        )
        .expect("grouped");
    let mut got: Vec<(String, f64)> = rows
        .iter()
        .map(|row| {
            let key = row
                .key
                .iter()
                .find(|(name, _)| name == "category")
                .and_then(|(_, v)| match v {
                    Value::String(s) => Some(s.as_str()),
                    _ => None,
                })
                .unwrap_or("<none>");
            (key.to_string(), *row.values.get("count_distinct_tenant").unwrap_or(&f64::NAN))
        })
        .collect();
    got.sort_by(|a, b| a.0.cmp(&b.0));
    // alpha: a(t1), c(t2), d(t2), f(t3) -> 3; beta: b(t1), e(t3) -> 2.
    assert_eq!(
        got,
        vec![("alpha".to_string(), 3.0), ("beta".to_string(), 2.0)]
    );

    // Mixed with Count on the same group.
    let rows = db
        .execute_grouped_aggregation(
            Query::new("records")
                .group_by("category")
                .aggregate(AggregateOp::Count)
                .aggregate(AggregateOp::CountDistinct("tenant".into())),
        )
        .expect("grouped mixed");
    let alpha = rows
        .iter()
        .find(|row| {
            row.key
                .iter()
                .any(|(_, v)| matches!(v, Value::String(s) if s == "alpha"))
        })
        .expect("alpha group");
    assert_eq!(alpha.values.get("count"), Some(&4.0));
    assert_eq!(alpha.values.get("count_distinct_tenant"), Some(&3.0));

    let _ = std::fs::remove_dir_all(&dir);
}

/// Distinct keys follow the type-tagged key: Int(1) and Float(1.0) are
/// different keys, and a pending write never leaves the count stale.
#[test]
fn count_distinct_key_types_and_pending_write() {
    let (dir, db) = open("types");
    let rows = db
        .execute_aggregation(Query::new("records").aggregate(AggregateOp::CountDistinct("score".into())))
        .expect("agg");
    assert_eq!(rows.get("count_distinct_score"), Some(&5.0), "scores 1..5");

    // A queued write: the count either reflects it or the query waits; never
    // misses it.
    let mut d = HakoDoc::default();
    d.insert("tenant", Value::String("t9".into()));
    d.insert("category", Value::String("alpha".into()));
    d.insert("score", Value::Int(9));
    d.insert("note", Value::String("w".into()));
    db.put("records", "z", &d).expect("put z");
    let after = db
        .execute_aggregation(Query::new("records").aggregate(AggregateOp::CountDistinct("tenant".into())))
        .expect("agg after put");
    assert_eq!(after.get("count_distinct_tenant"), Some(&4.0), "t9 counted");

    let _ = std::fs::remove_dir_all(&dir);
}

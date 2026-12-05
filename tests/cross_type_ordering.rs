//! The cross-type ordering rules (issue #422): a numeric-string bound
//! compares against a stored number in the STORED value's direction.
//!
//! Before the fix the symmetric comparator arm swapped the operands, so
//! every ordering against a stored Int was inverted (a stored `Int(7)`
//! against the bound `"8"` answered `7 >= 8`).
//!
//! The rows are hand-computed and the expectations are pinned per
//! direction; the `Eq`/`Ne` cross-type rules are unchanged.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-crosstype-order-{}-{}-{}",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&p);
    p
}

fn open(path: &std::path::Path) -> Hako {
    let cfg = HakoConfig {
        durability_mode: DurabilityMode::Manual,
        ..Default::default()
    };
    Hako::open(path, cfg).expect("open")
}

/// The data: the same number stored as an Int, a Float and a String.
fn seed(db: &Hako) {
    let rows: Vec<(&str, Value)> = vec![
        ("i5", Value::Int(5)),
        ("i7", Value::Int(7)),
        ("i9", Value::Int(9)),
        ("f7", Value::Float(7.0)),
        ("f9", Value::Float(9.0)),
        ("s7", Value::String("7".into())),
        ("s9", Value::String("9".into())),
    ];
    for (id, score) in rows {
        let mut doc = HakoDoc::default();
        doc.insert("score", score);
        db.put("records", id, &doc).expect("seed");
    }
}

/// The matching ids, sorted (the scan order is not stable across
/// processes).
fn ids(db: &Hako, op: Operator, bound: Value) -> Vec<String> {
    let q = Query::new("records").where_filter("score", op, bound);
    let mut out: Vec<String> = db.query(q).expect("query").into_iter().map(|(id, _)| id).collect();
    out.sort();
    out
}

/// The same, through the projected lane (the harness's lane: the
/// comparator is shared, so the answers must agree).
fn ids_projected(db: &Hako, op: Operator, bound: Value) -> Vec<String> {
    let q = Query::new("records").where_filter("score", op, bound);
    let mut out: Vec<String> = db
        .query_projected(q, &["score".to_string()])
        .expect("projected")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    out.sort();
    out
}

fn sorted(mut v: Vec<&str>) -> Vec<String> {
    v.sort();
    v.into_iter().map(|s| s.to_string()).collect()
}

/// The stored Int against a numeric-string bound: the direction the fix
/// restored.
#[test]
fn a_stored_int_against_a_numeric_string_bound() {
    let d = dir("int");
    let db = open(&d);
    seed(&db);

    // 7 >= "8" is false, 7 <= "8" is true.
    assert_eq!(
        ids(&db, Operator::Gte, Value::String("8".into())),
        sorted(vec!["i9", "f9", "s9"]),
        "gte 8: the rows at 9"
    );
    assert_eq!(
        ids(&db, Operator::Gt, Value::String("8".into())),
        sorted(vec!["i9", "f9", "s9"]),
        "gt 8: the rows at 9"
    );
    assert_eq!(
        ids(&db, Operator::Lte, Value::String("8".into())),
        sorted(vec!["i5", "i7", "f7", "s7"]),
        "lte 8: the rows below 8"
    );
    assert_eq!(
        ids(&db, Operator::Lt, Value::String("8".into())),
        sorted(vec!["i5", "i7", "f7", "s7"]),
        "lt 8: the rows below 8"
    );
    // The bound "7": the equal rows are on the inclusive side only.
    assert_eq!(
        ids(&db, Operator::Gte, Value::String("7".into())),
        sorted(vec!["i7", "i9", "f7", "f9", "s7", "s9"]),
        "gte 7: everything from 7 up"
    );
    assert_eq!(
        ids(&db, Operator::Gt, Value::String("7".into())),
        sorted(vec!["i9", "f9", "s9"]),
        "gt 7: only the rows above 7"
    );
    assert_eq!(
        ids(&db, Operator::Lte, Value::String("7".into())),
        sorted(vec!["i5", "i7", "f7", "s7"]),
        "lte 7: the rows up to 7"
    );
    assert_eq!(
        ids(&db, Operator::Lt, Value::String("7".into())),
        sorted(vec!["i5"]),
        "lt 7: only the row below 7"
    );

    let _ = std::fs::remove_dir_all(&d);
}

/// The stored String against a numeric bound: the direction that was
/// already right - pinned so the fix does not flip it the other way.
#[test]
fn a_stored_string_against_a_numeric_bound() {
    let d = dir("str");
    let db = open(&d);
    seed(&db);

    assert_eq!(
        ids(&db, Operator::Gte, Value::Int(8)),
        sorted(vec!["i9", "f9", "s9"]),
        "gte 8 against a stored string"
    );
    assert_eq!(
        ids(&db, Operator::Lte, Value::Int(8)),
        sorted(vec!["i5", "i7", "f7", "s7"]),
        "lte 8 against a stored string"
    );
    assert_eq!(
        ids(&db, Operator::Gte, Value::Float(8.0)),
        sorted(vec!["i9", "f9", "s9"]),
        "gte 8.0 against a stored string"
    );
    assert_eq!(
        ids(&db, Operator::Lte, Value::Float(8.0)),
        sorted(vec!["i5", "i7", "f7", "s7"]),
        "lte 8.0 against a stored string"
    );

    let _ = std::fs::remove_dir_all(&d);
}

/// The `Eq`/`Ne` cross-type rules are unchanged: a numeric-string bound
/// equals the stored number, and `Ne` excludes exactly those.
#[test]
fn the_eq_and_ne_rules_are_unchanged() {
    let d = dir("eqne");
    let db = open(&d);
    seed(&db);

    assert_eq!(
        ids(&db, Operator::Eq, Value::String("7".into())),
        sorted(vec!["i7", "f7", "s7"]),
        "eq 7: the cross-type equal rows"
    );
    assert_eq!(
        ids(&db, Operator::Ne, Value::String("7".into())),
        sorted(vec!["i5", "i9", "f9", "s9"]),
        "ne 7: everything but the cross-type equal rows"
    );
    assert_eq!(
        ids(&db, Operator::Eq, Value::String("8".into())),
        Vec::<String>::new(),
        "eq 8: nothing"
    );

    let _ = std::fs::remove_dir_all(&d);
}

/// The projected lane answers the same (the comparator is shared).
#[test]
fn the_projected_lane_agrees() {
    let d = dir("projected");
    let db = open(&d);
    seed(&db);

    for (op, bound) in [
        (Operator::Gte, Value::String("8".into())),
        (Operator::Lte, Value::String("8".into())),
        (Operator::Gt, Value::String("7".into())),
        (Operator::Lt, Value::String("7".into())),
        (Operator::Eq, Value::String("7".into())),
        (Operator::Ne, Value::String("7".into())),
    ] {
        assert_eq!(
            ids_projected(&db, op, bound.clone()),
            ids(&db, op, bound.clone()),
            "the projected lane must agree: {op:?} {bound:?}"
        );
    }

    let _ = std::fs::remove_dir_all(&d);
}

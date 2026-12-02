//! #337: the opt-in dense columnar sidecar must return exactly what the pointer
//! path returns, and must invalidate on every write (never serve stale rows).

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako, IndexSchema};
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;
use std::time::Duration;

const COLL: &str = "records";

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-col-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&p);
    p
}

fn doc(i: usize) -> HakoDoc {
    let mut d = HakoDoc::default();
    d.insert("name", Value::String(format!("name-{}", i % 25)));
    d.insert("key", Value::String(format!("k{i:05}")));
    d.insert("score", Value::Int((i % 100) as i64));
    d.insert("tenant", Value::String(format!("t{:02}", i % 30)));
    d.insert("active", Value::Bool(i.is_multiple_of(3)));
    let mut profile = Vec::new();
    profile.push((std::sync::Arc::from("city"), Value::String(format!("c{}", i % 7))));
    d.insert("profile", Value::Map(profile));
    d
}

fn open(dir: &std::path::Path, enabled: bool, n: usize) -> Hako {
    let db = Hako::open(
        dir,
        HakoConfig {
            columnar_sidecar: enabled,
            durability_mode: DurabilityMode::Manual,
            background_maintenance: false,
            ..Default::default()
        },
    )
    .expect("open");
    let batch: Vec<_> = (0..n)
        .map(|i| BatchMutation::Put {
            collection: COLL.to_string(),
            doc_id: format!("k{i:05}"),
            doc: doc(i),
        })
        .collect();
    db.write_batch(batch).expect("seed");
    db.ensure_indexes(&IndexSchema {
        secondary: vec![(COLL.to_string(), "key".into())],
        composite: vec![(COLL.to_string(), vec!["score".into(), "key".into()])],
        fts: vec![],
        vector: vec![],
        tracked: vec![],
    })
    .expect("indexes");
    assert!(db.await_quiescent(Duration::from_secs(30)));
    db
}

fn projected(db: &Hako, q: Query) -> Vec<(String, Vec<(String, String)>)> {
    let fields = q.projection.clone();
    db.query_projected(q, &fields)
        .expect("projected")
        .into_iter()
        .map(|(id, fields)| {
            (
                id,
                fields
                    .into_iter()
                    .map(|(k, v)| (k, format!("{v:?}")))
                    .collect::<Vec<_>>(),
            )
        })
        .collect()
}

#[test]
fn projected_results_match_with_and_without_sidecar() {
    let off = dir("off");
    let on = dir("on");
    let a = open(&off, false, 2000);
    let b = open(&on, true, 2000);

    let queries = vec![
        ("single eq projected", Query::new(COLL)
            .where_eq("name", Value::String("name-7".into()))
            .order_by("key", true)
            .limit(100)
            .select_fields(vec!["key".into(), "score".into()])),
        ("offset", Query::new(COLL)
            .where_eq("name", Value::String("name-7".into()))
            .order_by("key", true)
            .limit(20)
            .offset(50)
            .select_fields(vec!["key".into(), "score".into()])),
        ("descending", Query::new(COLL)
            .where_eq("name", Value::String("name-7".into()))
            .order_by("key", false)
            .limit(20)
            .select_fields(vec!["key".into(), "score".into()])),
        ("other field", Query::new(COLL)
            .where_eq("tenant", Value::String("t07".into()))
            .order_by("key", true)
            .limit(30)
            .select_fields(vec!["key".into(), "score".into()])),
        ("score", Query::new(COLL)
            .where_eq("score", Value::Int(42))
            .order_by("key", true)
            .limit(30)
            .select_fields(vec!["key".into(), "score".into()])),
        ("missing", Query::new(COLL)
            .where_eq("name", Value::String("missing".into()))
            .order_by("key", true)
            .limit(10)
            .select_fields(vec!["key".into(), "score".into()])),
        ("or group", Query::new(COLL)
            .where_eq("tenant", Value::String("t03".into()))
            .or_where("tenant", Operator::Eq, Value::String("t04".into()))
            .order_by("key", true)
            .limit(30)
            .select_fields(vec!["key".into(), "score".into()])),
        ("dotted", Query::new(COLL)
            .where_eq("profile.city", Value::String("c3".into()))
            .order_by("key", true)
            .limit(25)
            .select_fields(vec!["key".into(), "score".into()])),
    ];

    for (label, q) in queries {
        assert_eq!(projected(&a, q.clone()), projected(&b, q.clone()), "mismatch: {label}");
    }

    drop(a);
    drop(b);
    let _ = std::fs::remove_dir_all(&off);
    let _ = std::fs::remove_dir_all(&on);
}

#[test]
fn sidecar_invalidates_on_put_patch_delete() {
    let d = dir("invalidate");
    let db = open(&d, true, 100);

    let q = || {
        Query::new(COLL)
            .where_eq("name", Value::String("name-1".into()))
            .order_by("key", true)
            .limit(50)
            .select_fields(vec!["key".into(), "score".into()])
    };
    let first = projected(&db, q());
    assert_eq!(first.len(), 4, "seed has 4 docs named name-1");

    // A new matching document must appear (sidecar rebuilt, not stale).
    let mut new_doc = HakoDoc::default();
    new_doc.insert("name", Value::String("name-1".into()));
    new_doc.insert("key", Value::String("k99999".into()));
    new_doc.insert("score", Value::Int(7));
    db.put(COLL, "k99999", &new_doc).expect("put new");
    assert_eq!(projected(&db, q()).len(), 5, "put must be visible after rebuild");

    // A patch must change the projected value, not return the old one.
    let mut patched = new_doc.clone();
    patched.insert("score", Value::Int(99));
    db.patch(COLL, "k99999", vec![("score".to_string(), Value::Int(99))]).expect("patch");
    let rows = projected(&db, q());
    assert_eq!(rows.len(), 5);
    assert!(rows.iter().any(|(_, fields)| fields.iter().any(|(k, v)| k == "score" && v == "Int(99)")), "patch must be visible");

    // Delete must remove it entirely.
    db.delete(COLL, "k99999").expect("delete");
    assert_eq!(projected(&db, q()).len(), 4, "delete must be visible");

    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

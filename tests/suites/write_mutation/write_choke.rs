//! Regression (issue #797): one pre-write admission + mutation-resolution
//! stage in front of `write_batch_internal`.
//!
//! * every public write entry point honours the read-only flag, the generic
//!   `Batch` rule and the operation's own `Put`/`Delete` rule before any
//!   state change (including local-only marks);
//! * a where-mutation with `ORDER BY`/`LIMIT`/`OFFSET` picks the same row
//!   page the query lane does instead of truncating an unordered index set.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{AccessOp, BatchMutation, Hako, SecurityRule};
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;
use std::time::{Duration, Instant};

fn temp_dir_named(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "hako-choke-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn temp_db(tag: &str) -> (Hako, std::path::PathBuf) {
    let dir = temp_dir_named(tag);
    let cfg = HakoConfig {
        durability_mode: DurabilityMode::Manual,
        ..Default::default()
    };
    (Hako::open(&dir, cfg).expect("open"), dir)
}

fn doc(v: i64) -> HakoDoc {
    let mut d = HakoDoc::default();
    d.insert("v", Value::Int(v));
    d.insert("tag", Value::String("a".into()));
    d
}

fn q() -> Query {
    Query::new("c").where_filter("tag", Operator::Eq, Value::String("a".into()))
}

#[test]
fn read_only_blocks_every_public_write_before_any_state_change() {
    let (db, dir) = temp_db("readonly");
    db.put("c", "seed", &doc(0)).expect("seed");
    db.set_read_only(true);

    assert!(db.put("c", "k", &doc(1)).is_err());
    assert!(db.put_owned("c", "k", doc(1)).is_err());
    assert!(db.delete("c", "seed").is_err());
    assert!(db.delete_force("c", "seed").is_err());
    assert!(db.delete_local("c", "seed").is_err(), "read-only must refuse delete_local");
    assert!(!db.is_local_only("c", "seed"), "denied delete_local must not leave a mark");
    assert!(db.delete_where(q()).is_err());
    assert!(db.delete_where_hard(q()).is_err());
    assert!(db.delete_where_local(q()).is_err());
    assert!(db.delete_ids_local("c", &["seed".to_string()]).is_err());
    assert!(!db.is_local_only("c", "seed"), "denied delete_ids_local must not leave a mark");
    assert!(db.patch("c", "seed", vec![("v".into(), Value::Int(9))]).is_err());
    assert!(db.patch_where(q(), vec![("v".into(), Value::Int(9))]).is_err());
    assert!(db
        .collection("c")
        .all()
        .patch(vec![("v".into(), Value::Int(9))])
        .is_err());
    assert!(db.collection("c").all().delete().is_err());
    assert!(db
        .upsert("c", "tag", "u1", vec![("tag".into(), Value::String("a".into()))])
        .is_err());
    assert!(db
        .upsert_batch(
            "c",
            "tag",
            vec![("u1".into(), vec![("tag".into(), Value::String("a".into()))])],
        )
        .is_err());
    assert!(db
        .write_batch(vec![BatchMutation::Put {
            collection: "c".into(),
            doc_id: "k".into(),
            doc: doc(1),
        }])
        .is_err());
    assert!(db
        .put_nested_document("p", "id", "sub", "s1", &doc(1))
        .is_err());
    assert!(db
        .put_subdocument("p", "id", "sub", "s1", &doc(1))
        .is_err());
    assert!(db.delete_nested_document("p", "id", "sub", "s1").is_err());

    let mut tx = db.begin_serializable_transaction();
    tx.put("c", "k", doc(1));
    assert!(tx.commit(&db).is_err());
    assert!(db.get("c", "k").expect("get").is_none());
    assert_eq!(db.query(Query::new("c")).expect("query").len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn per_operation_access_rules_gate_without_state_change() {
    let (db, dir) = temp_db("access");
    db.put("c", "seed", &doc(0)).expect("seed");
    db.set_security_rules(vec![SecurityRule {
        collection_prefix: "c".into(),
        op: AccessOp::Put,
        allow: false,
    }]);
    // Put denied: puts, patches and upserts refuse.
    assert!(db.put("c", "k", &doc(1)).is_err());
    assert!(db.put_owned("c", "k", doc(1)).is_err());
    assert!(db.patch("c", "seed", vec![("v".into(), Value::Int(2))]).is_err());
    assert!(db.patch_where(q(), vec![("v".into(), Value::Int(2))]).is_err());
    assert!(db
        .upsert("c", "tag", "u1", vec![("tag".into(), Value::String("a".into()))])
        .is_err());
    assert!(db
        .upsert_batch(
            "c",
            "tag",
            vec![("u1".into(), vec![("tag".into(), Value::String("a".into()))])],
        )
        .is_err());
    assert!(db.write_batch(vec![BatchMutation::Put {
        collection: "c".into(),
        doc_id: "k".into(),
        doc: doc(1),
    }])
    .is_err());
    let mut tx = db.begin_serializable_transaction();
    tx.put("c", "k", doc(1));
    assert!(tx.commit(&db).is_err());
    assert!(db.get("c", "k").expect("get").is_none());

    // Deletes stay allowed under a Put-only rule.
    assert_eq!(db.delete_where(q()).expect("delete"), 1);

    // Delete denied: puts stay allowed, every delete entry refuses.
    db.set_security_rules(vec![SecurityRule {
        collection_prefix: "c".into(),
        op: AccessOp::Delete,
        allow: false,
    }]);
    db.put("c", "seed", &doc(0)).expect("put allowed");
    assert!(db.delete("c", "seed").is_err());
    assert!(db.delete_force("c", "seed").is_err());
    assert!(db.delete_where(q()).is_err());
    assert!(db.delete_where_hard(q()).is_err());
    assert!(db.delete_where_local(q()).is_err());
    assert!(db.delete_ids_local("c", &["seed".into()]).is_err());
    assert!(!db.is_local_only("c", "seed"));
    assert!(db.get("c", "seed").expect("get").is_some());
    let mut tx = db.begin_serializable_transaction();
    tx.delete("c", "seed");
    assert!(tx.commit(&db).is_err());
    assert!(db.get("c", "seed").expect("get").is_some());

    // Batch denied: all mutations refuse (the #706 contract).
    db.set_security_rules(vec![SecurityRule {
        collection_prefix: "c".into(),
        op: AccessOp::Batch,
        allow: false,
    }]);
    assert!(db.put("c", "x", &doc(1)).is_err());
    assert!(db.delete("c", "seed").is_err());
    assert!(db.patch("c", "seed", vec![("v".into(), Value::Int(2))]).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn hql_nested_and_transactions_honor_admission() {
    let (db, dir) = temp_db("hql");
    db.put("c", "seed", &doc(0)).expect("seed");

    // Read-only: HQL writes refuse before any change.
    db.set_read_only(true);
    let params = hakodb::hql::HqlParams::new();
    assert!(db
        .hql("INSERT INTO c ID 'h1' VALUES {tag: 'a', v: 1}", &params)
        .is_err());
    assert!(db
        .hql("UPDATE c SET v = 2 WHERE tag = 'a'", &params)
        .is_err());
    assert!(db.hql("DELETE FROM c WHERE tag = 'a'", &params).is_err());
    db.set_read_only(false);

    // Put-denied collection: HQL insert/update and nested put refuse.
    db.set_security_rules(vec![SecurityRule {
        collection_prefix: "c".into(),
        op: AccessOp::Put,
        allow: false,
    }]);
    assert!(db
        .hql("INSERT INTO c ID 'h1' VALUES {tag: 'a', v: 1}", &params)
        .is_err());
    assert!(db
        .hql("UPDATE c SET v = 2 WHERE tag = 'a'", &params)
        .is_err());
    assert!(db
        .put_nested_document("c", "id", "sub", "s1", &doc(1))
        .is_err());
    // Delete is still allowed under the Put-only rule.
    assert!(db.hql("DELETE FROM c WHERE tag = 'a'", &params).is_ok());

    // Delete-denied collection: HQL and nested delete refuse.
    db.set_security_rules(vec![SecurityRule {
        collection_prefix: "c".into(),
        op: AccessOp::Delete,
        allow: false,
    }]);
    db.put("c", "seed2", &doc(0)).expect("put allowed");
    assert!(db.hql("DELETE FROM c WHERE tag = 'a'", &params).is_err());
    assert!(db.delete_nested_document("c", "id", "sub", "s1").is_err());
    assert!(db.get("c", "seed2").expect("get").is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn denied_and_allowed_writes_audit_once_when_enabled() {
    let dir = temp_dir_named("audit");
    std::fs::create_dir_all(&dir).expect("mkdir");
    let cfg = HakoConfig {
        durability_mode: DurabilityMode::Manual,
        enable_audit_log: true,
        audit_log_path: Some(dir.join("audit.log").to_string_lossy().to_string()),
        ..Default::default()
    };
    let db = Hako::open(&dir, cfg).expect("open");
    db.set_security_rules(vec![SecurityRule {
        collection_prefix: "secret".into(),
        op: AccessOp::Put,
        allow: false,
    }]);
    assert!(db.put("secret", "k", &doc(1)).is_err());
    db.put("c", "k", &doc(1)).expect("put");

    // The audit drain runs on the 500ms system tick.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut entries = db.audit_entries();
    while Instant::now() < deadline {
        let denied_ok = entries.iter().any(|e| e.collection == "secret" && !e.ok);
        let allowed_ok = entries.iter().any(|e| e.collection == "c" && e.ok);
        if denied_ok && allowed_ok {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
        entries = db.audit_entries();
    }
    let denied = entries
        .iter()
        .filter(|e| e.collection == "secret" && !e.ok)
        .collect::<Vec<_>>();
    assert_eq!(denied.len(), 1, "one denied audit entry: {entries:?}");
    assert_eq!(denied[0].op, AccessOp::Put);
    let allowed = entries
        .iter()
        .filter(|e| e.collection == "c" && e.ok)
        .collect::<Vec<_>>();
    assert_eq!(allowed.len(), 1, "one allowed Put audit entry: {entries:?}");
    assert_eq!(allowed[0].op, AccessOp::Put);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn where_mutation_with_order_and_limit_targets_the_ordered_page() {
    let (db, dir) = temp_db("page");
    for i in 0..20 {
        db.put("c", &format!("k{i:02}"), &doc(i)).expect("put");
    }
    db.create_index("c", "tag").expect("index");
    assert!(db.await_quiescent(Duration::from_secs(30)));

    // The query lane's page for ORDER BY v ASC LIMIT 3 over tag = 'a'.
    let page: Vec<String> = db
        .query(q().order_by("v", true).limit(3))
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(page, vec!["k00", "k01", "k02"]);

    // The mutation hits the same page, not an arbitrary 3-id index set.
    let patched = db
        .patch_where(
            q().order_by("v", true).limit(3),
            vec![("v".into(), Value::Int(100))],
        )
        .expect("patch_where");
    assert_eq!(patched, 3);
    for id in &page {
        let got = db.get("c", id).expect("get").expect("row");
        assert_eq!(got.get("v"), Some(&Value::Int(100)), "{id} patched");
    }
    for i in 3..20 {
        let got = db.get("c", &format!("k{i:02}")).expect("get").expect("row");
        assert_eq!(got.get("v"), Some(&Value::Int(i as i64)), "k{i:02} untouched");
    }

    // Same for delete_where with OFFSET + LIMIT: compare against the
    // query lane's page over the current rows (k00..k02 now sit at v=100).
    let delete_page: Vec<String> = db
        .query(q().order_by("v", true).offset(3).limit(2))
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(delete_page.len(), 2);
    let deleted = db
        .delete_where_hard(q().order_by("v", true).offset(3).limit(2))
        .expect("delete");
    assert_eq!(deleted, 2);
    let remaining: Vec<String> = db
        .query(Query::new("c"))
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    for id in &delete_page {
        assert!(!remaining.contains(id), "{id} deleted: {remaining:?}");
    }
    assert!(remaining.contains(&"k00".to_string()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// #808: with no ORDER BY the mutation's limit/offset page is defined over
/// the matched set in ascending document id order (index lane) instead of a
/// full collection scan; the ordered case above still takes the query lane.
#[test]
fn where_mutation_without_order_pages_the_sorted_id_match_set() {
    let (db, dir) = temp_db("unordered-page");
    for i in 0..20 {
        db.put("c", &format!("k{i:02}"), &doc(i)).expect("put");
    }
    db.create_index("c", "tag").expect("index");
    assert!(db.await_quiescent(Duration::from_secs(30)));

    // patch_where limit 3 over tag='a', no ORDER BY: the three lowest ids.
    let patched = db
        .patch_where(q().limit(3), vec![("v".into(), Value::Int(100))])
        .expect("patch_where");
    assert_eq!(patched, 3);
    for i in 0..20 {
        let got = db.get("c", &format!("k{i:02}")).expect("get").expect("row");
        let want = if i < 3 { 100 } else { i as i64 };
        assert_eq!(got.get("v"), Some(&Value::Int(want)), "k{i:02} value");
    }

    // delete_where_hard offset 3 limit 2, no ORDER BY: k03, k04.
    let deleted = db
        .delete_where_hard(q().offset(3).limit(2))
        .expect("delete");
    assert_eq!(deleted, 2);
    for i in 0..20 {
        let present = db.get("c", &format!("k{i:02}")).expect("get").is_some();
        assert_eq!(present, !(3..5).contains(&i), "k{i:02} presence");
    }
    // The deletes queue index ops; the index lane (and its defined sorted-id
    // page) answers only once the pending overlay is drained. The scan
    // fallback has no order contract of its own.
    assert!(db.await_quiescent(Duration::from_secs(30)));

    // The page still matches plain `query()`'s row set sliced to the same
    // sorted-id page (no order contract: both are deterministic by id here).
    let all: Vec<String> = db
        .query(Query::new("c").order_by("id", true))
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let patched2 = db
        .patch_where(q().offset(2).limit(2), vec![("v".into(), Value::Int(200))])
        .expect("patch_where");
    assert_eq!(patched2, 2);
    let expect_patched = &all[2..4];
    for id in expect_patched {
        let got = db.get("c", id).expect("get").expect("row");
        assert_eq!(got.get("v"), Some(&Value::Int(200)), "{id} patched");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// #808 follow-up: the sorted posting union dedupes duplicate IN values and
/// intersects multiple filters in doc-id order before paging.
#[test]
fn where_mutation_sorted_union_dedupes_and_intersects_filters() {
    let (db, dir) = temp_db("sorted-union");
    for i in 0..10 {
        db.put("c", &format!("k{i:02}"), &doc(i)).expect("put");
    }
    db.create_index("c", "tag").expect("tag index");
    db.create_index("c", "v").expect("v index");
    assert!(db.await_quiescent(Duration::from_secs(30)));

    let query = Query::new("c")
        .where_filter(
            "tag",
            Operator::In,
            Value::Array(vec![
                Value::String("a".into()),
                Value::String("a".into()),
            ]),
        )
        .where_filter(
            "v",
            Operator::In,
            Value::Array(vec![Value::Int(1), Value::Int(2), Value::Int(3)]),
        )
        .offset(1)
        .limit(1);
    let patched = db
        .patch_where(query, vec![("v".into(), Value::Int(99))])
        .expect("patch_where");
    assert_eq!(patched, 1);
    for i in 0..10 {
        let got = db.get("c", &format!("k{i:02}")).expect("get").expect("row");
        let want = if i == 2 { 99 } else { i as i64 };
        assert_eq!(got.get("v"), Some(&Value::Int(want)), "k{i:02}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// #808: single upsert answers the same as `upsert_batch` (outcome, stored
/// fields, no duplicates) over index and scan lanes.
#[test]
fn single_upsert_matches_batch_after_the_fast_path() {
    let (db, dir) = temp_db("upsert-parity");
    db.create_index("c", "tag").expect("index");
    let outcome = db
        .upsert("c", "tag", "u1", vec![("tag".into(), Value::String("a".into())), ("v".into(), Value::Int(1))])
        .expect("insert upsert");
    assert!(outcome.inserted);
    assert_eq!(outcome.doc_id, "u1");
    let outcome = db
        .upsert("c", "tag", "u2", vec![("tag".into(), Value::String("a".into())), ("v".into(), Value::Int(2))])
        .expect("update upsert");
    assert!(!outcome.inserted);
    assert_eq!(outcome.doc_id, "u1");
    let got = db.get("c", "u1").expect("get").expect("row");
    assert_eq!(got.get("v"), Some(&Value::Int(2)));
    assert!(db.get("c", "u2").expect("get").is_none(), "no duplicate row");

    // Missing conflict field keeps the shared message; ambiguous target errors.
    let err = db
        .upsert("c", "tag", "u3", vec![("v".into(), Value::Int(3))])
        .expect_err("missing conflict field");
    assert!(err.to_string().contains("not among the written fields"), "{err}");
    db.put("c", "a2", &doc(9)).expect("put second a");
    let err = db
        .upsert("c", "tag", "u3", vec![("tag".into(), Value::String("a".into()))])
        .expect_err("ambiguous target");
    assert!(err.to_string().contains("matches more than one document"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

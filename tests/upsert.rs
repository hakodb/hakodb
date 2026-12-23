//! #689: the engine's upsert by conflict target.
//!
//! Write the document, or update the one that holds the conflict target's
//! value: the engine resolves the key (one query - the index when there is
//! one), then writes once (the engine's own batch). The outcome says which
//! branch ran.
//!
//! The refusals are the point of the shape: an ambiguous conflict target, a
//! taken id and a conflict field that is not written all **fail loudly** -
//! never a silently wrong document.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::error::ErrorKind;
use hakodb::query::query::Query;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-upsert-{}-{}-{}",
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

fn open(tag: &str) -> Hako {
    let cfg = HakoConfig {
        durability_mode: DurabilityMode::Manual,
        ..Default::default()
    };
    Hako::open(dir(tag), cfg).expect("open")
}

fn s(v: &str) -> Value {
    Value::String(v.into())
}

fn fields(pairs: &[(&str, Value)]) -> Vec<(String, Value)> {
    pairs
        .iter()
        .map(|(name, value)| (name.to_string(), value.clone()))
        .collect()
}

fn seed(db: &Hako, id: &str, email: &str, name: &str) {
    let mut doc = HakoDoc::default();
    doc.insert("email", s(email));
    doc.insert("name", s(name));
    doc.insert("city", s("paris"));
    db.put("users", id, &doc).expect("put");
}

/// The collection's documents - the id and the sorted field list (the map's
/// own order is not the engine's answer).
fn dump(db: &Hako) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = db
        .query(Query::new("users"))
        .expect("query")
        .into_iter()
        .map(|(id, doc)| {
            let mut fields: Vec<String> = doc
                .fields
                .iter()
                .map(|(name, value)| format!("{name}={value:?}"))
                .collect();
            fields.sort();
            (id, fields.join(","))
        })
        .collect();
    out.sort();
    out
}

/// The hand-written read-then-write - the SDK's own equivalent today: a
/// query for the conflict target, then a put or a patch.
fn manual_upsert(
    db: &Hako,
    conflict_field: &str,
    doc_id: &str,
    fields: &[(String, Value)],
) -> (String, bool) {
    let value = fields
        .iter()
        .find(|(name, _)| name == conflict_field)
        .expect("the conflict field")
        .1
        .clone();
    let mut query = Query::new("users");
    query = query.where_eq(conflict_field, value);
    let ids: Vec<String> = db
        .query(query)
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    match ids.as_slice() {
        [matched] => {
            db.patch("users", matched, fields.to_vec()).expect("patch");
            (matched.clone(), false)
        }
        [] => {
            let mut doc = HakoDoc::default();
            for (name, value) in fields {
                doc.insert(name, value.clone());
            }
            db.put("users", doc_id, &doc).expect("put");
            (doc_id.to_string(), true)
        }
        _ => panic!("the conflict target must identify one document"),
    }
}

/// The conflict target is free: the document is **inserted** under the given
/// id.
#[test]
fn the_upsert_inserts_when_the_conflict_target_is_free() {
    let db = open("insert");
    let outcome = db
        .upsert(
            "users",
            "email",
            "u1",
            fields(&[("email", s("a@b")), ("name", s("alice"))]),
        )
        .expect("upsert");
    assert!(outcome.inserted, "the insert branch");
    assert_eq!(outcome.doc_id, "u1");
    let doc = db.get("users", "u1").expect("get").expect("the document");
    assert_eq!(doc.get_path("email").cloned(), Some(s("a@b")));
    assert_eq!(doc.get_path("name").cloned(), Some(s("alice")));
}

/// The conflict target is taken: the matched document is **updated** (the
/// fields are merged - the unnamed ones survive) and its id is kept.
#[test]
fn the_upsert_updates_the_matched_document() {
    let db = open("update");
    seed(&db, "existing", "a@b", "alice");

    let outcome = db
        .upsert(
            "users",
            "email",
            "other-id",
            fields(&[("email", s("a@b")), ("name", s("alice2"))]),
        )
        .expect("upsert");
    assert!(!outcome.inserted, "the update branch");
    assert_eq!(outcome.doc_id, "existing", "the matched document's id is kept");

    let doc = db.get("users", "existing").expect("get").expect("the document");
    assert_eq!(doc.get_path("name").cloned(), Some(s("alice2")), "the named field");
    assert_eq!(doc.get_path("city").cloned(), Some(s("paris")), "the unnamed field survives");
    assert!(
        db.get("users", "other-id").expect("get").is_none(),
        "the given id is not used on the update branch"
    );
}

/// The differential: the upsert answers the same document - and the same
/// outcome - as the hand-written read-then-write, on both branches.
#[test]
fn the_upsert_answers_the_same_as_the_hand_written_read_then_write() {
    let engine = open("differential-engine");
    let manual = open("differential-manual");
    for db in [&engine, &manual] {
        seed(db, "u1", "a@b", "alice");
        seed(db, "u2", "c@d", "carol");
    }

    // The insert branch: the conflict target is free.
    let written = fields(&[("email", s("new@b")), ("name", s("dave"))]);
    let a = engine.upsert("users", "email", "u3", written.clone()).expect("upsert");
    let b = manual_upsert(&manual, "email", "u3", &written);
    assert_eq!((a.doc_id, a.inserted), (b.0, b.1), "the same outcome");
    assert_eq!(dump(&engine), dump(&manual), "the same documents");

    // The update branch: the conflict target is taken.
    let written = fields(&[("email", s("a@b")), ("name", s("alice2"))]);
    let a = engine.upsert("users", "email", "u4", written.clone()).expect("upsert");
    let b = manual_upsert(&manual, "email", "u4", &written);
    assert_eq!((a.doc_id, a.inserted), (b.0, b.1), "the same outcome");
    assert_eq!(dump(&engine), dump(&manual), "the same documents");
}

/// The index lane: with a secondary index on the conflict field the upsert
/// answers the same (the lookup is the index's point lookup).
#[test]
fn the_upsert_answers_the_same_over_the_index_lane() {
    let db = open("indexed");
    db.create_index("users", "email").expect("index");
    seed(&db, "u1", "a@b", "alice");

    let outcome = db
        .upsert(
            "users",
            "email",
            "other-id",
            fields(&[("email", s("a@b")), ("name", s("alice2"))]),
        )
        .expect("upsert");
    assert!(!outcome.inserted);
    assert_eq!(outcome.doc_id, "u1");
    let doc = db.get("users", "u1").expect("get").expect("the document");
    assert_eq!(doc.get_path("name").cloned(), Some(s("alice2")));
}

/// The index is created **after** the write: the backfill is in flight and
/// the index answers a partial match set - the upsert must not read the
/// stale "no match" and insert a **duplicate**.
#[test]
fn the_upsert_does_not_duplicate_while_the_index_backfills() {
    let db = open("backfill");
    seed(&db, "u1", "a@b", "alice");
    db.create_index("users", "email").expect("index");

    let outcome = db
        .upsert(
            "users",
            "email",
            "u2",
            fields(&[("email", s("a@b")), ("name", s("alice2"))]),
        )
        .expect("upsert");
    assert!(!outcome.inserted, "the matched document is updated");
    assert_eq!(outcome.doc_id, "u1");

    let ids: Vec<String> = db
        .query(Query::new("users"))
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(ids.len(), 1, "no duplicate: {ids:?}");
}

/// #711: the sequential upsert loop - every call writes, so every call
/// leaves an index op queued behind the index worker. The resolution must
/// stay exact: the queued writes are folded into the index answer, so the
/// match is still found (no duplicate) and the update branch runs.
#[test]
fn the_sequential_upsert_finds_the_match_behind_the_queued_writes() {
    let db = open("sequential");
    db.create_index("users", "email").expect("index");
    for i in 0..20 {
        seed(&db, &format!("u{i}"), &format!("u{i}@b"), "alice");
    }
    // The index is ready: the backfill is done.
    assert!(
        db.await_quiescent(std::time::Duration::from_secs(10)),
        "the index must settle"
    );

    for i in 0..20 {
        let outcome = db
            .upsert(
                "users",
                "email",
                &format!("other-{i}"),
                fields(&[("email", s(&format!("u{i}@b"))), ("name", s("alice2"))]),
            )
            .expect("upsert");
        assert!(!outcome.inserted, "the matched document is updated");
        assert_eq!(outcome.doc_id, format!("u{i}"), "the matched document's id is kept");
    }

    // No duplicate: the collection still holds the twenty documents.
    let ids: Vec<String> = db
        .query(Query::new("users"))
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(ids.len(), 20, "no duplicate: {ids:?}");
}

/// The id is already taken while the conflict target does not match: the
/// insert would **replace** that document - the upsert refuses, loudly.
#[test]
fn the_upsert_refuses_to_replace_a_document_under_another_id() {
    let db = open("id-taken");
    seed(&db, "u1", "other@b", "bob");

    let err = db
        .upsert(
            "users",
            "email",
            "u1",
            fields(&[("email", s("a@b")), ("name", s("alice"))]),
        )
        .expect_err("the insert would replace the document");
    assert!(err.to_string().contains("already exists"), "{err}");
    let doc = db.get("users", "u1").expect("get").expect("the document");
    assert_eq!(doc.get_path("name").cloned(), Some(s("bob")), "the document survives");
}

/// The conflict target does not identify a document: the upsert refuses.
#[test]
fn the_upsert_refuses_an_ambiguous_conflict_target() {
    let db = open("ambiguous");
    seed(&db, "u1", "a@b", "alice");
    seed(&db, "u2", "a@b", "alice2");

    let err = db
        .upsert("users", "email", "u3", fields(&[("email", s("a@b"))]))
        .expect_err("the conflict target does not identify a document");
    assert!(err.to_string().contains("more than one document"), "{err}");
    assert!(
        db.get("users", "u3").expect("get").is_none(),
        "nothing was written"
    );
}

/// The conflict target's value is unknown: the field is not among the
/// written fields - the upsert refuses.
#[test]
fn the_upsert_refuses_a_conflict_field_that_is_not_written() {
    let db = open("not-written");
    let err = db
        .upsert("users", "email", "u1", fields(&[("name", s("alice"))]))
        .expect_err("the conflict target's value is unknown");
    assert!(err.to_string().contains("not among the written fields"), "{err}");
    assert!(
        db.get("users", "u1").expect("get").is_none(),
        "nothing was written"
    );
}

/// The conflict target is a **top-level** field: a nested one is refused.
#[test]
fn the_upsert_refuses_a_nested_conflict_field() {
    let db = open("nested");
    let err = db
        .upsert(
            "users",
            "profile.email",
            "u1",
            fields(&[("profile.email", s("a@b"))]),
        )
        .expect_err("the conflict target must be top-level");
    assert!(err.to_string().contains("top-level"), "{err}");
}

/// The uniqueness gate applies as it does to every write: the update branch
/// re-claims the **same** document's tuple (a rewrite - allowed), while a
/// second document claiming the tuple is refused by the admission gate.
#[test]
fn the_upsert_runs_under_the_unique_index_gate() {
    let db = open("unique");
    db.create_composite_index_ex(
        "users",
        vec![(
            "email".into(),
            hakodb::index::composite::definition::SortDirection::Asc,
        )],
        true,
        false,
        None,
    )
    .expect("the unique index");

    // The insert branch: the tuple is free.
    let outcome = db
        .upsert(
            "users",
            "email",
            "u1",
            fields(&[("email", s("a@b")), ("name", s("alice"))]),
        )
        .expect("upsert");
    assert!(outcome.inserted);

    // The update branch: the same document re-claims its own tuple - a
    // rewrite, not a new claim.
    let outcome = db
        .upsert(
            "users",
            "email",
            "u2",
            fields(&[("email", s("a@b")), ("name", s("alice2"))]),
        )
        .expect("upsert");
    assert!(!outcome.inserted);
    assert_eq!(outcome.doc_id, "u1");

    // A different document claiming the tuple: the gate refuses.
    let mut doc = HakoDoc::default();
    doc.insert("email", s("a@b"));
    let err = db.put("users", "u3", &doc).expect_err("the gate refuses");
    assert!(matches!(err.kind(), ErrorKind::UniqueViolation), "{err:?}");
}

/// The conflict target's value is not a string: the lookup keys on the
/// value's own shape.
#[test]
fn the_upsert_works_on_a_numeric_conflict_target() {
    let db = open("numeric");
    let mut doc = HakoDoc::default();
    doc.insert("serial", Value::Int(42));
    db.put("things", "t1", &doc).expect("put");

    let outcome = db
        .upsert(
            "things",
            "serial",
            "t2",
            fields(&[("serial", Value::Int(42)), ("name", s("thing"))]),
        )
        .expect("upsert");
    assert!(!outcome.inserted);
    assert_eq!(outcome.doc_id, "t1");
    let doc = db.get("things", "t1").expect("get").expect("the document");
    assert_eq!(doc.get_path("name").cloned(), Some(s("thing")));
}

/// #701: the conflict target's value may carry a **different numeric
/// spelling** than the stored document (`Int(42)` stored, `Float(42.0)`
/// written). The compare joins the numeric types, so the upsert must
/// update the matched document - over the **index lane** too. The index's
/// keys are type-tagged, so a lane that probes only the bound's own key
/// answers "no match" and writes a **duplicate**.
#[test]
fn the_upsert_matches_the_cross_type_numeric_conflict_target() {
    let db = open("cross-type");
    db.create_index("things", "serial").expect("index");
    let mut doc = HakoDoc::default();
    doc.insert("serial", Value::Int(42));
    db.put("things", "t1", &doc).expect("put");
    assert!(
        db.await_quiescent(std::time::Duration::from_secs(30)),
        "the index is ready"
    );

    let outcome = db
        .upsert(
            "things",
            "serial",
            "t2",
            fields(&[("serial", Value::Float(42.0)), ("name", s("thing"))]),
        )
        .expect("upsert");
    assert!(!outcome.inserted, "the matched document is updated");
    assert_eq!(outcome.doc_id, "t1");
    let ids: Vec<String> = db
        .query(Query::new("things"))
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(ids.len(), 1, "no duplicate: {ids:?}");
}

/// #701: the index lane and the scan lane must answer the **same** - the
/// upsert's answer may not depend on whether the conflict field carries an
/// index.
#[test]
fn the_upsert_answers_the_same_over_the_index_and_the_scan_lane() {
    let rows = fields(&[("serial", Value::Float(42.0)), ("name", s("thing"))]);

    let indexed = open("cross-type-indexed");
    indexed.create_index("things", "serial").expect("index");
    let mut doc = HakoDoc::default();
    doc.insert("serial", Value::Int(42));
    indexed.put("things", "t1", &doc).expect("put");
    assert!(indexed.await_quiescent(std::time::Duration::from_secs(30)));
    let over_index = indexed
        .upsert("things", "serial", "t2", rows.clone())
        .expect("upsert");

    let scan = open("cross-type-scan");
    let mut doc = HakoDoc::default();
    doc.insert("serial", Value::Int(42));
    scan.put("things", "t1", &doc).expect("put");
    let over_scan = scan
        .upsert("things", "serial", "t2", rows.clone())
        .expect("upsert");

    assert_eq!(over_index.inserted, over_scan.inserted, "the same branch");
    assert_eq!(over_index.doc_id, over_scan.doc_id, "the same document");
    let indexed_ids: Vec<String> = indexed
        .query(Query::new("things"))
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let scan_ids: Vec<String> = scan
        .query(Query::new("things"))
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(indexed_ids, scan_ids, "the same documents");
}

// --- #690: the batch upsert ---

/// #690: the batch upsert answers the same documents - and the same
/// outcomes - as the per-row upserts (the differential).
#[test]
fn the_batch_upsert_answers_the_same_as_the_per_row_upserts() {
    let engine = open("batch-differential-engine");
    let manual = open("batch-differential-manual");
    for db in [&engine, &manual] {
        seed(db, "u1", "a@b", "alice");
        seed(db, "u2", "c@d", "carol");
    }

    let batch = vec![
        (
            "u3".to_string(),
            fields(&[("email", s("new@b")), ("name", s("dave"))]),
        ),
        (
            "u4".to_string(),
            fields(&[("email", s("a@b")), ("name", s("alice2"))]),
        ),
        (
            "u5".to_string(),
            fields(&[("email", s("c@d")), ("name", s("carol2"))]),
        ),
    ];
    let outcomes = engine
        .upsert_batch("users", "email", batch.clone())
        .expect("batch upsert");
    let manual_outcomes: Vec<(String, bool)> = batch
        .iter()
        .map(|(id, fields)| {
            let outcome = manual.upsert("users", "email", id, fields.clone()).expect("upsert");
            (outcome.doc_id, outcome.inserted)
        })
        .collect();
    let batch_outcomes: Vec<(String, bool)> = outcomes
        .iter()
        .map(|outcome| (outcome.doc_id.clone(), outcome.inserted))
        .collect();
    assert_eq!(batch_outcomes, manual_outcomes, "the same outcomes");
    assert_eq!(dump(&engine), dump(&manual), "the same documents");
}

/// #690: the rows that share a conflict value are decided **together** - a
/// free value lands in ONE document (the first row's id), a taken value
/// updates the one document (the last row wins).
#[test]
fn the_batch_upsert_merges_the_rows_that_share_a_conflict_value() {
    let db = open("batch-merge");
    seed(&db, "existing", "a@b", "alice");

    let outcomes = db
        .upsert_batch(
            "users",
            "email",
            vec![
                (
                    "u1".to_string(),
                    fields(&[("email", s("free@b")), ("name", s("first"))]),
                ),
                (
                    "u2".to_string(),
                    fields(&[("email", s("free@b")), ("name", s("second"))]),
                ),
                (
                    "u3".to_string(),
                    fields(&[("email", s("a@b")), ("name", s("third"))]),
                ),
                (
                    "u4".to_string(),
                    fields(&[("email", s("a@b")), ("name", s("fourth"))]),
                ),
            ],
        )
        .expect("batch upsert");

    // The free value: one document, the first row's id.
    assert_eq!(outcomes[0].doc_id, "u1");
    assert!(outcomes[0].inserted, "the first row inserts the document");
    assert_eq!(outcomes[1].doc_id, "u1", "the second row joins it");
    assert!(!outcomes[1].inserted, "the second row did not insert it");
    // The taken value: the matched document, the last row wins.
    assert_eq!(outcomes[2].doc_id, "existing");
    assert!(!outcomes[2].inserted);
    assert_eq!(outcomes[3].doc_id, "existing");
    assert!(!outcomes[3].inserted);

    let doc = db.get("users", "u1").expect("get").expect("the document");
    assert_eq!(
        doc.get_path("name").cloned(),
        Some(s("second")),
        "the last row wins"
    );
    let doc = db
        .get("users", "existing")
        .expect("get")
        .expect("the document");
    assert_eq!(
        doc.get_path("name").cloned(),
        Some(s("fourth")),
        "the last row wins"
    );
    assert_eq!(
        doc.get_path("city").cloned(),
        Some(s("paris")),
        "the unnamed field survives"
    );
    let ids: Vec<String> = db
        .query(Query::new("users"))
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(ids.len(), 2, "one document per conflict value: {ids:?}");
}

/// #690: the refusals are loud - and the batch is **atomic**: nothing is
/// written.
#[test]
fn the_batch_upsert_refuses_loudly_and_writes_nothing() {
    let db = open("batch-refuse");
    seed(&db, "u1", "a@b", "alice");
    seed(&db, "u2", "a@b", "alice2");

    // The conflict target does not identify a document.
    let err = db
        .upsert_batch(
            "users",
            "email",
            vec![("u3".to_string(), fields(&[("email", s("a@b"))]))],
        )
        .expect_err("the conflict target does not identify a document");
    assert!(err.to_string().contains("more than one document"), "{err}");

    // The id is taken while the conflict target does not match.
    let err = db
        .upsert_batch(
            "users",
            "email",
            vec![
                (
                    "u4".to_string(),
                    fields(&[("email", s("free@b")), ("name", s("dave"))]),
                ),
                ("u1".to_string(), fields(&[("email", s("other@b"))])),
            ],
        )
        .expect_err("the insert would replace the document");
    assert!(err.to_string().contains("already exists"), "{err}");

    // The conflict field is not among the written fields.
    let err = db
        .upsert_batch(
            "users",
            "email",
            vec![("u5".to_string(), fields(&[("name", s("dave"))]))],
        )
        .expect_err("the conflict target's value is unknown");
    assert!(
        err.to_string().contains("not among the written fields"),
        "{err}"
    );

    // Nothing was written: the batch is atomic.
    let ids: Vec<String> = db
        .query(Query::new("users"))
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(ids.len(), 2, "the two seeded documents: {ids:?}");
}

/// #690: the conflict target's value may carry a **different numeric
/// spelling** than the stored document (`Int(42)` stored, `Float(42.0)`
/// written) - the compare joins the numeric types, so the row updates the
/// matched document instead of inserting a duplicate.
#[test]
fn the_batch_upsert_matches_the_cross_type_numeric_conflict_target() {
    let db = open("batch-cross-type");
    let mut doc = HakoDoc::default();
    doc.insert("serial", Value::Int(42));
    db.put("things", "t1", &doc).expect("put");

    let outcomes = db
        .upsert_batch(
            "things",
            "serial",
            vec![(
                "t2".to_string(),
                fields(&[("serial", Value::Float(42.0)), ("name", s("thing"))]),
            )],
        )
        .expect("batch upsert");
    assert!(!outcomes[0].inserted, "the matched document is updated");
    assert_eq!(outcomes[0].doc_id, "t1");
    let ids: Vec<String> = db
        .query(Query::new("things"))
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(ids.len(), 1, "no duplicate: {ids:?}");
}

/// #690: the resolution's **index** lane and its **scan** lane must answer
/// the same - the batch's answer may not depend on whether the conflict
/// field carries an index.
#[test]
fn the_batch_upsert_answers_the_same_over_the_index_and_the_scan_lane() {
    let batch = vec![
        (
            "t2".to_string(),
            fields(&[("serial", Value::Float(42.0)), ("name", s("thing"))]),
        ),
        (
            "t3".to_string(),
            fields(&[("serial", Value::Int(7)), ("name", s("other"))]),
        ),
    ];

    let indexed = open("batch-indexed");
    indexed.create_index("things", "serial").expect("index");
    let mut doc = HakoDoc::default();
    doc.insert("serial", Value::Int(42));
    indexed.put("things", "t1", &doc).expect("put");
    assert!(indexed.await_quiescent(std::time::Duration::from_secs(30)));
    let over_index = indexed
        .upsert_batch("things", "serial", batch.clone())
        .expect("batch upsert");

    let scan = open("batch-scan");
    let mut doc = HakoDoc::default();
    doc.insert("serial", Value::Int(42));
    scan.put("things", "t1", &doc).expect("put");
    let over_scan = scan
        .upsert_batch("things", "serial", batch.clone())
        .expect("batch upsert");

    let indexed_outcomes: Vec<(String, bool)> = over_index
        .iter()
        .map(|outcome| (outcome.doc_id.clone(), outcome.inserted))
        .collect();
    let scan_outcomes: Vec<(String, bool)> = over_scan
        .iter()
        .map(|outcome| (outcome.doc_id.clone(), outcome.inserted))
        .collect();
    assert_eq!(indexed_outcomes, scan_outcomes, "the same outcomes");
    let indexed_ids: Vec<String> = indexed
        .query(Query::new("things"))
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let scan_ids: Vec<String> = scan
        .query(Query::new("things"))
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(indexed_ids, scan_ids, "the same documents");
}

/// #690: the uniqueness gate applies as it does to every write.
#[test]
fn the_batch_upsert_runs_under_the_unique_index_gate() {
    let db = open("batch-unique");
    db.create_composite_index_ex(
        "users",
        vec![(
            "email".into(),
            hakodb::index::composite::definition::SortDirection::Asc,
        )],
        true,
        false,
        None,
    )
    .expect("the unique index");

    let outcomes = db
        .upsert_batch(
            "users",
            "email",
            vec![(
                "u1".to_string(),
                fields(&[("email", s("a@b")), ("name", s("alice"))]),
            )],
        )
        .expect("batch upsert");
    assert!(outcomes[0].inserted);

    // The same tuple again: the matched document re-claims **its own**
    // tuple - a rewrite, not a new claim.
    let outcomes = db
        .upsert_batch(
            "users",
            "email",
            vec![(
                "u2".to_string(),
                fields(&[("email", s("a@b")), ("name", s("alice2"))]),
            )],
        )
        .expect("batch upsert");
    assert!(!outcomes[0].inserted, "the matched document is updated");
    assert_eq!(outcomes[0].doc_id, "u1");

    // A different document claiming the tuple: the gate refuses. The
    // conflict field is another one, so the row does not match the
    // document that holds the tuple - the insert would claim it.
    let err = db
        .upsert_batch(
            "users",
            "name",
            vec![(
                "u3".to_string(),
                fields(&[("email", s("a@b")), ("name", s("bob"))]),
            )],
        )
        .expect_err("the gate refuses");
    assert!(matches!(err.kind(), ErrorKind::UniqueViolation), "{err:?}");
}

/// #690: an empty batch is a no-op.
#[test]
fn the_batch_upsert_of_no_rows_writes_nothing() {
    let db = open("batch-empty");
    let outcomes = db
        .upsert_batch("users", "email", Vec::new())
        .expect("batch upsert");
    assert!(outcomes.is_empty());
    let ids: Vec<String> = db
        .query(Query::new("users"))
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert!(ids.is_empty(), "nothing was written");
}

/// #702: the compare is the IEEE total order - `-0.0` and `0.0` are
/// **different** values (the index keys agree), so a batch row at `0.0`
/// does not match a stored `-0.0`: it inserts its own document.
#[test]
fn the_batch_upsert_matches_the_signed_zero_float() {
    let db = open("batch-zero");
    let mut doc = HakoDoc::default();
    doc.insert("email", Value::Float(-0.0));
    doc.insert("name", s("a"));
    db.put("users", "u1", &doc).expect("put");

    let outcomes = db
        .upsert_batch(
            "users",
            "email",
            vec![(
                "u2".to_string(),
                fields(&[("email", Value::Float(0.0)), ("name", s("b"))]),
            )],
        )
        .expect("batch upsert");
    assert!(outcomes[0].inserted, "0.0 does not match the stored -0.0");
    assert_eq!(outcomes[0].doc_id, "u2");
    let ids: Vec<String> = db
        .query(Query::new("users"))
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(ids.len(), 2, "two documents: the two zeros are distinct");
}

/// #727: the batch upsert's id-only resolution answers the same over the
/// index and the scan lane, for a free batch (inserts), a taken batch
/// (updates), a cross-type batch (numeric alternatives), and while a queued
/// write sits behind the index worker (the #711 overlay).
#[test]
fn the_batch_upsert_answers_the_same_over_index_and_scan_with_queued_writes() {
    let batch = vec![
        (
            "t2".to_string(),
            fields(&[("serial", Value::Float(42.0)), ("name", s("thing"))]),
        ),
        (
            "t3".to_string(),
            fields(&[("serial", Value::Int(7)), ("name", s("other"))]),
        ),
    ];
    let indexed = open("batch-indexed-q");
    indexed.create_index("things", "serial").expect("index");
    let mut doc = HakoDoc::default();
    doc.insert("serial", Value::Int(42));
    indexed.put("things", "t1", &doc).expect("put");
    assert!(indexed.await_quiescent(std::time::Duration::from_secs(30)));
    let ci = indexed
        .upsert_batch("things", "serial", batch.clone())
        .expect("batch upsert");
    let settled = open("batch-scan-q");
    let mut doc = HakoDoc::default();
    doc.insert("serial", Value::Int(42));
    settled.put("things", "t1", &doc).expect("put");
    let cs = settled
        .upsert_batch("things", "serial", batch.clone())
        .expect("batch upsert");
    let ids: Vec<(String, bool)> = ci.iter().map(|o| (o.doc_id.clone(), o.inserted)).collect();
    let sc: Vec<(String, bool)> = cs.iter().map(|o| (o.doc_id.clone(), o.inserted)).collect();
    assert_eq!(ids, sc, "same outcomes over index and scan");

    // The queued-write shape: t1's serial moves to Int(77) and t4 lands at
    // Float(9.0) right before the batch, so the index worker may still be
    // behind; the overlay must fold both in.
    let queued = open("batch-queued-q");
    queued.create_index("things", "serial").expect("index");
    let mut doc = HakoDoc::default();
    doc.insert("serial", Value::Int(42));
    queued.put("things", "t1", &doc).expect("put");
    assert!(queued.await_quiescent(std::time::Duration::from_secs(30)));
    let mut moved = HakoDoc::default();
    moved.insert("serial", Value::Int(77));
    queued.put("things", "t1", &moved).expect("put moved");
    let mut fresh = HakoDoc::default();
    fresh.insert("serial", Value::Float(9.0));
    queued.put("things", "t4", &fresh).expect("put fresh");
    let outcomes = queued
        .upsert_batch(
            "things",
            "serial",
            vec![
                (
                    "t5".to_string(),
                    fields(&[("serial", Value::Float(9.0)), ("name", s("nine"))]),
                ),
                (
                    "t6".to_string(),
                    fields(&[("serial", Value::Int(77)), ("name", s("seventy-seven"))]),
                ),
                (
                    "t7".to_string(),
                    fields(&[("serial", Value::Int(7)), ("name", s("seven"))]),
                ),
            ],
        )
        .expect("batch upsert");
    let got: Vec<(String, bool)> = outcomes
        .iter()
        .map(|o| (o.doc_id.clone(), o.inserted))
        .collect();
    assert_eq!(
        got,
        vec![
            ("t4".to_string(), false),
            ("t1".to_string(), false),
            ("t7".to_string(), true)
        ],
        "the queued docs are found: no duplicate insert"
    );
}

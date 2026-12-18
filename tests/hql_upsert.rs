//! #687: the HQL **`UPSERT`** command inserts the document, or updates the
//! one that holds the **conflict target**'s value - and answers the **same
//! document** the engine's own calls answer, lowers to the **expected
//! plan**, and refuses every shape that would overwrite a document.
//!
//! The discipline is the study's §18: a differential test per statement
//! shape, a plan-parity test per lowering, and a rejection test per refusal.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::hql::{lower, parse, Command, HqlError, HqlParams, HqlRow, Lowered};
use hakodb::index::composite::definition::SortDirection;
use hakodb::query::query::Query;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "hako-hql-upsert-{tag}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn open(dir: &std::path::Path) -> Hako {
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    Hako::open(dir, cfg).expect("open")
}

fn doc(fields: Vec<(&str, Value)>) -> HakoDoc {
    let mut doc = HakoDoc::default();
    for (name, value) in fields {
        doc.insert(name, value);
    }
    doc
}

/// The fixture: two users, one of them with an age the upsert must not
/// touch.
fn fixture(tag: &str) -> (Hako, std::path::PathBuf) {
    let dir = temp_dir(tag);
    let db = open(&dir);
    db.put_owned(
        "users",
        "u1",
        doc(vec![
            ("email", Value::String("a@b".into())),
            ("name", Value::String("alice".into())),
            ("age", Value::Int(31)),
        ]),
    )
    .expect("put");
    db.put_owned(
        "users",
        "u2",
        doc(vec![
            ("email", Value::String("c@d".into())),
            ("name", Value::String("bob".into())),
        ]),
    )
    .expect("put");
    (db, dir)
}

/// The lowered statement of a one-statement script.
fn lower_one(script: &str, params: &HqlParams) -> Lowered {
    let statements = parse(script).expect("parse");
    assert_eq!(statements.len(), 1, "the script must hold one statement");
    lower(&statements[0], params).expect("lower")
}

/// The column with the given name.
fn column<'a>(row: &'a HqlRow, name: &str) -> &'a Value {
    row.fields
        .iter()
        .find(|(column, _)| column == name)
        .map(|(_, value)| value)
        .unwrap_or_else(|| panic!("the column `{name}`"))
}

/// The engine's document - the field's value, if the document has it.
fn field(doc: &HakoDoc, name: &str) -> Option<Value> {
    doc.get(name).cloned()
}

/// The script must fail with a **plan** error carrying the needle.
fn assert_plan_error(db: &Hako, script: &str, needle: &str) {
    match db.hql(script, &HqlParams::new()) {
        Err(HqlError::Plan { message }) => {
            assert!(message.contains(needle), "the message: {message}");
        }
        other => panic!("expected a plan error, got {other:?}"),
    }
}

/// The script must fail with a **runtime** error carrying the needle.
fn assert_runtime_error(db: &Hako, script: &str, needle: &str) {
    match db.hql(script, &HqlParams::new()) {
        Err(HqlError::Runtime { message, .. }) => {
            assert!(message.contains(needle), "the message: {message}");
        }
        other => panic!("expected a runtime error, got {other:?}"),
    }
}

// ------------------------------------------------------------- the command

#[test]
fn the_upsert_inserts_when_the_conflict_target_is_free() {
    let (db, dir) = fixture("insert");
    let rows = db
        .hql(
            "UPSERT INTO users ID 'u3' CONFLICT email VALUES {email: 'e@f', name: 'carol'}",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, "u3");
    assert_eq!(column(&rows[0], "email"), &Value::String("e@f".into()));
    assert_eq!(column(&rows[0], "name"), &Value::String("carol".into()));
    assert_eq!(
        column(&rows[0], "upserted"),
        &Value::String("inserted".into())
    );
    // The document is there.
    let stored = db.get("users", "u3").expect("get").expect("the document");
    assert_eq!(
        field(&stored, "email"),
        Some(Value::String("e@f".into())),
        "the stored email"
    );
    assert_eq!(
        field(&stored, "name"),
        Some(Value::String("carol".into())),
        "the stored name"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_upsert_updates_the_conflicting_document() {
    let (db, dir) = fixture("update");
    let rows = db
        .hql(
            "UPSERT INTO users ID 'u3' CONFLICT email VALUES {email: 'a@b', name: 'alice2'}",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(rows.len(), 1);
    // The **matched** document's id - the id in the statement names the
    // inserted document, not the updated one.
    assert_eq!(rows[0].id, "u1");
    assert_eq!(column(&rows[0], "name"), &Value::String("alice2".into()));
    assert_eq!(
        column(&rows[0], "upserted"),
        &Value::String("updated".into())
    );
    // The merge: the fields the statement does not name survive.
    let stored = db.get("users", "u1").expect("get").expect("the document");
    assert_eq!(
        field(&stored, "age"),
        Some(Value::Int(31)),
        "the untouched field"
    );
    assert_eq!(
        field(&stored, "name"),
        Some(Value::String("alice2".into())),
        "the written field"
    );
    // And the statement's id was **not** used.
    assert!(
        db.get("users", "u3").expect("get").is_none(),
        "the conflict branch does not insert"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_upsert_answers_the_engines_own_document() {
    let (db, dir) = fixture("differential");
    let rows = db
        .hql(
            "UPSERT INTO users ID 'u3' CONFLICT email VALUES {email: 'a@b', name: 'alice2'}",
            &HqlParams::new(),
        )
        .expect("hql");
    // The differential: the engine's own calls on the same data - the
    // lookup is a query, the update is a patch.
    let mut query = Query::new("users");
    query = query.where_eq("email", Value::String("a@b".into()));
    let matched = db.query(query).expect("query");
    assert_eq!(matched.len(), 1, "the conflict target matches one document");
    let (id, before) = &matched[0];
    db.patch(
        "users",
        id,
        vec![
            ("email".to_string(), Value::String("a@b".into())),
            ("name".to_string(), Value::String("alice2".into())),
        ],
    )
    .expect("patch");
    let after = db.get("users", id).expect("get").expect("the document");
    // The same document, the same values.
    assert_eq!(rows[0].id, *id, "the document's id");
    for (name, value) in &rows[0].fields {
        if name == "upserted" {
            continue;
        }
        assert_eq!(
            field(&after, name).as_ref(),
            Some(value),
            "the column `{name}`"
        );
    }
    // The engine's own document kept the field the upsert did not name.
    assert_eq!(field(before, "age"), field(&after, "age"), "the age");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_upsert_takes_a_parameter_id() {
    let (db, dir) = fixture("params");
    let params = HqlParams::new()
        .with("id", Value::String("u3".into()))
        .with("email", Value::String("e@f".into()));
    let rows = db
        .hql(
            "UPSERT INTO users ID $id CONFLICT email VALUES {email: $email, name: 'carol'}",
            &params,
        )
        .expect("hql");
    assert_eq!(rows[0].id, "u3");
    assert_eq!(column(&rows[0], "email"), &Value::String("e@f".into()));
    let stored = db.get("users", "u3").expect("get").expect("the document");
    assert_eq!(
        field(&stored, "email"),
        Some(Value::String("e@f".into())),
        "the stored email"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_upsert_works_with_a_unique_index() {
    let (db, dir) = fixture("unique");
    // The engine's uniqueness guarantee - the one-field composite unique
    // index (#640/#642).
    db.create_composite_index_ex(
        "users",
        vec![("email".to_string(), SortDirection::Asc)],
        true,
        true,
        None,
    )
    .expect("the unique index");
    // The update branch: the same document re-claims its own tuple - a
    // no-op in the gate, never a violation.
    let rows = db
        .hql(
            "UPSERT INTO users ID 'u3' CONFLICT email VALUES {email: 'a@b', name: 'alice2'}",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(rows[0].id, "u1");
    // The insert branch: a free tuple is claimed by the new document.
    let rows = db
        .hql(
            "UPSERT INTO users ID 'u3' CONFLICT email VALUES {email: 'e@f', name: 'carol'}",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(rows[0].id, "u3");
    assert_eq!(
        column(&rows[0], "upserted"),
        &Value::String("inserted".into())
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_upsert_inside_a_transaction_lands_at_the_commit() {
    let (db, dir) = fixture("tx");
    db.hql(
        "BEGIN; UPSERT INTO users ID 'u3' CONFLICT email VALUES {email: 'e@f', name: 'carol'}; COMMIT",
        &HqlParams::new(),
    )
    .expect("hql");
    let stored = db.get("users", "u3").expect("get").expect("the document");
    assert_eq!(
        field(&stored, "name"),
        Some(Value::String("carol".into())),
        "the stored name"
    );
    std::fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------- the plan parity

#[test]
fn the_plan_carries_the_conflict_target() {
    let lowered = lower_one(
        "UPSERT INTO users ID 'u3' CONFLICT email VALUES {email: 'e@f', name: 'carol'}",
        &HqlParams::new(),
    );
    assert_eq!(lowered.query.collection, "users");
    let Command::Upsert(plan) = &lowered.command else {
        panic!("the upsert command");
    };
    assert_eq!(plan.collection, "users");
    assert_eq!(plan.conflict_field, "email");
    // The row: the document's id and its fields. The conflict target's
    // value is the field's value in the written document.
    assert_eq!(plan.rows.len(), 1);
    assert_eq!(plan.rows[0].doc_id, "u3");
    assert_eq!(plan.rows[0].fields.len(), 2);
    assert_eq!(
        plan.rows[0].fields[0],
        ("email".to_string(), Value::String("e@f".into()))
    );
    assert_eq!(
        plan.rows[0].fields[1],
        ("name".to_string(), Value::String("carol".into()))
    );
}

// -------------------------------------------------------------- the refusals

#[test]
fn a_dotted_conflict_target_is_refused() {
    let (db, dir) = fixture("dotted");
    // The engine's filter reads the top-level fields, so a dotted path
    // would never match - it is refused, not silently empty.
    assert_plan_error(
        &db,
        "UPSERT INTO users ID 'u3' CONFLICT profile.email VALUES {name: 'carol'}",
        "the conflict target must be a top-level field",
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_conflict_target_outside_the_values_is_refused() {
    let (db, dir) = fixture("novalue");
    // The conflict target's value is the field's value in the written
    // document - without it there is nothing to conflict on.
    assert_plan_error(
        &db,
        "UPSERT INTO users ID 'u3' CONFLICT email VALUES {name: 'carol'}",
        "the conflict target's field must be in `VALUES`",
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_non_string_id_is_refused() {
    let (db, dir) = fixture("id");
    assert_plan_error(
        &db,
        "UPSERT INTO users ID 7 CONFLICT email VALUES {email: 'e@f'}",
        "the document's id is a string",
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_point_read_collection_is_refused() {
    let (db, dir) = fixture("point");
    assert_plan_error(
        &db,
        "UPSERT INTO users/u1 ID 'u3' CONFLICT email VALUES {email: 'e@f'}",
        "needs a collection",
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_taken_id_is_refused() {
    let (db, dir) = fixture("taken");
    // The id is taken and the conflict target does not match it: the
    // insert would **replace** the document - refused, never overwritten.
    assert_runtime_error(
        &db,
        "UPSERT INTO users ID 'u2' CONFLICT email VALUES {email: 'e@f', name: 'carol'}",
        "the document's id already exists",
    );
    // The document is untouched.
    let stored = db.get("users", "u2").expect("get").expect("the document");
    assert_eq!(
        field(&stored, "email"),
        Some(Value::String("c@d".into())),
        "the stored email"
    );
    assert_eq!(
        field(&stored, "name"),
        Some(Value::String("bob".into())),
        "the stored name"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn an_ambiguous_conflict_target_is_refused() {
    let (db, dir) = fixture("ambiguous");
    // Two documents hold the conflict target's value: the target does not
    // identify a document - the collection needs a unique index.
    db.put_owned(
        "users",
        "u3",
        doc(vec![("email", Value::String("a@b".into()))]),
    )
    .expect("put");
    assert_runtime_error(
        &db,
        "UPSERT INTO users ID 'u4' CONFLICT email VALUES {email: 'a@b', name: 'carol'}",
        "matches more than one document",
    );
    std::fs::remove_dir_all(&dir).ok();
}

//! #688: the HQL **write batch** - the block (`BATCH ... END`) and the
//! inline multi-row forms. The block's statements contribute their
//! mutations to **one** engine batch: atomic, in the statements' order,
//! and the reads inside the block see the **committed** state.
//!
//! The discipline is the study's §18: a differential test per statement
//! shape, a plan-parity test per lowering, and a rejection test per
//! refusal.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::hql::{lower, parse, Command, HqlError, HqlParams, HqlRow, Lowered};
use hakodb::index::composite::definition::SortDirection;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "hako-hql-batch-{tag}-{}",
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

/// The fixture: two users, one of them with an age the batch must not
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

/// The script must fail with a **parse** error carrying the needle.
fn assert_parse_error(db: &Hako, script: &str, needle: &str) {
    match db.hql(script, &HqlParams::new()) {
        Err(HqlError::Parse { message, .. }) => {
            assert!(message.contains(needle), "the message: {message}");
        }
        other => panic!("expected a parse error, got {other:?}"),
    }
}

// ------------------------------------------------------------- the block

#[test]
fn the_block_lands_every_statement() {
    let (db, dir) = fixture("block");
    let rows = db
        .hql(
            "BATCH;
               INSERT INTO users ID 'u3' VALUES {name: 'carol'};
               UPDATE users SET age = 30 WHERE name = 'alice';
               DELETE FROM users WHERE age > 100;
               UPSERT INTO users ID 'u4' CONFLICT email VALUES {email: 'e@f', name: 'dave'};
             END;",
            &HqlParams::new(),
        )
        .expect("hql");
    // The rows: the statements' rows, in order.
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0].id, "u3");
    assert_eq!(column(&rows[0], "name"), &Value::String("carol".into()));
    assert_eq!(column(&rows[1], "updated"), &Value::Int(1));
    assert_eq!(column(&rows[2], "deleted"), &Value::Int(0));
    assert_eq!(rows[3].id, "u4");
    assert_eq!(
        column(&rows[3], "upserted"),
        &Value::String("inserted".into())
    );
    // The documents: the insert landed, the update patched the match, the
    // upsert inserted.
    let stored = db.get("users", "u3").expect("get").expect("the document");
    assert_eq!(
        field(&stored, "name"),
        Some(Value::String("carol".into())),
        "the inserted name"
    );
    let stored = db.get("users", "u1").expect("get").expect("the document");
    assert_eq!(field(&stored, "age"), Some(Value::Int(30)), "the patched age");
    let stored = db.get("users", "u4").expect("get").expect("the document");
    assert_eq!(
        field(&stored, "email"),
        Some(Value::String("e@f".into())),
        "the upserted email"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_block_is_one_atomic_batch() {
    let (db, dir) = fixture("atomic");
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
    // The second insert claims the tuple the first one claims: the batch
    // fails - and **nothing** lands.
    let result = db.hql(
        "BATCH;
           INSERT INTO users ID 'u3' VALUES {email: 'e@f', name: 'carol'};
           INSERT INTO users ID 'u4' VALUES {email: 'e@f', name: 'carol2'};
         END;",
        &HqlParams::new(),
    );
    match result {
        Err(HqlError::Runtime { message, .. }) => {
            assert!(message.contains("unique index"), "the message: {message}");
        }
        other => panic!("expected the unique tuple to be refused, got {other:?}"),
    }
    assert!(
        db.get("users", "u3").expect("get").is_none(),
        "the first insert must not land either"
    );
    assert!(db.get("users", "u4").expect("get").is_none());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_block_applies_the_statements_in_order() {
    let (db, dir) = fixture("order");
    // The engine's batch applies the caller's order: the **last**
    // operation for an id wins (#619).
    db.hql(
        "BATCH;
           INSERT INTO users ID 'u3' VALUES {name: 'first'};
           INSERT INTO users ID 'u3' VALUES {name: 'second'};
         END;",
        &HqlParams::new(),
    )
    .expect("hql");
    let stored = db.get("users", "u3").expect("get").expect("the document");
    assert_eq!(
        field(&stored, "name"),
        Some(Value::String("second".into())),
        "the last write wins"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_reads_inside_the_block_see_the_committed_state() {
    let (db, dir) = fixture("committed");
    // The block's insert is **not** visible to the block's own update: the
    // resolution is a read, and the read sees the committed state.
    let rows = db
        .hql(
            "BATCH;
               INSERT INTO users ID 'u3' VALUES {name: 'carol'};
               UPDATE users SET age = 30 WHERE name = 'carol';
             END;",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(column(&rows[1], "updated"), &Value::Int(0));
    let stored = db.get("users", "u3").expect("get").expect("the document");
    assert_eq!(
        field(&stored, "age"),
        None,
        "the update did not see the block's own insert"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_blocks_upsert_resolves_against_the_committed_state() {
    let (db, dir) = fixture("upsert-state");
    // The conflict target is free in the committed state - so the upsert
    // **inserts**, even though the block's own insert already wrote the
    // id. The resolution is a read.
    let rows = db
        .hql(
            "BATCH;
               INSERT INTO users ID 'u3' VALUES {email: 'e@f', name: 'carol'};
               UPSERT INTO users ID 'u3' CONFLICT email VALUES {email: 'e@f', name: 'carol2'};
             END;",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(
        column(&rows[1], "upserted"),
        &Value::String("inserted".into()),
        "the free conflict target inserts"
    );
    // The batch's order: the upsert's put is the last write for the id.
    let stored = db.get("users", "u3").expect("get").expect("the document");
    assert_eq!(
        field(&stored, "name"),
        Some(Value::String("carol2".into())),
        "the last write wins"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_block_inside_a_transaction_lands_at_the_commit() {
    let (db, dir) = fixture("tx");
    let mut session = db.hql_session();
    session
        .execute(
            "BEGIN; BATCH; INSERT INTO users ID 'u3' VALUES {name: 'carol'}; END;",
            &HqlParams::new(),
        )
        .expect("hql");
    // The transaction buffers the block's mutations - nothing landed yet.
    assert!(db.get("users", "u3").expect("get").is_none());
    session.execute("COMMIT", &HqlParams::new()).expect("hql");
    let stored = db.get("users", "u3").expect("get").expect("the document");
    assert_eq!(
        field(&stored, "name"),
        Some(Value::String("carol".into())),
        "the stored name"
    );
    std::fs::remove_dir_all(&dir).ok();
}

// ------------------------------------------------------- the inline forms

#[test]
fn the_inline_insert_lands_many_documents() {
    let (db, dir) = fixture("inline-insert");
    let rows = db
        .hql(
            "INSERT INTO users VALUES {ID: 'u3', name: 'carol'}, {ID: 'u4', name: 'dave'}",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].id, "u3");
    assert_eq!(rows[1].id, "u4");
    assert_eq!(column(&rows[0], "name"), &Value::String("carol".into()));
    // The reserved `ID` member is the document's **key**, not a stored
    // field.
    let stored = db.get("users", "u3").expect("get").expect("the document");
    assert_eq!(field(&stored, "ID"), None, "the key is not a field");
    assert_eq!(
        field(&stored, "name"),
        Some(Value::String("carol".into())),
        "the stored name"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_inline_upsert_resolves_the_rows_together() {
    let (db, dir) = fixture("inline-upsert");
    // The rows that share a conflict value are decided **together**: they
    // land in one document (the first row's id), the last row's fields
    // win - the engine's batch upsert's rule.
    let rows = db
        .hql(
            "UPSERT INTO users CONFLICT email VALUES {ID: 'u3', email: 'e@f', name: 'carol'},
                                                       {ID: 'u4', email: 'e@f', name: 'carol2'}",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].id, "u3");
    assert_eq!(
        column(&rows[0], "upserted"),
        &Value::String("inserted".into())
    );
    assert_eq!(rows[1].id, "u3");
    assert_eq!(
        column(&rows[1], "upserted"),
        &Value::String("updated".into())
    );
    assert!(
        db.get("users", "u4").expect("get").is_none(),
        "the second row's id is unused"
    );
    let stored = db.get("users", "u3").expect("get").expect("the document");
    assert_eq!(
        field(&stored, "name"),
        Some(Value::String("carol2".into())),
        "the last row's fields win"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_inline_upsert_updates_the_matched_document() {    let (db, dir) = fixture("inline-update");
    // The conflict branch: the **matched** document's id is kept, and the
    // written fields are merged into it.
    let rows = db
        .hql(
            "UPSERT INTO users CONFLICT email VALUES {ID: 'u3', email: 'a@b', name: 'alice2'}",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(rows[0].id, "u1");
    assert_eq!(
        column(&rows[0], "upserted"),
        &Value::String("updated".into())
    );
    let stored = db.get("users", "u1").expect("get").expect("the document");
    assert_eq!(
        field(&stored, "name"),
        Some(Value::String("alice2".into())),
        "the written field"
    );
    assert_eq!(field(&stored, "age"), Some(Value::Int(31)), "the merge");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_block_may_write_several_collections() {
    let (db, dir) = fixture("collections");
    // The engine's batch takes many collections - the language allows it,
    // and the atomicity is the engine's.
    db.hql(
        "BATCH;
           INSERT INTO users ID 'u3' VALUES {name: 'carol'};
           INSERT INTO events ID 'e1' VALUES {kind: 'signup'};
         END;",
        &HqlParams::new(),
    )
    .expect("hql");
    assert!(db.get("users", "u3").expect("get").is_some());
    assert!(db.get("events", "e1").expect("get").is_some());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_blocks_upsert_decides_its_rows_together() {
    let (db, dir) = fixture("block-upsert");
    // The rows that share a conflict value land in **one** document (the
    // first row's id) - the engine's batch upsert's rule.
    let rows = db
        .hql(
            "BATCH;
               UPSERT INTO users CONFLICT email VALUES {ID: 'u3', email: 'e@f', name: 'carol'},
                                                       {ID: 'u4', email: 'e@f', name: 'carol2'};
             END;",
            &HqlParams::new(),
        )
        .expect("hql");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].id, "u3");
    assert_eq!(
        column(&rows[0], "upserted"),
        &Value::String("inserted".into())
    );
    assert_eq!(rows[1].id, "u3");
    assert_eq!(
        column(&rows[1], "upserted"),
        &Value::String("updated".into())
    );
    assert!(db.get("users", "u4").expect("get").is_none());
    let stored = db.get("users", "u3").expect("get").expect("the document");
    assert_eq!(
        field(&stored, "name"),
        Some(Value::String("carol2".into())),
        "the last row's fields win"
    );
    std::fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------- the plan parity
#[test]
fn the_block_lowers_to_its_statements() {
    let lowered = lower_one(
        "BATCH;
           INSERT INTO users ID 'u3' VALUES {name: 'carol'};
           DELETE FROM users WHERE age > 100;
         END;",
        &HqlParams::new(),
    );
    let Command::Batch(plan) = &lowered.command else {
        panic!("the batch command");
    };
    assert_eq!(plan.statements.len(), 2);
    assert!(matches!(plan.statements[0].command, Command::Insert(_)));
    assert!(matches!(plan.statements[1].command, Command::Delete(_)));
}

#[test]
fn the_inline_insert_lowers_to_its_rows() {
    let lowered = lower_one(
        "INSERT INTO users VALUES {ID: 'u3', name: 'carol'}, {ID: 'u4', name: 'dave'}",
        &HqlParams::new(),
    );
    let Command::Insert(plan) = &lowered.command else {
        panic!("the insert command");
    };
    assert_eq!(plan.collection, "users");
    assert_eq!(plan.rows.len(), 2);
    assert_eq!(plan.rows[0].doc_id, "u3");
    assert_eq!(plan.rows[1].doc_id, "u4");
    // The `ID` member is the key, not a field.
    assert_eq!(plan.rows[0].fields.len(), 1);
    assert_eq!(
        plan.rows[0].fields[0],
        ("name".to_string(), Value::String("carol".into()))
    );
}

// -------------------------------------------------------------- the refusals

#[test]
fn a_transaction_inside_a_block_is_refused() {
    let (db, dir) = fixture("tx-inside");
    assert_plan_error(
        &db,
        "BATCH; BEGIN; INSERT INTO users ID 'u3' VALUES {name: 'carol'}; END;",
        "a transaction command cannot run inside a `BATCH` block",
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_nested_block_is_refused() {
    let (db, dir) = fixture("nested");
    assert_plan_error(
        &db,
        "BATCH; BATCH; INSERT INTO users ID 'u3' VALUES {name: 'carol'}; END; END;",
        "a `BATCH` block cannot nest",
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_read_inside_a_block_is_refused() {
    let (db, dir) = fixture("read");
    // A read inside a block would not see the block's own writes, so it
    // is refused rather than answer a stale row.
    assert_plan_error(
        &db,
        "BATCH; SELECT * FROM users; END;",
        "a `BATCH` block carries write statements only",
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn an_unterminated_block_is_refused() {
    let (db, dir) = fixture("unterminated");
    assert_parse_error(
        &db,
        "BATCH; INSERT INTO users ID 'u3' VALUES {name: 'carol'};",
        "a `BATCH` block needs an `END`",
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_row_without_the_id_member_is_refused() {
    let (db, dir) = fixture("no-id");
    assert_plan_error(
        &db,
        "INSERT INTO users VALUES {name: 'carol'}",
        "each row needs the reserved `ID` member",
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_non_string_id_is_refused() {
    let (db, dir) = fixture("id-type");
    assert_plan_error(
        &db,
        "INSERT INTO users VALUES {ID: 7, name: 'carol'}",
        "the document's id is a string",
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_conflict_target_outside_the_values_is_refused() {
    let (db, dir) = fixture("novalue");
    assert_plan_error(
        &db,
        "UPSERT INTO users CONFLICT email VALUES {ID: 'u3', name: 'carol'}",
        "the conflict target's field must be in `VALUES`",
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_lowercase_id_member_is_an_ordinary_field() {
    let (db, dir) = fixture("lower-id");
    // The reserved member is the uppercase `ID` - the identifiers are the
    // engine's data and stay case-sensitive.
    db.hql(
        "INSERT INTO users VALUES {ID: 'u3', id: 'ordinary'}",
        &HqlParams::new(),
    )
    .expect("hql");
    let stored = db.get("users", "u3").expect("get").expect("the document");
    assert_eq!(
        field(&stored, "id"),
        Some(Value::String("ordinary".into())),
        "the lowercase member is a field"
    );
    std::fs::remove_dir_all(&dir).ok();
}

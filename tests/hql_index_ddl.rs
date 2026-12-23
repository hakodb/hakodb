//! #755: the HQL index DDL - `CREATE`/`DROP`/`SHOW INDEXES` over the
//! engine's index lanes, lane-native.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::hql::{HqlError, HqlParams, HqlRow};

fn open(tag: &str) -> (Hako, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "hako-hql-index-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let db = Hako::open(
        &dir,
        HakoConfig {
            durability_mode: DurabilityMode::Manual,
            ..Default::default()
        },
    )
    .expect("open");
    (db, dir)
}

fn col<'a>(row: &'a HqlRow, name: &str) -> Option<&'a Value> {
    row.fields.iter().find(|(n, _)| n == name).map(|(_, v)| v)
}

fn plan_error(db: &Hako, script: &str, needle: &str) {
    match db.hql(script, &HqlParams::new()) {
        Err(HqlError::Plan { message }) => assert!(message.contains(needle), "{message}"),
        Err(HqlError::Runtime { message, .. }) => assert!(message.contains(needle), "{message}"),
        other => panic!("expected an error with `{needle}`, got {other:?}"),
    }
}

fn parse_error(script: &str, needle: &str) {
    match hakodb::hql::parse(script) {
        Err(HqlError::Parse { message, .. }) => assert!(message.contains(needle), "{message}"),
        other => panic!("expected a parse error with `{needle}`, got {other:?}"),
    }
}

fn seed(db: &Hako) {
    for i in 0..5i64 {
        let mut doc = HakoDoc::default();
        doc.insert("age", Value::Int(i * 10));
        doc.insert("dept", Value::String(format!("d{}", i % 2)));
        doc.insert("title", Value::String(format!("note {}", i)));
        db.put("users", &format!("u{i}"), &doc).expect("put");
    }
}

#[test]
fn the_secondary_lane_is_created_dropped_and_shown() {
    let (db, dir) = open("secondary");
    seed(&db);
    let rows = db.hql("CREATE INDEX users.age", &HqlParams::new()).expect("create");
    assert_eq!(rows.len(), 1);
    assert_eq!(col(&rows[0], "lane"), Some(&Value::String("secondary".into())));
    assert_eq!(col(&rows[0], "fields"), Some(&Value::String("age".into())));
    let list = db.list_indexes(Some("users"));
    assert_eq!(list.secondary.get("users").map(|v| v.as_slice()), Some(&["age".to_string()][..]));

    // The created index is usable: the hint resolves it.
    let hint = db
        .hql("SELECT name FROM users WHERE age = 20 USE INDEX age", &HqlParams::new())
        .expect("hinted query");
    assert_eq!(hint.len(), 1);

    let shown = db.hql("SHOW INDEXES users", &HqlParams::new()).expect("show");
    assert_eq!(shown.len(), 1);
    assert_eq!(col(&shown[0], "lane"), Some(&Value::String("secondary".into())));

    let dropped = db.hql("DROP INDEX users.age", &HqlParams::new()).expect("drop");
    assert_eq!(col(&dropped[0], "lane"), Some(&Value::String("secondary".into())));
    assert!(db.list_indexes(Some("users")).secondary.is_empty());
    // A missing index is a named error.
    plan_error(&db, "DROP INDEX users.age", "no secondary index");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_composite_lane_round_trips_directions_and_modifiers() {
    let (db, dir) = open("composite");
    seed(&db);
    let rows = db
        .hql(
            "CREATE COMPOSITE INDEX users (dept ASC, age DESC) UNIQUE SPARSE",
            &HqlParams::new(),
        )
        .expect("create composite");
    assert_eq!(col(&rows[0], "lane"), Some(&Value::String("composite".into())));
    assert_eq!(
        col(&rows[0], "fields"),
        Some(&Value::String("dept ASC, age DESC".into()))
    );
    assert_eq!(col(&rows[0], "unique"), Some(&Value::Bool(true)));
    assert_eq!(col(&rows[0], "sparse"), Some(&Value::Bool(true)));
    let id = match col(&rows[0], "id") {
        Some(Value::Int(id)) => *id as u32,
        other => panic!("composite id: {other:?}"),
    };
    let info = db.list_indexes(Some("users")).composite;
    assert_eq!(info.len(), 1);
    assert_eq!(info[0].id, id);
    assert!(info[0].unique && info[0].sparse);
    assert_eq!(info[0].fields[0].direction, "asc");
    assert_eq!(info[0].fields[1].direction, "desc");

    // Re-creating the identical signature is a no-op (no duplicate, same id).
    let again = db
        .hql(
            "CREATE COMPOSITE INDEX users (dept ASC, age DESC) UNIQUE SPARSE",
            &HqlParams::new(),
        )
        .expect("re-create");
    assert_eq!(col(&again[0], "id"), Some(&Value::Int(id as i64)));
    assert_eq!(db.list_indexes(Some("users")).composite.len(), 1);

    // SHOW echoes it.
    let shown = db.hql("SHOW INDEXES users", &HqlParams::new()).expect("show");
    assert!(shown.iter().any(|r| col(r, "lane") == Some(&Value::String("composite".into()))));

    // Drop by signature removes exactly the matching definition.
    db.hql(
        "DROP COMPOSITE INDEX users (dept ASC, age DESC) UNIQUE SPARSE",
        &HqlParams::new(),
    )
    .expect("drop composite");
    assert!(db.list_indexes(Some("users")).composite.is_empty());
    plan_error(
        &db,
        "DROP COMPOSITE INDEX users (dept ASC, age DESC) UNIQUE SPARSE",
        "no composite index",
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_fts_lane_serves_match_and_drops_cleanly() {
    let (db, dir) = open("fts");
    seed(&db);
    db.hql("CREATE FTS INDEX users.title", &HqlParams::new()).expect("create fts");
    assert_eq!(
        db.list_indexes(Some("users")).fts.get("users").map(|v| v.as_slice()),
        Some(&["title".to_string()][..])
    );
    db.hql("DROP FTS INDEX users.title", &HqlParams::new()).expect("drop fts");
    assert!(db.list_indexes(Some("users")).fts.is_empty());
    plan_error(&db, "DROP FTS INDEX users.title", "no fts index");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_vector_lane_carries_its_params() {
    let (db, dir) = open("vector");
    seed(&db);
    let rows = db
        .hql(
            "CREATE VECTOR INDEX users.emb VECTOR 3 COSINE {m: 8, ef_search: 32}",
            &HqlParams::new(),
        )
        .expect("create vector");
    assert_eq!(col(&rows[0], "lane"), Some(&Value::String("vector".into())));
    let vectors = db.list_indexes(Some("users")).vector;
    let defs = vectors.get("users").expect("vector defs");
    assert_eq!(defs.len(), 1);
    assert_eq!(defs[0].field, "emb");
    assert_eq!(defs[0].dim, 3);
    assert_eq!(defs[0].metric, "cosine");
    assert_eq!(defs[0].m, Some(8));
    assert_eq!(defs[0].ef_search, Some(32));

    let shown = db.hql("SHOW INDEXES users", &HqlParams::new()).expect("show");
    let row = shown
        .iter()
        .find(|r| col(r, "lane") == Some(&Value::String("vector".into())))
        .expect("vector row");
    let params = match col(row, "params") {
        Some(Value::String(s)) => s.clone(),
        other => panic!("params: {other:?}"),
    };
    assert!(params.contains("dim=3") && params.contains("m=Some(8)"), "{params}");

    // Refusals: unknown metric, bad dim, bad param name.
    plan_error(
        &db,
        "CREATE VECTOR INDEX users.v2 VECTOR 3 MANHATTAN {}",
        "unknown vector metric",
    );
    plan_error(
        &db,
        "CREATE VECTOR INDEX users.v2 VECTOR 0 COSINE {}",
        "dim",
    );
    plan_error(
        &db,
        "CREATE VECTOR INDEX users.v2 VECTOR 3 COSINE {n: 1}",
        "unknown vector parameter",
    );
    db.hql("DROP VECTOR INDEX users.emb", &HqlParams::new()).expect("drop vector");
    assert!(db.list_indexes(Some("users")).vector.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_traverse_lane_tracks_and_untracks() {
    let (db, dir) = open("traverse");
    db.hql("CREATE TRAVERSE INDEX graph_nodes", &HqlParams::new()).expect("create traverse");
    assert!(db.list_indexes(Some("graph_nodes")).traverse.iter().any(|c| c == "graph_nodes"));
    db.hql("DROP TRAVERSE INDEX graph_nodes", &HqlParams::new()).expect("drop traverse");
    assert!(!db.list_indexes(Some("graph_nodes")).traverse.iter().any(|c| c == "graph_nodes"));
    plan_error(&db, "DROP TRAVERSE INDEX graph_nodes", "no traverse index");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_index_ddl_refusals() {
    parse_error("CREATE INDEX users", "`collection.field`");
    parse_error("CREATE INDEX users.age UNIQUE", "only supported on a composite index");
    parse_error("CREATE COMPOSITE INDEX users (dept ASC, dept DESC)", "duplicate composite field");
    parse_error("CREATE COMPOSITE INDEX users (dept ASC, age DESC) SPARSE", "needs `UNIQUE`");
    parse_error("CREATE VECTOR INDEX users.emb", "VECTOR <dim> <metric>");
    // The parameter name is validated at lowering (the vector clause is lowered).
    match hakodb::hql::lower(
        &hakodb::hql::parse("CREATE VECTOR INDEX users.emb VECTOR 3 COSINE {dim: 1}")
            .expect("parse")[0],
        &HqlParams::new(),
    ) {
        Err(HqlError::Plan { message }) => assert!(message.contains("unknown vector parameter"), "{message}"),
        other => panic!("expected a plan error, got {other:?}"),
    }
    parse_error("DROP INDEX users.age UNIQUE", "only supported on a composite index");
    let (db, dir) = open("refuse");
    plan_error(&db, "BATCH; CREATE INDEX users.age; END", "write statements only");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_ddl_created_index_is_hintable_by_its_address() {
    let (db, dir) = open("hint");
    seed(&db);
    db.hql("CREATE COMPOSITE INDEX users (dept ASC, age ASC)", &HqlParams::new())
        .expect("create composite");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));
    // The #753 hint names the composite by its comma-joined fields.
    let rows = db
        .hql(
            "SELECT age FROM users WHERE dept = 'd0' AND age >= 20 REQUIRE INDEX dept,age",
            &HqlParams::new(),
        )
        .expect("hinted composite");
    assert_eq!(rows.len(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}

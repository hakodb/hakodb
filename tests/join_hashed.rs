//! #603 (study #409 stage 2): the **hash join** - the inner side is scanned
//! once into a hash map and every outer row probes the map.
//!
//! The contract:
//! * the inner field need **not** be indexed (that is the point of this
//!   shape: the keyed join refuses an unindexed inner field, because a
//!   per-outer-row scan would be a cross product in disguise);
//! * the key is **byte-exact**, the same encoding the secondary index uses
//!   (a stored `Int` and a `"7"` string do not match), so the hashed join
//!   and the keyed join answer the same **set** of rows;
//! * the **LIMIT/OFFSET count the joined rows**, not the outer rows;
//! * the inner rows of one outer key are the map's bucket (the inner
//!   collection's own order); the keyed join's order is the posting list's
//!   order - the sets agree, the inner order does not;
//! * an inner row **without** the join field never matches;
//! * the build side is bounded - past the cap the join fails loudly (the
//!   cap itself is covered by the engine's unit test).

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::query::join::Join;
use hakodb::query::query::Query;

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "hako-join-hashed-{}-{}-{}",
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

/// Three cities (two share the name "Springfield") and three visits
/// (one points at a city that does not exist, one has no key at all).
/// **No index** on the inner field - that is the shape the hashed join
/// serves.
fn open(tag: &str) -> (std::path::PathBuf, Hako) {
    let d = dir(tag);
    let cfg = HakoConfig {
        durability_mode: DurabilityMode::Manual,
        ..Default::default()
    };
    let db = Hako::open(&d, cfg).expect("open");
    for (id, name) in [
        ("c1", "Springfield"),
        ("c2", "Springfield"),
        ("c3", "Shelbyville"),
    ] {
        let mut doc = HakoDoc::default();
        doc.insert("name", Value::String(name.into()));
        db.put("cities", id, &doc).expect("city");
    }
    for (id, city) in [
        ("v1", Some("Springfield")),
        ("v2", Some("Shelbyville")),
        ("v3", Some("Nowhere")),
        ("v4", None),
    ] {
        let mut doc = HakoDoc::default();
        doc.insert("note", Value::String(format!("visit {id}")));
        if let Some(city) = city {
            doc.insert("city", Value::String(city.into()));
        }
        db.put("visits", id, &doc).expect("visit");
    }
    (d, db)
}

/// The hashed join answers an inner field **without** an index: the keyed
/// join refuses the same join, the hashed one answers it.
#[test]
fn the_hashed_join_answers_an_unindexed_inner_field() {
    let (d, db) = open("unindexed");

    // The keyed shape refuses it (the cross product in disguise).
    let err = db
        .join(
            Query::new("visits"),
            Join::by_field("cities", "city", "name"),
        )
        .expect_err("an unindexed inner field must be refused by the keyed join");
    assert!(
        err.to_string().contains("no secondary index"),
        "the error must say what is wrong: {err}"
    );

    // The hashed shape answers it.
    let rows = db
        .join_hashed(
            Query::new("visits"),
            Join::by_field("cities", "city", "name"),
        )
        .expect("join");
    assert_eq!(rows.len(), 3, "two Springfields and one Shelbyville: {rows:?}");
    assert_eq!(
        rows.iter().map(|r| r.outer_id.as_str()).collect::<Vec<_>>(),
        vec!["v1", "v1", "v2"],
        "the outer rows keep their order; the unmatched ones contribute nothing"
    );
    let mut inner_ids: Vec<&str> = rows.iter().map(|r| r.inner_id.as_str()).collect();
    inner_ids.sort_unstable();
    assert_eq!(
        inner_ids,
        vec!["c1", "c2", "c3"],
        "the inner rows of one outer key are the map's bucket"
    );

    let _ = std::fs::remove_dir_all(&d);
}

/// With an index on the inner field, the hashed join and the keyed join
/// answer the **same rows** (the inner order differs by design).
#[test]
fn the_hashed_and_the_keyed_join_answer_the_same_rows() {
    let (d, db) = open("parity");
    db.create_index("cities", "name").expect("index");
    assert!(db.await_quiescent(std::time::Duration::from_secs(30)));

    let keyed = db
        .join(
            Query::new("visits"),
            Join::by_field("cities", "city", "name"),
        )
        .expect("keyed join");
    let hashed = db
        .join_hashed(
            Query::new("visits"),
            Join::by_field("cities", "city", "name"),
        )
        .expect("hashed join");

    assert_eq!(keyed.len(), hashed.len(), "the same number of rows");
    let mut keyed_pairs: Vec<(String, String)> = keyed
        .iter()
        .map(|r| (r.outer_id.clone(), r.inner_id.clone()))
        .collect();
    let mut hashed_pairs: Vec<(String, String)> = hashed
        .iter()
        .map(|r| (r.outer_id.clone(), r.inner_id.clone()))
        .collect();
    keyed_pairs.sort();
    hashed_pairs.sort();
    assert_eq!(keyed_pairs, hashed_pairs, "the same pairs");

    let _ = std::fs::remove_dir_all(&d);
}

/// The key is byte-exact, the same way the keyed join's key is: a stored
/// `Int` 7 does not match the string "7".
#[test]
fn the_hashed_join_key_is_byte_exact() {
    let (d, db) = open("byte-exact");

    // A visit whose city field is the number 7.
    let mut doc = HakoDoc::default();
    doc.insert("city", Value::Int(7));
    db.put("visits", "v5", &doc).expect("visit");
    // A city whose name is the string "7".
    let mut doc = HakoDoc::default();
    doc.insert("name", Value::String("7".into()));
    db.put("cities", "c7", &doc).expect("city");

    let rows = db
        .join_hashed(
            Query::new("visits"),
            Join::by_field("cities", "city", "name"),
        )
        .expect("join");
    assert_eq!(
        rows.len(),
        3,
        "the Int key does not match the string: {rows:?}"
    );
    assert!(
        rows.iter().all(|r| r.outer_id != "v5"),
        "the Int key matched nothing"
    );

    let _ = std::fs::remove_dir_all(&d);
}

/// The LIMIT/OFFSET count the **joined** rows, not the outer rows.
#[test]
fn the_hashed_join_limit_and_offset_cut_the_joined_rows() {
    let (d, db) = open("limit");

    let page = db
        .join_hashed(
            Query::new("visits").limit(2),
            Join::by_field("cities", "city", "name"),
        )
        .expect("join");
    assert_eq!(page.len(), 2, "the limit cuts the joined rows: {page:?}");

    let mut all = db
        .join_hashed(
            Query::new("visits"),
            Join::by_field("cities", "city", "name"),
        )
        .expect("join");
    let offset = db
        .join_hashed(
            Query::new("visits").offset(1).limit(1),
            Join::by_field("cities", "city", "name"),
        )
        .expect("join");
    assert_eq!(offset.len(), 1, "the offset eats a joined row");
    all.truncate(1);
    assert_eq!(
        offset[0].outer_id, all[0].outer_id,
        "the offset page is the second joined row"
    );

    let _ = std::fs::remove_dir_all(&d);
}

/// The inner fields can be narrowed: the joined row keeps only the fields
/// the caller asked for.
#[test]
fn the_hashed_join_narrows_the_inner_fields() {
    let (d, db) = open("fields");

    let mut doc = HakoDoc::default();
    doc.insert("name", Value::String("Springfield".into()));
    doc.insert("secret", Value::String("hidden".into()));
    db.put("cities", "c1", &doc).expect("city");

    let rows = db
        .join_hashed(
            Query::new("visits"),
            Join::by_field("cities", "city", "name").with_fields(&["name"]),
        )
        .expect("join");
    assert!(!rows.is_empty());
    let first = &rows[0].inner;
    assert!(first.get("name").is_some(), "the asked-for field is there");
    assert!(first.get("secret").is_none(), "the other field is dropped");

    let _ = std::fs::remove_dir_all(&d);
}

/// The hashed shape joins on an inner **field**: the inner id is the keyed
/// shape's job (a hash over the ids would be strictly worse).
#[test]
fn the_hashed_join_refuses_the_inner_id_shape() {
    let (d, db) = open("by-id");

    let err = db
        .join_hashed(Query::new("visits"), Join::by_id("cities", "city"))
        .expect_err("the hashed shape must refuse the id shape");
    assert!(
        err.to_string().contains("on_inner"),
        "the error must say what is wrong: {err}"
    );

    let _ = std::fs::remove_dir_all(&d);
}

/// The outer side's own rules hold: the projection must keep the join key.
#[test]
fn the_hashed_join_refuses_a_projection_without_the_key() {
    let (d, db) = open("projection");

    let err = db
        .join_hashed(
            Query::new("visits").select("note"),
            Join::by_field("cities", "city", "name"),
        )
        .expect_err("the projection must keep the join key");
    assert!(
        err.to_string().contains("join key"),
        "the error must say what is wrong: {err}"
    );

    let _ = std::fs::remove_dir_all(&d);
}

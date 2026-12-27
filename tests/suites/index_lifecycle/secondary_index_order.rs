//! #472: the secondary index must order its postings by the VALUE they
//! encode.
//!
//! The raw key bytes are not order-preserving - two's-complement Ints put
//! the negatives after the positives, the Strings are length-first - so an
//! index-served ORDER BY answered in the encoded order, a range across zero
//! panicked ("range start is greater than range end in BTreeMap") and a
//! string range dropped the rows it should keep.
//!
//! Every query runs twice: once on a collection with a secondary index and
//! once on an identical collection without one. The two must answer the
//! same rows - and, when the query asks for an order, in the same order.

use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "hako-secondary-order-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&path);
    path
}

fn ids(db: &Hako, q: Query) -> Vec<String> {
    db.query(q)
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

/// The same ROW SET (the order is not part of the contract).
fn same_set(db: &Hako, tag: &str, q: impl Fn(&str) -> Query) {
    let mut indexed = ids(db, q("idx"));
    let mut scanned = ids(db, q("scan"));
    indexed.sort();
    scanned.sort();
    assert_eq!(
        indexed, scanned,
        "the index plan and the scan plan disagree: {tag}"
    );
}

/// The same rows IN THE SAME ORDER (the ORDER BY is part of the contract).
fn same_order(db: &Hako, tag: &str, q: impl Fn(&str) -> Query) {
    let indexed = ids(db, q("idx"));
    let scanned = ids(db, q("scan"));
    assert_eq!(
        indexed, scanned,
        "the index plan and the scan plan disagree: {tag}"
    );
}

/// Seed the same documents into "idx" (indexed) and "scan" (not indexed).
fn seed(db: &Hako, docs: &[(String, HakoDoc)]) {
    let mut batch = Vec::new();
    for (id, doc) in docs {
        for col in ["idx", "scan"] {
            batch.push(BatchMutation::Put {
                collection: col.into(),
                doc_id: id.clone(),
                doc: doc.clone(),
            });
        }
    }
    db.write_batch(batch).expect("seed");
}

/// The index must be READY before the planner may use it, else the query
/// silently takes the scan path and the test proves nothing.
fn ready(db: &Hako) {
    assert!(
        db.await_quiescent(std::time::Duration::from_secs(60)),
        "the index backfill did not settle"
    );
}

/// A range that spans zero: the encoded bounds used to be inverted (the
/// negatives sort AFTER the positives in the byte order) and the range
/// panicked.
#[test]
fn a_range_across_zero_selects_the_same_rows() {
    let dir = temp_dir("span-zero");
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");

    let mut docs = Vec::new();
    for i in 0..41 {
        let mut doc = HakoDoc::default();
        doc.insert("score", Value::Int(i as i64 - 20));
        docs.push((format!("d{i:03}"), doc));
    }
    seed(&db, &docs);
    db.create_index("idx", "score").expect("secondary");
    ready(&db);

    same_set(&db, "span-zero", |c| {
        Query::new(c)
            .where_filter("score", Operator::Gte, Value::Int(-10))
            .where_filter("score", Operator::Lte, Value::Int(10))
    });
    same_set(&db, "negatives-only", |c| {
        Query::new(c)
            .where_filter("score", Operator::Gte, Value::Int(-15))
            .where_filter("score", Operator::Lte, Value::Int(-5))
    });
    same_set(&db, "positives-only", |c| {
        Query::new(c)
            .where_filter("score", Operator::Gte, Value::Int(5))
            .where_filter("score", Operator::Lte, Value::Int(15))
    });
    // ... and the same range WITH an ORDER BY: the index order is the value
    // order, so the rows come back sorted.
    same_order(&db, "span-zero-order", |c| {
        Query::new(c)
            .where_filter("score", Operator::Gte, Value::Int(-10))
            .where_filter("score", Operator::Lte, Value::Int(10))
            .order_by("score", true)
    });

    let _ = std::fs::remove_dir_all(&dir);
}

/// An ORDER BY that rides the index must answer in the VALUE order. The
/// encoded order is length-first for the strings, so "z" used to come
/// before "aa".
#[test]
fn an_index_served_order_by_is_the_value_order() {
    let dir = temp_dir("string-order");
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");

    let mut names: Vec<String> = (0..24).map(|i| format!("aa{i:02}")).collect();
    names.push("z".to_string());
    names.push("b".to_string());
    let mut docs = Vec::new();
    for (i, name) in names.iter().enumerate() {
        let mut doc = HakoDoc::default();
        doc.insert("name", Value::String(name.clone()));
        docs.push((format!("d{i:03}"), doc));
    }
    seed(&db, &docs);
    db.create_index("idx", "name").expect("secondary");
    ready(&db);

    same_order(&db, "asc", |c| Query::new(c).order_by("name", true));
    same_order(&db, "desc", |c| Query::new(c).order_by("name", false));
    same_order(&db, "asc-limit", |c| {
        Query::new(c).order_by("name", true).limit(5)
    });
    same_order(&db, "desc-limit", |c| {
        Query::new(c).order_by("name", false).limit(5)
    });
    // The cursor is a VALUE cursor: it must cut in the value order. The
    // encoded order put the one-byte names first, so "b" and "z" used to
    // fall behind the anchor instead of after it.
    let after = ids(
        &db,
        Query::new("idx")
            .order_by("name", true)
            .start_after(vec![Value::String("aa10".into())]),
    );
    let mut expected: Vec<(String, String)> = names
        .iter()
        .enumerate()
        .map(|(i, n)| (n.clone(), format!("d{i:03}")))
        .collect();
    expected.sort();
    let expected: Vec<String> = expected
        .iter()
        .filter(|(n, _)| n.as_str() > "aa10")
        .map(|(_, id)| id.clone())
        .collect();
    assert_eq!(
        after, expected,
        "the cursor must cut in the value order, not in the encoded order"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A string range with unequal-length bounds used to drop the rows whose
/// value sorts inside the range ("aa" is between "a" and "c").
#[test]
fn a_string_range_keeps_the_rows_inside_the_range() {
    let dir = temp_dir("string-range");
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");

    let mut docs = Vec::new();
    for (i, name) in ["a", "aa", "b", "bb", "c", "d", "z"].iter().enumerate() {
        let mut doc = HakoDoc::default();
        doc.insert("name", Value::String((*name).into()));
        docs.push((format!("d{i:03}"), doc));
    }
    seed(&db, &docs);
    db.create_index("idx", "name").expect("secondary");
    ready(&db);

    same_set(&db, "a-c", |c| {
        Query::new(c)
            .where_filter("name", Operator::Gte, Value::String("a".into()))
            .where_filter("name", Operator::Lte, Value::String("c".into()))
    });
    same_set(&db, "aa-c", |c| {
        Query::new(c)
            .where_filter("name", Operator::Gte, Value::String("aa".into()))
            .where_filter("name", Operator::Lte, Value::String("c".into()))
    });
    same_order(&db, "a-c-order", |c| {
        Query::new(c)
            .where_filter("name", Operator::Gte, Value::String("a".into()))
            .where_filter("name", Operator::Lte, Value::String("c".into()))
            .order_by("name", true)
    });

    let _ = std::fs::remove_dir_all(&dir);
}

/// The persisted snapshot must still load: the fix changes the ORDER of the
/// entries inside the snapshot, not the bytes.
#[test]
fn the_index_snapshot_survives_a_reopen() {
    let dir = temp_dir("reopen");
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    {
        let db = Hako::open(&dir, cfg.clone()).expect("open");
        let mut docs = Vec::new();
        for i in 0..12 {
            let mut doc = HakoDoc::default();
            doc.insert("name", Value::String(format!("n{i:02}")));
            docs.push((format!("d{i:02}"), doc));
        }
        seed(&db, &docs);
        db.create_index("idx", "name").expect("secondary");
        ready(&db);
        db.export_index_snapshot().expect("snapshot");
    }
    {
        // The reopen restores the index from the snapshot (the WAL tails
        // match), so the restored postings must still answer in the value
        // order.
        let db = Hako::open(&dir, cfg).expect("reopen");
        ready(&db);
        let rows = ids(&db, Query::new("idx").order_by("name", true));
        let mut expected: Vec<String> = (0..12).map(|i| format!("d{i:02}")).collect();
        expected.sort();
        assert_eq!(rows, expected, "the restored index must answer in the value order");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A range that cannot match must answer the empty set, not panic: the
/// bounds reach the map as `start > end`, which the BTreeMap rejects.
#[test]
fn an_impossible_range_answers_nothing() {
    let dir = temp_dir("impossible");
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");

    let mut docs = Vec::new();
    for i in 0..21 {
        let mut doc = HakoDoc::default();
        doc.insert("score", Value::Int(i as i64 - 10));
        docs.push((format!("d{i:03}"), doc));
    }
    seed(&db, &docs);
    db.create_index("idx", "score").expect("secondary");
    ready(&db);

    // the bounds cannot match: the start is above the end
    same_set(&db, "inverted", |c| {
        Query::new(c)
            .where_filter("score", Operator::Gte, Value::Int(10))
            .where_filter("score", Operator::Lte, Value::Int(-10))
    });
    // the same value as an inclusive start and an exclusive end (the
    // cursor rides the index scan, so the query asks for an order)
    let mut q = Query::new("idx").order_by("score", true);
    q.start_at = Some(vec![Value::Int(0)]);
    q.end_before = Some(vec![Value::Int(0)]);
    let rows = ids(&db, q);
    assert!(
        rows.is_empty(),
        "the impossible cursor must answer no rows: {rows:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// #802: the chunked posting map (several chunks at 300 distinct keys) must
/// keep range/point/cursor/offset walks identical to the scan oracle across
/// inserts, deletes and a snapshot reopen.
#[test]
fn chunked_index_range_cursor_and_offset_walks_match_the_scan_oracle() {
    let dir = temp_dir("chunked-walk");
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    {
        let db = Hako::open(&dir, cfg.clone()).expect("open");
        let mut docs = Vec::new();
        for i in 0..300usize {
            let mut doc = HakoDoc::default();
            doc.insert("rank", Value::Int(i as i64));
            // Duplicate bucket for the range-set parity below.
            doc.insert("bucket", Value::Int((i % 17) as i64));
            docs.push((format!("d{i:04}"), doc));
        }
        seed(&db, &docs);
        db.create_index("idx", "rank").expect("rank index");
        db.create_index("idx", "bucket").expect("bucket index");
        ready(&db);

        let check = |db: &Hako, label: &str| {
            for (asc, offset, limit) in [
                (true, 0usize, 25usize),
                (true, 1, 20),
                (true, 63, 10),
                (true, 64, 10),
                (true, 128, 30),
                (true, 299, 5),
                (true, 400, 5),
                (false, 0, 25),
                (false, 64, 10),
                (false, 250, 40),
            ] {
                let base = |c: &str| {
                    Query::new(c)
                        .order_by("rank", asc)
                        .offset(offset)
                        .limit(limit)
                };
                same_order(db, &format!("{label} asc={asc} off={offset}"), base);
            }
            // Cursor anchors around chunk boundaries.
            for asc in [true, false] {
                for anchor in [0i64, 63, 64, 127, 128, 299] {
                    let base = |c: &str| {
                        let mut q = Query::new(c).order_by("rank", asc);
                        if asc {
                            q.start_after = Some(vec![Value::Int(anchor)]);
                        } else {
                            q.end_before = Some(vec![Value::Int(anchor)]);
                        }
                        q
                    };
                    same_order(db, &format!("{label} cursor asc={asc} anchor={anchor}"), base);
                }
            }
            // Multi-doc buckets: range sets agree with the scan (order is
            // the same within a bucket; the set check covers unordered).
            same_set(db, &format!("{label} bucket-range"), |c| {
                Query::new(c)
                    .where_filter("bucket", Operator::Gte, Value::Int(3))
                    .where_filter("bucket", Operator::Lte, Value::Int(11))
            });
            // Point lookup on both sides of a chunk and at the end.
            for key in [0i64, 63, 64, 127, 200, 299, 350] {
                let q = |c: &str| {
                    Query::new(c).where_filter("rank", Operator::Eq, Value::Int(key))
                };
                let mut got = ids(db, q("idx"));
                let mut want = ids(db, q("scan"));
                got.sort();
                want.sort();
                assert_eq!(got, want, "{label} point {key}");
            }
        };
        check(&db, "initial");

        // Delete rows across chunk boundaries, then re-check.
        for i in (0..300).step_by(7) {
            db.delete("idx", &format!("d{i:04}")).expect("delete idx");
            db.delete("scan", &format!("d{i:04}")).expect("delete scan");
        }
        ready(&db);
        check(&db, "deleted");
        db.export_index_snapshot().expect("snapshot");
    }
    {
        let db = Hako::open(&dir, cfg).expect("reopen");
        ready(&db);
        for asc in [true, false] {
            for (offset, limit) in [(0usize, 25usize), (64, 10), (250, 40)] {
                let base = |c: &str| {
                    Query::new(c)
                        .order_by("rank", asc)
                        .offset(offset)
                        .limit(limit)
                };
                same_order(&db, &format!("reopen asc={asc} off={offset}"), base);
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same for the numeric types: the two's-complement bytes and the raw
/// IEEE bits put the negatives after the positives.
#[test]
fn the_numbers_sort_by_value() {
    let dir = temp_dir("numbers");
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    let db = Hako::open(&dir, cfg).expect("open");

    let mut docs = Vec::new();
    for i in 0..20 {
        let mut doc = HakoDoc::default();
        doc.insert("score", Value::Int(i as i64 - 10));
        doc.insert("ratio", Value::Float((i as f64 - 10.0) / 4.0));
        docs.push((format!("d{i:03}"), doc));
    }
    seed(&db, &docs);
    db.create_index("idx", "score").expect("secondary int");
    db.create_index("idx", "ratio").expect("secondary float");
    ready(&db);

    same_order(&db, "int-asc", |c| Query::new(c).order_by("score", true));
    same_order(&db, "int-desc", |c| Query::new(c).order_by("score", false));
    same_order(&db, "float-asc", |c| Query::new(c).order_by("ratio", true));
    same_order(&db, "float-desc", |c| Query::new(c).order_by("ratio", false));
    same_set(&db, "float-range", |c| {
        Query::new(c)
            .where_filter("ratio", Operator::Gte, Value::Float(-1.0))
            .where_filter("ratio", Operator::Lte, Value::Float(1.0))
    });

    let _ = std::fs::remove_dir_all(&dir);
}

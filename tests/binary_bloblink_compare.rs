//! #532: a Binary filter must compare an out-of-line blob field by its
//! bytes. The stored blob decodes to `Value::BlobLink`, which shares the
//! Binary type weight and falls through the `Ord` fallback as `Equal` —
//! so every Binary `Eq` matched every blob field, whatever the bytes.
use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::Hako;
use hakodb::query::filter::Operator;
use hakodb::query::query::Query;

fn open_db(dir: &std::path::Path) -> Hako {
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    Hako::open(dir, cfg).expect("open")
}

fn open_db_threshold(dir: &std::path::Path, threshold: usize) -> Hako {
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    cfg.value_blob_threshold_bytes = threshold;
    Hako::open(dir, cfg).expect("open")
}

fn quiesce(db: &Hako) {
    assert!(
        db.await_quiescent(std::time::Duration::from_secs(60)),
        "the engine never went quiescent"
    );
}

fn tmp(label: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "hakodb-532-{}-{}",
        label,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn ids(db: &Hako, q: Query) -> Vec<String> {
    let mut out: Vec<String> = db
        .query(q)
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    out.sort();
    out
}

const SMALL: &[u8] = b"tok000001";

fn seed(db: &Hako) {
    // Blob bytes drain on flush/quiesce (Manual durability); the
    // comparisons below read the stored bytes, so settle first.
    let mut big = HakoDoc::default();
    big.insert("token", Value::Binary(vec![7u8; 1024 * 1024]));
    db.put("recs", "big", &big).expect("put big");
    let mut small = HakoDoc::default();
    small.insert("token", Value::Binary(SMALL.to_vec()));
    db.put("recs", "small", &small).expect("put small");
    assert!(
        db.await_quiescent(std::time::Duration::from_secs(60)),
        "the engine never went quiescent"
    );
}

/// HIGH 3 (re-review): an unresolved BlobLink/Binary comparison fails
/// closed for EVERY operator — "not proven equal" is not "proven
/// unequal", so `Ne` must not fabricate a match on the raw link.
#[test]
fn unresolved_mixed_pair_fails_closed_for_ne_too() {
    use hakodb::query::filter::compare_values;
    let link = Value::BlobLink { offset: 0, len: 9 };
    let bin = Value::Binary(SMALL.to_vec());
    assert!(!compare_values(&link, &Operator::Eq, &bin));
    assert!(!compare_values(&link, &Operator::Ne, &bin));
    assert!(!compare_values(&link, &Operator::Gt, &bin));
    assert!(!compare_values(&bin, &Operator::Ne, &link));
}

/// The **String** arm of the same hole: the link does not record whether
/// the field was a String or a Binary, so a BlobLink against a String is
/// undecided too. The weight fallback made `Ne` TRUE there ("proven
/// unequal" for a value nobody compared) — the manager-less watch path
/// hits exactly that.
#[test]
fn unresolved_blob_string_pair_fails_closed() {
    use hakodb::query::filter::compare_values;
    let link = Value::BlobLink { offset: 0, len: 9 };
    let text = Value::String("tok000001".to_string());
    assert!(!compare_values(&link, &Operator::Eq, &text));
    assert!(!compare_values(&link, &Operator::Ne, &text));
    assert!(!compare_values(&text, &Operator::Ne, &link));
}

fn eq_token(v: Value) -> Query {
    Query::new("recs").where_filter("token", Operator::Eq, v)
}

#[test]
fn binary_filter_compares_blob_bytes() {
    let dir = tmp("blob-bytes");
    let db = open_db(&dir);
    seed(&db);

    // The issue reproduction: a 9-byte filter must not match the 1 MiB blob.
    assert_eq!(
        ids(&db, eq_token(Value::Binary(SMALL.to_vec()))),
        vec!["small"],
        "Eq with different bytes must not match the blob"
    );
    // Identical bytes DO match the blob (resolved, not fail-closed).
    assert_eq!(
        ids(&db, eq_token(Value::Binary(vec![7u8; 1024 * 1024]))),
        vec!["big"],
        "Eq with the blob's own bytes must match it"
    );
    // Same length, different bytes: length alone must not decide.
    assert_eq!(
        ids(&db, eq_token(Value::Binary(vec![9u8; 1024 * 1024]))),
        Vec::<String>::new(),
        "Eq with same-length different bytes must not match the blob"
    );
    // Ne is the mirror: the blob differs from the 9-byte filter.
    let ne = Query::new("recs").where_filter("token", Operator::Ne, Value::Binary(SMALL.to_vec()));
    assert_eq!(ids(&db, ne), vec!["big"], "Ne must include the differing blob");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn binary_filter_compares_blob_bytes_with_index() {
    let dir = tmp("blob-bytes-idx");
    let db = open_db(&dir);
    seed(&db);
    db.create_index("recs", "token").expect("index");
    assert!(
        db.await_quiescent(std::time::Duration::from_secs(60)),
        "the engine never went quiescent"
    );

    assert_eq!(
        ids(&db, eq_token(Value::Binary(SMALL.to_vec()))),
        vec!["small"],
        "indexed Eq with different bytes must not match the blob"
    );
    assert_eq!(
        ids(&db, eq_token(Value::Binary(vec![7u8; 1024 * 1024]))),
        vec!["big"],
        "indexed Eq with the blob's own bytes must match it (sweep fallback resolved)"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// #540: the same hole for String fields. Offload side-loads any field
/// over the threshold, String included; a String Eq filter against the
/// resulting BlobLink answered zero rows (type-weight fallback).
#[test]
fn string_filter_matches_blob_string() {
    let marker: String = "match-me-".repeat(2048); // 18 KiB > 16 KiB threshold
    let other: String = "diff-".repeat(4096);
    assert!(marker.len() > 16 * 1024 && other.len() > 16 * 1024);

    let seed_strings = |db: &Hako| {
        let mut batch = Vec::new();
        for i in 0..100usize {
            let mut d = HakoDoc::default();
            let payload = if i % 10 == 0 { &marker } else { &other };
            d.insert("payload", Value::String(payload.clone()));
            batch.push(hakodb::engine::BatchMutation::Put {
                collection: "strings".into(),
                doc_id: format!("d{i:03}"),
                doc: d,
            });
        }
        db.write_batch(batch).expect("seed");
        quiesce(db);
    };
    let expected: Vec<String> = (0..100usize)
        .filter(|i| i % 10 == 0)
        .map(|i| format!("d{i:03}"))
        .collect();
    let q = || {
        Query::new("strings").where_filter("payload", Operator::Eq, Value::String(marker.clone()))
    };

    // Blob threshold: decoded + projected lanes must both find the 10.
    let dir = tmp("blob-string");
    let db = open_db_threshold(&dir, 16 * 1024);
    seed_strings(&db);
    assert_eq!(ids(&db, q()), expected, "Eq String on a blob field (decoded lane)");
    let mut proj: Vec<String> = db
        .query_projected(q(), &["payload".to_string()])
        .expect("projected")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    proj.sort();
    assert_eq!(proj, expected, "Eq String on a blob field (projected lane)");
    let _ = std::fs::remove_dir_all(&dir);

    // Inline control (threshold above the payload): unchanged semantics.
    let dir = tmp("inline-string");
    let db = open_db_threshold(&dir, 1024 * 1024);
    seed_strings(&db);
    assert_eq!(ids(&db, q()), expected, "Eq String inline control");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Indexed plan actually taken: >50×worker_count rows so the planner's
/// index heuristic engages (the 2-doc tests above ride the sweep). The
/// mismatch shape must still not match the blob.
///
/// #567: the index here holds **one blob key** (the 1 MB document) next
/// to the inline keys, so the index cannot claim the `Binary` filter -
/// the exact-key probe is for the value's own type and the blob's link
/// key hides the row - and the plan fails closed to the sweep. The
/// answer is unchanged; the plan is the sweep.
///
/// The control (the same shape **without** the blob document) keeps the
/// index plan: the index holds no blob key, so the claim holds.
#[test]
fn binary_filter_indexed_plan_matches() {
    let dir = tmp("blob-idxplan");
    let db = open_db(&dir);
    let mut batch = Vec::new();
    for i in 0..1000usize {
        let mut d = HakoDoc::default();
        d.insert("token", Value::Binary(format!("tok{i:06}").into_bytes()));
        batch.push(hakodb::engine::BatchMutation::Put {
            collection: "recs".into(),
            doc_id: format!("d{i:04}"),
            doc: d,
        });
    }
    let mut big = HakoDoc::default();
    big.insert("token", Value::Binary(vec![7u8; 1024 * 1024]));
    batch.push(hakodb::engine::BatchMutation::Put {
        collection: "recs".into(),
        doc_id: "big".into(),
        doc: big,
    });
    db.write_batch(batch).expect("seed");
    db.create_index("recs", "token").expect("index");
    quiesce(&db);

    let q = eq_token(Value::Binary(b"tok000123".to_vec()));
    let plan = db.explain(q.clone()).expect("explain");
    assert!(
        !matches!(
            plan.scan,
            hakodb::query::plan::ScanType::SecondaryIndex { .. }
                | hakodb::query::plan::ScanType::UnionIndex { .. }
        ),
        "an index that holds a blob key must not claim the filter, got {:?}",
        plan.scan
    );
    assert_eq!(
        ids(&db, q),
        vec!["d0123"],
        "the sweep must find the inline doc and not the blob"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The control: the same shape **without** the blob-backed document - the
/// index holds no blob key, so the index plan is taken and the answer is
/// the same.
#[test]
fn binary_filter_indexed_plan_without_a_blob_key() {
    let dir = tmp("blob-idxplan-noblob");
    let db = open_db(&dir);
    let mut batch = Vec::new();
    for i in 0..1000usize {
        let mut d = HakoDoc::default();
        d.insert("token", Value::Binary(format!("tok{i:06}").into_bytes()));
        batch.push(hakodb::engine::BatchMutation::Put {
            collection: "recs".into(),
            doc_id: format!("d{i:04}"),
            doc: d,
        });
    }
    db.write_batch(batch).expect("seed");
    db.create_index("recs", "token").expect("index");
    quiesce(&db);

    let q = eq_token(Value::Binary(b"tok000123".to_vec()));
    let plan = db.explain(q.clone()).expect("explain");
    assert!(
        matches!(
            plan.scan,
            hakodb::query::plan::ScanType::SecondaryIndex { .. }
                | hakodb::query::plan::ScanType::UnionIndex { .. }
        ),
        "expected an index plan at 1000 rows, got {:?}",
        plan.scan
    );
    assert_eq!(
        ids(&db, q),
        vec!["d0123"],
        "indexed Eq must find the inline doc"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// `In` resolves per element type in the sweep path (#538 scope);
/// multi-predicate filters on one blob field decide by the same bytes.
#[test]
fn binary_in_and_multi_predicate_match() {
    let dir = tmp("blob-in");
    let db = open_db(&dir);
    let mut big = HakoDoc::default();
    big.insert("token", Value::Binary(vec![7u8; 1024 * 1024]));
    db.put("recs", "big", &big).expect("put big");
    let mut small = HakoDoc::default();
    small.insert("token", Value::Binary(SMALL.to_vec()));
    db.put("recs", "small", &small).expect("put small");
    quiesce(&db);

    let in_q = Query::new("recs").where_filter(
        "token",
        Operator::In,
        Value::Array(vec![Value::Binary(SMALL.to_vec()), Value::Binary(b"nope".to_vec())]),
    );
    assert_eq!(ids(&db, in_q), vec!["small"], "In resolves the matching element");

    let in_big = Query::new("recs").where_filter(
        "token",
        Operator::In,
        Value::Array(vec![Value::Binary(vec![7u8; 1024 * 1024])]),
    );
    assert_eq!(ids(&db, in_big), vec!["big"], "In with the blob's bytes matches it");

    let multi = Query::new("recs")
        .where_filter("token", Operator::Eq, Value::Binary(vec![7u8; 1024 * 1024]))
        .where_filter("token", Operator::Ne, Value::Binary(SMALL.to_vec()));
    assert_eq!(ids(&db, multi), vec!["big"], "two predicates on the blob field agree");

    let _ = std::fs::remove_dir_all(&dir);
}

/// Unindexed ORDER BY over a blob field sorts by the resolved values
/// (the indexed order is #567's hole, not asserted here).
#[test]
fn blob_field_order_by_unindexed() {
    let dir = tmp("blob-order");
    let db = open_db_threshold(&dir, 16 * 1024);
    for (id, first) in [("third", b'c'), ("first", b'a'), ("second", b'b')] {
        let mut d = HakoDoc::default();
        let mut payload = vec![first; 20 * 1024];
        payload[1] = b'x';
        d.insert("payload", Value::String(String::from_utf8(payload).unwrap()));
        db.put("strings", id, &d).expect("put");
    }
    quiesce(&db);

    let ordered: Vec<String> = db
        .query(Query::new("strings").order_by("payload", true))
        .expect("query")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(ordered, vec!["first", "second", "third"]);

    let _ = std::fs::remove_dir_all(&dir);
}

/// #566: `NotIn`/`Between` carry array right-hand sides too — they must
/// decide on the resolved bytes, with the same verdict inline and blob
/// fields give (the parity rule). Binary side first.
#[test]
fn binary_notin_between_match_inline() {
    let big_bytes = vec![7u8; 1024 * 1024];
    let seed = |db: &Hako| {
        let mut big = HakoDoc::default();
        big.insert("token", Value::Binary(big_bytes.clone()));
        db.put("recs", "big", &big).expect("put big");
        let mut small = HakoDoc::default();
        small.insert("token", Value::Binary(SMALL.to_vec()));
        db.put("recs", "small", &small).expect("put small");
        quiesce(db);
    };
    let dir_blob = tmp("blob-notin");
    let blob_db = open_db(&dir_blob);
    seed(&blob_db);
    let dir_inline = tmp("inline-notin");
    let inline_db = open_db_threshold(&dir_inline, 2 * 1024 * 1024);
    seed(&inline_db);

    let cases: Vec<(Query, Vec<&str>, &str)> = vec![
        (
            Query::new("recs").where_filter(
                "token",
                Operator::NotIn,
                Value::Array(vec![Value::Binary(SMALL.to_vec())]),
            ),
            vec!["big"],
            "NotIn [small]: blob bytes differ, inline small is listed",
        ),
        (
            Query::new("recs").where_filter(
                "token",
                Operator::NotIn,
                Value::Array(vec![Value::Binary(big_bytes.clone())]),
            ),
            vec!["small"],
            "NotIn [big bytes]: the blob holds exactly B, so it is IN",
        ),
        (
            Query::new("recs").where_filter(
                "token",
                Operator::Between,
                Value::Array(vec![
                    Value::Binary(vec![6u8; 1024 * 1024]),
                    Value::Binary(vec![8u8; 1024 * 1024]),
                ]),
            ),
            vec!["big"],
            "Between [6.., 8..]: 7-bytes inside (lexicographic on length+bytes); small is shorter and sorts before lo",
        ),
        (
            Query::new("recs").where_filter(
                "token",
                Operator::Between,
                Value::Array(vec![
                    Value::Binary(vec![8u8; 1024 * 1024]),
                    Value::Binary(vec![9u8; 1024 * 1024]),
                ]),
            ),
            vec![],
            "Between [8.., 9..]: nothing inside",
        ),
    ];
    for (q, expected, what) in cases {
        assert_eq!(ids(&inline_db, q.clone()), expected, "inline truth: {what}");
        assert_eq!(ids(&blob_db, q), expected, "blob parity: {what}");
    }

    let _ = std::fs::remove_dir_all(&dir_blob);
    let _ = std::fs::remove_dir_all(&dir_inline);
}

/// #566 String side: `NotIn`/`Between` over a String blob field decide
/// on the resolved text, matching the inline verdicts.
#[test]
fn string_notin_between_match_inline() {
    let text: String = "cross-type-".repeat(2048);
    let seed = |db: &Hako| {
        let mut d = HakoDoc::default();
        d.insert("payload", Value::String(text.clone()));
        db.put("strings", "text", &d).expect("put text");
        let mut e = HakoDoc::default();
        e.insert("payload", Value::String("other".repeat(4000)));
        db.put("strings", "other", &e).expect("put other");
        quiesce(db);
    };
    let dir_blob = tmp("blob-notin-str");
    let blob_db = open_db_threshold(&dir_blob, 16 * 1024);
    seed(&blob_db);
    let dir_inline = tmp("inline-notin-str");
    let inline_db = open_db_threshold(&dir_inline, 1024 * 1024);
    seed(&inline_db);

    let cases: Vec<(Query, Vec<&str>, &str)> = vec![
        (
            Query::new("strings").where_filter(
                "payload",
                Operator::NotIn,
                Value::Array(vec![Value::String(text.clone())]),
            ),
            vec!["other"],
            "NotIn [text]: the blob holds exactly the listed text",
        ),
        (
            Query::new("strings").where_filter(
                "payload",
                Operator::Between,
                Value::Array(vec![
                    Value::String("a".repeat(20000)),
                    Value::String("d".repeat(20000)),
                ]),
            ),
            vec!["text"],
            "Between [a.., d..]: 'cross-type-...' inside, 'other...' above hi",
        ),
    ];
    for (q, expected, what) in cases {
        assert_eq!(ids(&inline_db, q.clone()), expected, "inline truth: {what}");
        assert_eq!(ids(&blob_db, q), expected, "blob parity: {what}");
    }

    let _ = std::fs::remove_dir_all(&dir_blob);
    let _ = std::fs::remove_dir_all(&dir_inline);
}

/// #540 resolution semantics: the link does not record String-vs-Binary
/// (the read path's inflate flips ASCII blobs to String too), so
/// resolution follows the FILTER's type. A Binary filter matches a
/// String-origin blob by bytes; a String filter never matches a blob
/// whose bytes are not valid UTF-8.
#[test]
fn blob_resolution_follows_filter_type() {
    let dir = tmp("blob-xf");
    let db = open_db_threshold(&dir, 16 * 1024);
    let text: String = "cross-type-".repeat(2048); // > threshold, valid UTF-8
    let mut d = HakoDoc::default();
    d.insert("payload", Value::String(text.clone()));
    db.put("strings", "text", &d).expect("put text");
    let mut raw = HakoDoc::default();
    raw.insert("payload", Value::Binary(vec![0xFFu8; 20 * 1024]));
    db.put("strings", "raw", &raw).expect("put raw");
    quiesce(&db);

    let q = |v: Value| Query::new("strings").where_filter("payload", Operator::Eq, v);
    assert_eq!(
        ids(&db, q(Value::Binary(text.as_bytes().to_vec()))),
        vec!["text"],
        "Binary filter matches a String-origin blob by its bytes"
    );
    assert_eq!(
        ids(&db, q(Value::String(text.clone()))),
        vec!["text"],
        "String filter matches the String-origin blob (and not the invalid-UTF-8 one)"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// #727: a wide In/NotIn list on a blob field goes through the class-keyed
/// buckets on the resolved bytes (Binary exact bytes, String exact UTF-8;
/// a numeric Int item never matches the string spelling). The answer must
/// equal the inline field's answer for the same bytes/text.
#[test]
fn wide_blob_in_list_matches_the_inline_field() {
    let text: String = "blob-in-".repeat(2048); // > 16 KiB threshold
    let other: String = "other-blob-".repeat(2048);
    let seed = |db: &Hako| {
        for (id, payload) in [("text", &text), ("other", &other)] {
            let mut d = HakoDoc::default();
            d.insert("payload", Value::String(payload.clone()));
            db.put("strings", id, &d).expect("put");
        }
        let mut raw = HakoDoc::default();
        raw.insert("payload", Value::Binary(vec![0xFFu8; 20 * 1024]));
        db.put("strings", "raw", &raw).expect("put");
        quiesce(db);
    };
    let dir_blob = tmp("blob-in-wide");
    let blob_db = open_db_threshold(&dir_blob, 16 * 1024);
    seed(&blob_db);
    let dir_inline = tmp("inline-in-wide");
    let inline_db = open_db_threshold(&dir_inline, 1024 * 1024);
    seed(&inline_db);

    // Pad past the bucket threshold with non-matching items; the Int is
    // there to prove the numeric bridge does NOT apply to blob bytes.
    let mut values: Vec<Value> = (0..8)
        .map(|i| Value::String(format!("noise-{i}")))
        .collect();
    values.push(Value::String(text.clone()));
    values.push(Value::String(other.clone()));
    values.push(Value::Int(5));
    values.push(Value::String("5".into()));
    values.push(Value::Binary(text.as_bytes().to_vec()));
    values.push(Value::Binary(vec![0xFFu8; 20 * 1024]));

    let in_q = Query::new("strings").where_filter(
        "payload",
        Operator::In,
        Value::Array(values.clone()),
    );
    assert_eq!(ids(&blob_db, in_q.clone()), vec!["other", "raw", "text"]);
    assert_eq!(ids(&inline_db, in_q.clone()), vec!["other", "raw", "text"]);

    let only_text = Query::new("strings").where_filter(
        "payload",
        Operator::In,
        Value::Array({
            let mut v: Vec<Value> = values[..9].to_vec();
            v.push(Value::String("5".into()));
            v
        }),
    );
    assert_eq!(ids(&blob_db, only_text.clone()), vec!["text"]);
    assert_eq!(ids(&inline_db, only_text.clone()), vec!["text"]);

    let not_in = Query::new("strings").where_filter(
        "payload",
        Operator::NotIn,
        Value::Array({
            let mut v: Vec<Value> = values[..9].to_vec();
            v.push(Value::String("5".into()));
            v
        }),
    );
    assert_eq!(ids(&blob_db, not_in.clone()), vec!["other", "raw"]);
    assert_eq!(ids(&inline_db, not_in.clone()), vec!["other", "raw"]);

    let _ = std::fs::remove_dir_all(&dir_blob);
    let _ = std::fs::remove_dir_all(&dir_inline);
}

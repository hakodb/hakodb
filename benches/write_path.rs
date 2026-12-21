//! Write-path microbenchmarks. Mirrors benchmark.cpp's WPS / Bulk / Tx columns
//! across all 6 durability modes plus a small + large doc variant to expose
//! the blob-spillover path.
//!
//! What this measures:
//! - single-doc write throughput, per DurabilityMode               [write_single/*]
//! - bulk write_batch throughput, per DurabilityMode                [write_batch/*]
//! - small doc (inlined value) vs large doc (blob-spillover)        [write_blob/*]
//! - serializable transaction get+put+commit throughput             [tx_get_put_commit]
//! - planner-cache hit on identical queries                         [query_planner_cached]
//! - composite (2-field) vs single-field secondary query           [query_composite_vs_eq]
//! - the upsert by conflict target vs the hand-written read-then-write
//!   [upsert_vs_manual/*]
//! - the batch upsert (one resolution, one batch) vs the per-row upserts
//!   and vs the plain batch                                 [upsert_batch_vs_rows/*]
//! - the batch inside a transaction (one FFI call) vs the per-document
//!   transaction writes                                      [tx_batch_vs_rows/*]
//! - the HQL write batch: the block (one engine batch) vs the
//!   per-statement script                                     [hql_batch_vs_statements/*]
//!
//! Run with `cargo bench --bench write_path`.
//!
//! Ponytail: 14 benches. No fixture framework. Each is a separate engine
//! instance in its own temp dir, so durability modes don't bleed into each
//! other.

use std::time::Duration;

use criterion::{criterion_group, criterion_main, Criterion, Throughput};
use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::index::composite::definition::SortDirection;
use hakodb::query::filter::Operator;
use hakodb::query::order::OrderBy;
use hakodb::query::query::Query;

const SMALL_N: usize = 1_000;
const BIG_N: usize = 1_000;

fn temp_dir(label: &str) -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!("fl-bench-w-{label}-{nanos}"))
}

fn cleanup(label: &str) {
    let _ = std::fs::remove_dir_all(temp_dir(label));
}

/// Small doc: stays inlined (value_blob_threshold=16k, doc body ~150 bytes).
fn make_small_doc(i: usize) -> HakoDoc {
    let mut doc = HakoDoc::default();
    doc.insert("tenant", Value::String(format!("tenant-{}", i % 32)));
    doc.insert("age", Value::Int(18 + (i % 70) as i64));
    doc.insert("active", Value::Bool(!i.is_multiple_of(3)));
    doc.insert("score", Value::Float(((i % 10000) as f64) / 7.0 + 0.5));
    doc.insert("description", Value::String(format!("payload {i}")));
    doc
}

/// Large doc: forces blob spillover (24k body > 16k threshold).
fn make_blob_doc(i: usize) -> HakoDoc {
    let mut doc = make_small_doc(i);
    // 24kB of filler to push the doc past the 16k blob threshold.
    doc.insert(
        "blob",
        Value::String("x".repeat(24 * 1024)),
    );
    doc
}

fn cfg_for(mode: DurabilityMode, threshold: usize) -> HakoConfig {
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = mode;
    cfg.page_cache_capacity = 4096;
    cfg.mmap_size = 64 * 1024 * 1024;
    cfg.value_blob_threshold_bytes = threshold;
    cfg
}

fn open_engine(label: &str, mode: DurabilityMode) -> Hako {
    Hako::open(temp_dir(label), cfg_for(mode, 16 * 1024)).expect("open")
}

// ---------------------------------------------------------------------------
// 1. Single-doc write — `hk_engine_insert` equivalent.
//    Per DurabilityMode. Sweep Always / Interval / Manual / OnCommit.
// ---------------------------------------------------------------------------

fn bench_write_single(c: &mut Criterion) {
    let modes = [
        ("always", DurabilityMode::Always),
        ("interval", DurabilityMode::Interval),
        ("manual", DurabilityMode::Manual),
        ("oncommit", DurabilityMode::OnCommit),
    ];

    for (label, mode) in modes.iter() {
        let db = open_engine(&format!("ws_{label}"), *mode);
        let mut group = c.benchmark_group(format!("write_single/{label}"));
        group.throughput(Throughput::Elements(1));

        let mut counter: usize = 0;
        group.bench_function("put", |b| {
            b.iter(|| {
                let id = format!("s_{}", counter);
                counter += 1;
                db.write_batch(vec![BatchMutation::Put {
                    collection: "bench".into(),
                    doc_id: id,
                    doc: make_small_doc(counter),
                }])
                .expect("put");
            });
        });

        group.finish();
        drop(db);
        cleanup(&format!("ws_{label}"));
    }
}

// ---------------------------------------------------------------------------
// 2. Bulk write — `write_batch(BIG_N)` in one call.
//    Per DurabilityMode. This is what benchmark.cpp's "Bulk Upd/Del" column
//    measures (without the per-op hk_batch_set overhead).
// ---------------------------------------------------------------------------

fn bench_write_batch(c: &mut Criterion) {
    let modes = [
        ("always", DurabilityMode::Always),
        ("interval", DurabilityMode::Interval),
        ("manual", DurabilityMode::Manual),
        ("oncommit", DurabilityMode::OnCommit),
    ];

    for (label, mode) in modes.iter() {
        let db = open_engine(&format!("wb_{label}"), *mode);
        let mut group = c.benchmark_group(format!("write_batch/{label}"));
        // Throughput per element: bench batch has ~BIG_N writes.
        group.throughput(Throughput::Elements(BIG_N as u64));

        let mut counter: usize = 0;
        group.bench_function("write_batch", |b| {
            b.iter(|| {
                let mut mutations = Vec::with_capacity(BIG_N);
                for i in 0..BIG_N {
                    mutations.push(BatchMutation::Put {
                        collection: "bench".into(),
                        doc_id: format!("b_{}_{}", counter, i),
                        doc: make_small_doc(counter + i),
                    });
                }
                counter += BIG_N;
                db.write_batch(mutations).expect("batch");
            });
        });

        group.finish();
        drop(db);
        cleanup(&format!("wb_{label}"));
    }
}

// ---------------------------------------------------------------------------
// 3. Blob-spillover write — single doc with 24kB body, default threshold 16k.
//    Only Manual durability — we want to isolate the blob write cost.
//    If small-doc Manual write takes X and blob-doc takes 2X, that's the
//    blob-manager overhead.
// ---------------------------------------------------------------------------

fn bench_write_blob(c: &mut Criterion) {
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    cfg.page_cache_capacity = 4096;
    cfg.mmap_size = 64 * 1024 * 1024;
    cfg.value_blob_threshold_bytes = 16 * 1024;
    let db = Hako::open(temp_dir("blob"), cfg).expect("open");

    let mut group = c.benchmark_group("write_blob");
    group.throughput(Throughput::Elements(1));

    let mut counter: usize = 0;
    group.bench_function("blob_doc", |b| {
        b.iter(|| {
            let id = format!("blob_{counter}");
            counter += 1;
            db.write_batch(vec![BatchMutation::Put {
                collection: "bench".into(),
                doc_id: id,
                doc: make_blob_doc(counter),
            }])
            .expect("put");
        });
    });

    group.finish();
    drop(db);
    cleanup("blob");
}

// ---------------------------------------------------------------------------
// 4. Serializable transaction — get a doc, modify it, commit.
//    Mirrors benchmark.cpp's "Tx WPS" column.
// ---------------------------------------------------------------------------

fn bench_tx(c: &mut Criterion) {
    // Seed one doc to mutate.
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    cfg.page_cache_capacity = 4096;
    cfg.mmap_size = 64 * 1024 * 1024;
    cfg.value_blob_threshold_bytes = 16 * 1024;
    let db = Hako::open(temp_dir("tx"), cfg).expect("open");
    db.write_batch(vec![BatchMutation::Put {
        collection: "bench".into(),
        doc_id: "tx_target".into(),
        doc: make_small_doc(0),
    }])
    .expect("seed");

    let mut group = c.benchmark_group("tx");
    group.throughput(Throughput::Elements(1));

    group.bench_function("get_put_commit", |b| {
        b.iter(|| {
            let mut tx = db.begin_serializable_transaction();
            let _ = tx.get(&db, "bench", "tx_target").expect("get");
            tx.put(
                "bench",
                "tx_target",
                make_small_doc(0),
            );
            tx.commit(&db).expect("commit");
        });
    });

    group.finish();
    drop(db);
    cleanup("tx");
}

// ---------------------------------------------------------------------------
// 5. Query planner cache — same query fired N times should hit the cache
//    and be ~constant. This is the FFI hot-path that matters most for
//    benchmark.cpp's Qry/Cmp stress loops.
// ---------------------------------------------------------------------------

fn bench_query_planner_cached(c: &mut Criterion) {
    let db = open_engine("qpc", DurabilityMode::Manual);
    db.write_batch({
        let mut m = Vec::with_capacity(SMALL_N);
        for i in 0..SMALL_N {
            m.push(BatchMutation::Put {
                collection: "bench".into(),
                doc_id: format!("b_{i}"),
                doc: make_small_doc(i),
            });
        }
        m
    })
    .expect("seed");
    db.create_index("bench", "active").expect("idx active");
    std::thread::sleep(Duration::from_millis(500));

    let mut group = c.benchmark_group("query_planner_cached");
    group.throughput(Throughput::Elements(1));

    group.bench_function("active_eq_limit_50", |b| {
        b.iter(|| {
            let mut q = Query::new("bench");
            q.filters.push(hakodb::query::filter::Filter {
                field: "active".into(),
                op: Operator::Eq,
                value: Value::Bool(true),
            });
            q.limit = Some(50);
            let _ = db.query(q).expect("q");
        });
    });

    group.finish();
    drop(db);
    cleanup("qpc");
}

// ---------------------------------------------------------------------------
// 6. Single-field secondary vs 2-field composite — the apples-to-apples
//    comparison benchmark.cpp's "Qry vs Cmp" columns are missing.
//    Both queries return ~50 docs on a 1k corpus so the doc-decode cost
//    is identical; only the planner + index lookup differ.
// ---------------------------------------------------------------------------

fn bench_query_composite_vs_eq(c: &mut Criterion) {
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    cfg.page_cache_capacity = 4096;
    cfg.mmap_size = 64 * 1024 * 1024;
    cfg.value_blob_threshold_bytes = 16 * 1024;
    let db = Hako::open(temp_dir("cmp"), cfg).expect("open");
    db.write_batch({
        let mut m = Vec::with_capacity(SMALL_N);
        for i in 0..SMALL_N {
            m.push(BatchMutation::Put {
                collection: "bench".into(),
                doc_id: format!("b_{i}"),
                doc: make_small_doc(i),
            });
        }
        m
    })
    .expect("seed");
    db.create_index("bench", "active").expect("idx active");
    db.create_composite_index(
        "bench",
        vec![
            ("tenant".into(), SortDirection::Asc),
            ("score".into(), SortDirection::Desc),
        ],
    )
    .expect("idx composite");
    std::thread::sleep(Duration::from_millis(500));

    let mut group = c.benchmark_group("query_composite_vs_eq");
    group.throughput(Throughput::Elements(1));

    group.bench_function("secondary_active_eq_50", |b| {
        b.iter(|| {
            let mut q = Query::new("bench");
            q.filters.push(hakodb::query::filter::Filter {
                field: "active".into(),
                op: Operator::Eq,
                value: Value::Bool(true),
            });
            q.limit = Some(50);
            let _ = db.query(q).expect("q");
        });
    });

    group.bench_function("composite_tenant_score_20", |b| {
        b.iter(|| {
            let mut q = Query::new("bench");
            q.filters.push(hakodb::query::filter::Filter {
                field: "tenant".into(),
                op: Operator::Eq,
                value: Value::String("tenant-2".into()),
            });
            q.order_by.push(OrderBy {
                field: "score".into(),
                ascending: false,
            });
            q.limit = Some(20);
            let _ = db.query(q).expect("q");
        });
    });

    group.finish();
    drop(db);
    cleanup("cmp");
}

// ---------------------------------------------------------------------------
// 7. The upsert by conflict target vs the hand-written read-then-write.
//    The engine's upsert resolves the conflict target (the index's ids -
//    no document decode) and writes once; the SDK's own equivalent today
//    is a query + a put/patch, and the query decodes the matched
//    document. Same corpus, same fields, same work.
// ---------------------------------------------------------------------------

fn bench_upsert_vs_manual(c: &mut Criterion) {
    let db = open_engine("upsert", DurabilityMode::Manual);
    // The index first, so the writes populate it (no backfill window).
    db.create_index("bench", "email").expect("idx email");
    std::thread::sleep(Duration::from_millis(500));

    let doc_of = |i: usize| -> HakoDoc {
        let mut doc = HakoDoc::default();
        doc.insert("email", Value::String(format!("user-{i}@example.com")));
        doc.insert("name", Value::String(format!("name {i}")));
        doc
    };
    db.write_batch({
        let mut m = Vec::with_capacity(SMALL_N);
        for i in 0..SMALL_N {
            m.push(BatchMutation::Put {
                collection: "bench".into(),
                doc_id: format!("u_{i}"),
                doc: doc_of(i),
            });
        }
        m
    })
    .expect("seed");
    std::thread::sleep(Duration::from_millis(500));

    let mut group = c.benchmark_group("upsert_vs_manual");
    group.throughput(Throughput::Elements(1));

    let mut counter: usize = 0;
    group.bench_function("engine_upsert", |b| {
        b.iter(|| {
            let i = counter % SMALL_N;
            counter += 1;
            db.upsert(
                "bench",
                "email",
                &format!("u_{i}"),
                vec![
                    ("email".into(), Value::String(format!("user-{i}@example.com"))),
                    ("name".into(), Value::String(format!("name {i}"))),
                ],
            )
            .expect("upsert");
        });
    });

    let mut counter: usize = 0;
    group.bench_function("manual_read_then_write", |b| {
        b.iter(|| {
            let i = counter % SMALL_N;
            counter += 1;
            let email = Value::String(format!("user-{i}@example.com"));
            let updates = vec![
                ("email".into(), email.clone()),
                ("name".into(), Value::String(format!("name {i}"))),
            ];
            // The hand-written equivalent: a query for the conflict target,
            // then the patch (the matched document is updated).
            let mut q = Query::new("bench");
            q.filters.push(hakodb::query::filter::Filter {
                field: "email".into(),
                op: Operator::Eq,
                value: email,
            });
            let ids: Vec<String> = db
                .query(q)
                .expect("q")
                .into_iter()
                .map(|(id, _)| id)
                .collect();
            match ids.as_slice() {
                [matched] => {
                    db.patch("bench", matched, updates).expect("patch");
                }
                [] => {
                    let mut doc = HakoDoc::default();
                    for (name, value) in updates {
                        doc.insert(name, value);
                    }
                    db.put("bench", &format!("u_{i}"), &doc).expect("put");
                }
                _ => panic!("the conflict target must identify one document"),
            }
        });
    });

    group.finish();
    drop(db);
    cleanup("upsert");
}

// ---------------------------------------------------------------------------
// 8. The batch upsert: one resolution, one batch vs the per-row upserts and
//    vs the plain batch (no conflict resolution at all). Same corpus, same
//    documents, same fields.
// ---------------------------------------------------------------------------

fn bench_upsert_batch_vs_rows(c: &mut Criterion) {
    let db = open_engine("upsert_batch", DurabilityMode::Manual);
    db.create_index("bench", "email").expect("idx email");
    std::thread::sleep(Duration::from_millis(500));

    let doc_of = |i: usize| -> HakoDoc {
        let mut doc = HakoDoc::default();
        doc.insert("email", Value::String(format!("user-{i}@example.com")));
        doc.insert("name", Value::String(format!("name {i}")));
        doc
    };
    db.write_batch({
        let mut m = Vec::with_capacity(SMALL_N);
        for i in 0..SMALL_N {
            m.push(BatchMutation::Put {
                collection: "bench".into(),
                doc_id: format!("u_{i}"),
                doc: doc_of(i),
            });
        }
        m
    })
    .expect("seed");
    std::thread::sleep(Duration::from_millis(500));

    let rows: Vec<(String, Vec<(String, Value)>)> = (0..SMALL_N)
        .map(|i| {
            (
                format!("u_{i}"),
                vec![
                    ("email".into(), Value::String(format!("user-{i}@example.com"))),
                    ("name".into(), Value::String(format!("name {i}"))),
                ],
            )
        })
        .collect();

    let mut group = c.benchmark_group("upsert_batch_vs_rows");
    group.throughput(Throughput::Elements(SMALL_N as u64));

    group.bench_function("engine_upsert_batch", |b| {
        b.iter(|| {
            db.upsert_batch("bench", "email", rows.clone())
                .expect("upsert batch");
        });
    });

    group.bench_function("per_row_upsert", |b| {
        b.iter(|| {
            for (id, fields) in &rows {
                db.upsert("bench", "email", id, fields.clone())
                    .expect("upsert");
            }
        });
    });

    group.bench_function("plain_write_batch", |b| {
        b.iter(|| {
            db.write_batch(
                rows
                    .iter()
                    .map(|(id, fields)| BatchMutation::Put {
                        collection: "bench".into(),
                        doc_id: id.clone(),
                        doc: {
                            let mut doc = HakoDoc::default();
                            for (name, value) in fields {
                                doc.insert(name.clone(), value.clone());
                            }
                            doc
                        },
                    })
                    .collect(),
            )
            .expect("write batch");
        });
    });

    group.finish();
    drop(db);
    cleanup("upsert_batch");
}

// ---------------------------------------------------------------------------
// 9. The batch inside a transaction (#691): the batch's ops + one handoff vs
//    the per-document transaction writes. Both paths build the documents the
//    same way (the SDK's own cost, one doc handle per row); the difference
//    is the FFI's per-row work - the per-document call clones the document
//    into the transaction, the batch's call moves it.
//
//    The bench measures the **buffering** only: the commit is the engine's
//    and identical in both paths (the same mutations, one batch either way),
//    so the feature's delta lives in the buffering.
// ---------------------------------------------------------------------------

fn bench_tx_batch_vs_rows(c: &mut Criterion) {
    use hakodb::ffi::{
        hk_batch_free, hk_batch_new, hk_batch_set, hk_doc_free, hk_doc_insert_bool,
        hk_doc_insert_int, hk_doc_insert_str, hk_doc_new, hk_engine_free,
        hk_engine_open_with_config, hk_transaction_begin, hk_transaction_free,
        hk_transaction_set, hk_transaction_write_batch, HK_Config,
    };
    use std::ffi::CString;

    let dir = temp_dir("tx_batch");
    let path = CString::new(dir.to_str().unwrap()).expect("path");
    let engine = hk_engine_open_with_config(
        path.as_ptr(),
        Box::into_raw(Box::new(HK_Config {
            inner: cfg_for(DurabilityMode::Manual, 16 * 1024),
        })),
    );
    assert!(!engine.is_null(), "the engine must open");

    let coll = CString::new("bench").unwrap();
    let ids: Vec<CString> = (0..SMALL_N)
        .map(|i| CString::new(format!("t_{i}")).unwrap())
        .collect();
    // One document per row - the SDK's own cost (the doc handle), the same
    // in both paths.
    let doc_of = |i: usize| {
        let d = hk_doc_new();
        hk_doc_insert_str(
            d,
            CString::new("tenant").unwrap().as_ptr(),
            CString::new(format!("tenant-{i}")).unwrap().as_ptr(),
        );
        hk_doc_insert_int(d, CString::new("age").unwrap().as_ptr(), i as i64);
        hk_doc_insert_bool(d, CString::new("active").unwrap().as_ptr(), true);
        d
    };

    let mut group = c.benchmark_group("tx_batch_vs_rows");
    group.throughput(Throughput::Elements(SMALL_N as u64));

    group.bench_function("tx_write_batch", |b| {
        b.iter(|| {
            let batch = hk_batch_new();
            for (i, id) in ids.iter().enumerate() {
                let d = doc_of(i);
                assert_eq!(hk_batch_set(batch, coll.as_ptr(), id.as_ptr(), d), 0);
                hk_doc_free(d);
            }
            let tx = hk_transaction_begin(engine);
            assert_eq!(hk_transaction_write_batch(engine, tx, batch), 0);
            hk_transaction_free(tx);
            hk_batch_free(batch);
        });
    });

    group.bench_function("tx_per_row_set", |b| {
        b.iter(|| {
            let tx = hk_transaction_begin(engine);
            for (i, id) in ids.iter().enumerate() {
                let d = doc_of(i);
                assert_eq!(hk_transaction_set(tx, coll.as_ptr(), id.as_ptr(), d), 0);
                hk_doc_free(d);
            }
            hk_transaction_free(tx);
        });
    });

    group.finish();
    hk_engine_free(engine);
    cleanup("tx_batch");
}

// ---------------------------------------------------------------------------
// 10. The HQL write batch (#688): the block (one engine batch) vs the
//     per-statement script (one engine batch per statement) - the same
//     documents, the same script's work, one batch against many.
//
//     The scripts are rebuilt per iteration (fresh ids - the bulk-load
//     case the phase targets), so the build cost rides in both paths.
// ---------------------------------------------------------------------------

fn bench_hql_batch_vs_statements(c: &mut Criterion) {
    use hakodb::hql::HqlParams;

    let db = open_engine("hql_batch", DurabilityMode::Manual);

    // The two scripts: the same 1000 documents - the block's one engine
    // batch against the per-statement script's 1000 batches.
    let script_of = |block: bool| -> String {
        let mut script = String::with_capacity(SMALL_N * 64);
        if block {
            script.push_str("BATCH;\n");
        }
        for i in 0..SMALL_N {
            script.push_str(&format!(
                "INSERT INTO bench ID 'u_{i}' VALUES {{name: 'name {i}', score: 0.5}};\n"
            ));
        }
        if block {
            script.push_str("END;\n");
        }
        script
    };

    let mut group = c.benchmark_group("hql_batch_vs_statements");
    group.throughput(Throughput::Elements(SMALL_N as u64));

    let mut counter = 0usize;
    group.bench_function("hql_batch_block", |b| {
        b.iter(|| {
            let script = script_of(true);
            counter += 1;
            db.hql(&script, &HqlParams::new()).expect("hql");
        });
    });

    let mut counter = 0usize;
    group.bench_function("hql_per_statement", |b| {
        b.iter(|| {
            let script = script_of(false);
            counter += 1;
            db.hql(&script, &HqlParams::new()).expect("hql");
        });
    });

    // The language's own cost - the parse and the lowering of the same
    // statements, without the write. It rides in both paths, so the
    // difference between the two above is the engine's per-batch
    // overhead (the block's one batch against the script's 1000).
    let mut counter = 0usize;
    group.bench_function("hql_parse_lower", |b| {
        b.iter(|| {
            let script = script_of(false);
            counter += 1;
            let statements = hakodb::hql::parse(&script).expect("parse");
            for statement in &statements {
                hakodb::hql::lower(statement, &HqlParams::new()).expect("lower");
            }
        });
    });

    group.finish();
    drop(db);
    cleanup("hql_batch");
}

// ---------------------------------------------------------------------------
// 11. The bulk-load lane (#390): 10 000 documents, 11 fields, 500-row
//     batches - a document is constructed per row inside the timed loop
//     (the seed shape), so the construction and the batch write both ride.
// ---------------------------------------------------------------------------

fn bench_bulk_seed(c: &mut Criterion) {
    const SEED_N: usize = 10_000;
    const CHUNK: usize = 500;
    let db = open_engine("bulk_seed", DurabilityMode::Interval);
    let mut group = c.benchmark_group("bulk_seed");
    group.throughput(Throughput::Elements(SEED_N as u64));

    // The row strings are built once (the harness builds its dataset outside
    // the timed loop); the per-row HakoDoc construction and the batch write
    // ride inside.
    struct Row {
        key: String,
        tenant: String,
        category: &'static str,
        name: String,
        email: String,
        description: String,
    }
    let rows: Vec<Row> = (0..SEED_N)
        .map(|i| Row {
            key: format!("{:010}", i + 1),
            tenant: format!("t{:02}", i % 24),
            category: ["alpha", "beta", "gamma", "delta", "epsilon"][i % 5],
            name: format!("name {} {}", i, i * 7),
            email: format!("user{}@example.test", i + 1),
            description: format!("description {} record {}", i, i + 1),
        })
        .collect();

    let mut counter = 0usize;
    group.bench_function("seed_10k", |b| {
        b.iter(|| {
            counter += 1;
            // The seed lane starts from an empty collection (the harness clears
            // and drops indexes before each timed seed).
            db.reset_collection("bench").expect("reset");
            for chunk in rows.chunks(CHUNK) {
                let mut mutations = Vec::with_capacity(CHUNK);
                for r in chunk {
                    let mut doc = HakoDoc::default();
                    doc.insert("key", Value::String(r.key.clone()));
                    doc.insert("tenant", Value::String(r.tenant.clone()));
                    doc.insert("category", Value::String(r.category.to_string()));
                    doc.insert("name", Value::String(r.name.clone()));
                    doc.insert("email", Value::String(r.email.clone()));
                    doc.insert("age", Value::Int(18 + (r.key.len() % 55) as i64));
                    doc.insert("score", Value::Int(r.key.len() as i64));
                    doc.insert("active", Value::Bool(true));
                    doc.insert("created_at", Value::Int(1_735_689_600));
                    doc.insert("description", Value::String(r.description.clone()));
                    doc.insert("parent_key", Value::String(r.key.clone()));
                    mutations.push(BatchMutation::Put {
                        collection: "bench".into(),
                        doc_id: r.key.clone(),
                        doc,
                    });
                }
                db.write_batch(mutations).expect("seed batch");
            }
        });
    });

    group.finish();
    drop(db);
    cleanup("bulk_seed");
}

criterion_group!(
    name = benches;
    config = Criterion::default()
        .sample_size(100)
        .measurement_time(Duration::from_secs(3))
        .warm_up_time(Duration::from_secs(1));
    targets =
        bench_write_single,
        bench_write_batch,
        bench_write_blob,
        bench_tx,
        bench_query_planner_cached,
        bench_query_composite_vs_eq,
        bench_upsert_vs_manual,
        bench_upsert_batch_vs_rows,
        bench_tx_batch_vs_rows,
        bench_hql_batch_vs_statements,
        bench_bulk_seed,
);

criterion_main!(benches);

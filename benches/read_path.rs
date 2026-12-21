//! Read-path microbenchmarks. Mirrors the stress loop in benchmark.cpp so the
//! criterion numbers are comparable where they overlap, but deterministic and
//! statistical — eliminates the per-run warmup noise that makes benchmark.cpp
//! swings so wide on a 4 GB box.
//!
//! What this measures:
//! - planner overhead (cached vs uncached path)            [planner_*]
//! - single-doc GET                                       [get_*]
//! - equality query via secondary index                   [query_eq_*]
//! - composite range query + cursor pagination            [query_composite_*]
//! - offset pagination (the 5k qps floor from bench)      [query_offset_*]
//! - covering vs decode projection                        [query_projection_*]
//!
//! Run with `cargo bench --bench read_path`.
//!
//! Ponytail: 8 benches. No fixture framework, no async, no thread-pool juggling.
//! Each bench is sub-second on a single core.

use std::time::Duration;

use criterion::{criterion_group, criterion_main, Criterion, BenchmarkId, Throughput};
use hakodb::config::{DurabilityMode, HakoConfig};
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};
use hakodb::index::composite::definition::SortDirection;
use hakodb::query::filter::Operator;
use hakodb::query::order::OrderBy;
use hakodb::query::query::Query;

const N: usize = 1000;

fn temp_dir(label: &str) -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!("fl-bench-{label}-{nanos}"))
}

fn make_doc(i: usize) -> HakoDoc {
    let mut doc = HakoDoc::default();
    doc.insert("tenant", Value::String(format!("tenant-{}", i % 32)));
    doc.insert("age", Value::Int(18 + (i % 70) as i64));
    doc.insert("active", Value::Bool(!i.is_multiple_of(3)));
    doc.insert("score", Value::Float(((i % 10000) as f64) / 7.0 + 0.5));
    doc.insert(
        "description",
        Value::String(format!("hakodb v0.7.1 bench payload {i}")),
    );
    doc.insert(
        "tags",
        Value::Array(vec![
            Value::String(format!("tag-{}", i % 10)),
            Value::String("bench".into()),
        ]),
    );
    doc
}

/// Seed N docs into a fresh engine. Returns the open handle.
fn build_engine(label: &str) -> Hako {
    let dir = temp_dir(label);
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual; // group commit off → all writes hit disk once
    cfg.page_cache_capacity = 4096;
    cfg.mmap_size = 64 * 1024 * 1024;
    cfg.value_blob_threshold_bytes = 16 * 1024;
    let db = Hako::open(&dir, cfg).expect("open");

    let mut mutations = Vec::with_capacity(N);
    for i in 0..N {
        mutations.push(BatchMutation::Put {
            collection: "bench".into(),
            doc_id: format!("b_{i}"),
            doc: make_doc(i),
        });
    }
    db.write_batch(mutations).expect("seed");

    // Give the async index backfill a moment to land.
    std::thread::sleep(Duration::from_millis(500));

    // Create the indexes the planner will route against.
    db.create_index("bench", "active").expect("idx active");
    db.create_index("bench", "tenant").expect("idx tenant");
    db.create_index("bench", "id").expect("idx id");
    db.create_composite_index(
        "bench",
        vec![
            ("tenant".into(), SortDirection::Asc),
            ("score".into(), SortDirection::Desc),
        ],
    )
    .expect("idx composite");
    std::thread::sleep(Duration::from_millis(500));

    db
}

// ---------------------------------------------------------------------------
// 1. Single-doc GET — the "you beat SQLite" column.
// ---------------------------------------------------------------------------

fn bench_get(c: &mut Criterion) {
    let db = build_engine("get");
    let mut group = c.benchmark_group("get");
    group.throughput(Throughput::Elements(1));

    group.bench_function("single_doc", |b| {
        b.iter(|| {
            let _ = db.get("bench", "b_500").expect("get");
        });
    });

    group.finish();
    drop(db);
    cleanup("get");
}

fn cleanup(label: &str) {
    // Best-effort. Criterion benches are hermetic per-temp-dir so leftover dirs are fine.
    let _ = std::fs::remove_dir_all(temp_dir(label));
}

// ---------------------------------------------------------------------------
// 2. Stress query — equality filter, no projection. This is what the bench.cpp
//    "Stress Query QPS" column measures. We want to see the planner-cache hit.
// ---------------------------------------------------------------------------

fn bench_query_eq(c: &mut Criterion) {
    let db = build_engine("qeq");
    let mut group = c.benchmark_group("query_eq");
    group.throughput(Throughput::Elements(1));

    group.bench_function("active_eq", |b| {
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
    cleanup("qeq");
}

// ---------------------------------------------------------------------------
// 3. Composite range query — tenant + score, descending score.
//    This is the "Composite Query QPS" column in bench.cpp.
// ---------------------------------------------------------------------------

fn bench_query_composite(c: &mut Criterion) {
    let db = build_engine("qcomp");
    let mut group = c.benchmark_group("query_composite");
    group.throughput(Throughput::Elements(1));

    group.bench_function("tenant_eq_score_desc", |b| {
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

    // #22 P1: equality prefix + a range on the next composite field. This
    // used to fall through to secondary_index(tenant) + TopN.
    let mut range_q = Query::new("bench");
    range_q.filters.push(hakodb::query::filter::Filter {
        field: "tenant".into(),
        op: Operator::Eq,
        value: Value::String("tenant-2".into()),
    });
    range_q.filters.push(hakodb::query::filter::Filter {
        field: "score".into(),
        op: Operator::Gte,
        value: Value::Float(50.0),
    });
    range_q.order_by.push(OrderBy {
        field: "score".into(),
        ascending: false,
    });
    range_q.limit = Some(20);
    let rep = db.explain_report(range_q.clone()).expect("explain");
    assert!(
        rep.scan.starts_with("composite_index_range"),
        "range shape must ride the composite index: {rep}"
    );
    group.bench_function("tenant_eq_score_range_desc", |b| {
        b.iter(|| {
            let _ = db.query(range_q.clone()).expect("q");
        });
    });

    group.finish();
    drop(db);
    cleanup("qcomp");
}

// ---------------------------------------------------------------------------
// 4. Offset pagination — the 5k qps floor. We sweep offsets to expose any
//    linear-in-offset behaviour (the current scan-and-discard pattern).
// ---------------------------------------------------------------------------

fn bench_query_offset(c: &mut Criterion) {
    let db = build_engine("qoff");
    let mut group = c.benchmark_group("query_offset");
    group.throughput(Throughput::Elements(1));

    for &offset in &[0usize, 100, 250, 500, 750] {
        group.bench_with_input(BenchmarkId::from_parameter(offset), &offset, |b, &off| {
            b.iter(|| {
                let mut q = Query::new("bench");
                q.order_by.push(OrderBy {
                    field: "id".into(),
                    ascending: true,
                });
                q.offset = Some(off);
                q.limit = Some(5);
                let _ = db.query(q).expect("q");
            });
        });
    }

    group.finish();
    drop(db);
    cleanup("qoff");
}

// ---------------------------------------------------------------------------
// 5. Cursor pagination — same shape as offset but using start_at. Expected to
//    be much faster, validates that the BTree-seek path is doing its job.
// ---------------------------------------------------------------------------
fn bench_query_cursor(c: &mut Criterion) {
    let db = build_engine("qcur");
    let mut group = c.benchmark_group("query_cursor");
    group.throughput(Throughput::Elements(1));

    for &start in &[100usize, 250, 500, 750] {
        group.bench_with_input(BenchmarkId::from_parameter(start), &start, |b, &s| {
            b.iter(|| {
                let mut q = Query::new("bench");
                q.order_by.push(OrderBy {
                    field: "id".into(),
                    ascending: true,
                });
                q.start_at = Some(vec![Value::String(format!("b_{s}"))]);
                q.limit = Some(5);
                let _ = db.query(q).expect("q");
            });
        });
    }

    group.finish();
    drop(db);
    cleanup("qcur");
}

// ---------------------------------------------------------------------------
// 6. Projection: secondary covering vs decode.
// ---------------------------------------------------------------------------

fn bench_query_projection(c: &mut Criterion) {
    let db = build_engine("qproj");
    let mut q = Query::new("bench");
    q.filters.push(hakodb::query::filter::Filter {
        field: "active".into(),
        op: Operator::Eq,
        value: Value::Bool(true),
    });
    q.limit = Some(50);

    let rep = db
        .explain_report(q.clone().select_fields(vec!["active".to_string()]))
        .unwrap();
    assert!(rep.covering, "bench shape must stay covering: {rep}");

    let mut group = c.benchmark_group("query_projection");
    group.throughput(Throughput::Elements(1));
    group.bench_function("secondary_cover", |b| {
        b.iter(|| {
            let _ = db
                .query_projected_zero_copy(q.clone(), &["active".to_string()])
                .expect("q");
        });
    });
    group.bench_function("secondary_decode", |b| {
        b.iter(|| {
            let _ = db
                .query_projected_zero_copy(
                    q.clone(),
                    &["active".to_string(), "description".to_string()],
                )
                .expect("q");
        });
    });
    group.bench_function("id_only", |b| {
        b.iter(|| {
            let _ = db
                .query_projected_zero_copy(q.clone(), &["id".to_string()])
                .expect("q");
        });
    });
    group.finish();
    drop(db);
    cleanup("qproj");
}

// ---------------------------------------------------------------------------
// 7. Large offset on 10k docs — the realistic "skip-ahead" case. N=10k means
//    the storage index exceeds page cache and forces the linear-scan path to
//    actually do work per offset doc.
// ---------------------------------------------------------------------------

const BIG_N: usize = 10_000;

fn build_engine_big(label: &str) -> Hako {
    let dir = temp_dir(label);
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Manual;
    cfg.page_cache_capacity = 1024;
    cfg.mmap_size = 64 * 1024 * 1024;
    cfg.value_blob_threshold_bytes = 16 * 1024;
    let db = Hako::open(&dir, cfg).expect("open");

    let mut mutations = Vec::with_capacity(BIG_N);
    for i in 0..BIG_N {
        mutations.push(BatchMutation::Put {
            collection: "bench".into(),
            doc_id: format!("b_{i}"),
            doc: make_doc(i),
        });
    }
    db.write_batch(mutations).expect("seed");
    std::thread::sleep(Duration::from_millis(500));

    db.create_index("bench", "id").expect("idx id");
    db.create_index("bench", "active").expect("idx active");
    std::thread::sleep(Duration::from_millis(500));
    db
}

fn bench_query_offset_big(c: &mut Criterion) {
    let db = build_engine_big("qoff_big");
    let mut group = c.benchmark_group("query_offset_10k");
    group.throughput(Throughput::Elements(1));

    for &offset in &[0usize, 1000, 5000, 9000] {
        group.bench_with_input(BenchmarkId::from_parameter(offset), &offset, |b, &off| {
            b.iter(|| {
                let mut q = Query::new("bench");
                q.order_by.push(OrderBy {
                    field: "id".into(),
                    ascending: true,
                });
                q.offset = Some(off);
                q.limit = Some(5);
                let _ = db.query(q).expect("q");
            });
        });
    }

    group.finish();
    drop(db);
    cleanup("qoff_big");
}

// ---------------------------------------------------------------------------
// 8. JSON emit duel: write_json (single-pass, no DOM) vs to_json + serde
//    to_vec (DOM + serde emit). Both arms stay as a tripwire: the writer
//    now wins every shape (bulk-copied clean runs + SWAR 8-byte skip), so
//    a serde win here means the writer regressed.
// ---------------------------------------------------------------------------

fn shape_small() -> HakoDoc {
    make_doc(7)
}

fn shape_ints() -> HakoDoc {
    let mut doc = HakoDoc::default();
    for i in 0..50 {
        let key = format!("f{i}");
        doc.insert(key.as_str(), Value::Int(i as i64 * 7919));
    }
    doc
}

fn shape_html() -> HakoDoc {
    // Mirrors a real 8 KB CMS post: one 7 KB HTML string + metadata.
    let mut doc = HakoDoc::default();
    doc.insert("title", Value::String("Bagaimana Parasetamol Dibuat?".into()));
    doc.insert("slug", Value::String("bagaimana-parasetamol-dibuat".into()));
    doc.insert("status", Value::String("published".into()));
    doc.insert("authorId", Value::String("3HRIrshDM8MqyyGXP8CFZvGeXl62".into()));
    doc.insert("tags", Value::Array(vec![
        Value::String("sintesis".into()),
        Value::String("obat".into()),
        Value::String("reaksi".into()),
    ]));
    doc.insert("content", Value::String("<p>Pernahkah Anda sakit kepala, menelan sebutir parasetamol dan bertanya-tanya dari mana obat kecil itu berasal?</p>".repeat(40)));
    doc.insert("views", Value::Int(123456));
    doc.insert("rating", Value::Float(4.75));
    doc
}

fn shape_nested() -> HakoDoc {
    let leaf = Value::Map(vec![
        (std::sync::Arc::from("a"), Value::Int(1)),
        (std::sync::Arc::from("b"), Value::String("deep".into())),
        (std::sync::Arc::from("c"), Value::Array(vec![Value::Int(1), Value::Int(2), Value::Int(3)])),
    ]);
    let mid = Value::Map(vec![
        (std::sync::Arc::from("left"), leaf.clone()),
        (std::sync::Arc::from("right"), leaf),
    ]);
    let mut doc = HakoDoc::default();
    doc.insert("top", Value::String("nest".into()));
    doc.insert("mid", mid);
    doc.insert(
        "list",
        Value::Array((0..20).map(|i| Value::Map(vec![
            (std::sync::Arc::from("id"), Value::Int(i)),
            (std::sync::Arc::from("v"), Value::String(format!("item-{i}"))),
        ])).collect()),
    );
    doc
}

fn shape_medium() -> HakoDoc {
    // ~1.2 KB mixed: four 250 B strings + ints — brackets the crossover.
    let mut doc = HakoDoc::default();
    for i in 0..4 {
        let key = format!("body{i}");
        doc.insert(key.as_str(), Value::String("lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do eiusmod tempor incididunt ut labore et dolore magna aliqua. ".repeat(2)));
    }
    for i in 0..10 {
        let key = format!("n{i}");
        doc.insert(key.as_str(), Value::Int(i * 31));
    }
    doc
}

fn shape_strarray() -> HakoDoc {
    // ~2.2 KB: a hundred small strings — DOM-alloc-heavy for serde.
    let mut doc = HakoDoc::default();
    doc.insert(
        "items",
        Value::Array((0..100).map(|i| Value::String(format!("item-{i:03}-pad"))).collect()),
    );
    doc.insert("count", Value::Int(100));
    doc
}

fn bench_json_emit(c: &mut Criterion) {
    let shapes: Vec<(&str, HakoDoc)> = vec![
        ("small", shape_small()),
        ("ints", shape_ints()),
        ("medium", shape_medium()),
        ("strarray", shape_strarray()),
        ("html", shape_html()),
        ("nested", shape_nested()),
    ];
    // Sanity first: both paths emit identical bytes (byte-equality is the
    // write_json contract — the duel is only about speed).
    for (name, doc) in &shapes {
        let a = doc.to_json_bytes();
        let b = serde_json::to_vec(&doc.to_json()).expect("serde");
        assert_eq!(a, b, "emit mismatch on {name}");
    }
    let mut group = c.benchmark_group("json_emit");
    for (name, doc) in &shapes {
        group.throughput(Throughput::Bytes(doc.to_json_bytes().len() as u64));
        group.bench_with_input(BenchmarkId::new("write_json", name), doc, |b, doc| {
            b.iter(|| {
                criterion::black_box(doc.to_json_bytes());
            });
        });
        group.bench_with_input(BenchmarkId::new("serde", name), doc, |b, doc| {
            b.iter(|| {
                criterion::black_box(serde_json::to_vec(&doc.to_json()).expect("serde"));
            });
        });
    }
    group.finish();
}

// ---------------------------------------------------------------------------
// 9. Cold scan (#718): the read immediately after a reopen - the page cache is
//    cold and the WAL replay has just rebuilt the inlined pointers. The #390
//    byte move regressed this path 23-28% while every warm lane was green,
//    so the cold scan has its own bench.
// ---------------------------------------------------------------------------

fn bench_cold_scan(c: &mut Criterion) {
    let dir = temp_dir("cold_scan");
    let mut cfg = HakoConfig::default();
    cfg.durability_mode = DurabilityMode::Interval;
    cfg.page_cache_capacity = 4096;
    cfg.mmap_size = 64 * 1024 * 1024;
    let db = Hako::open(&dir, cfg.clone()).expect("open");
    let mut mutations = Vec::with_capacity(N);
    for i in 0..N {
        mutations.push(BatchMutation::Put {
            collection: "bench".into(),
            doc_id: format!("b_{i}"),
            doc: make_doc(i),
        });
    }
    db.write_batch(mutations).expect("seed");
    db.await_quiescent(Duration::from_secs(10));
    drop(db);

    let mut group = c.benchmark_group("cold_scan");
    group.throughput(Throughput::Elements(N as u64));
    // The reopen itself is outside the timer (the #712 report measures it
    // separately) - the lane is the scan right after the reopen.
    group.bench_function("residual_page", |b| {
        b.iter_custom(|iters| {
            let mut total = Duration::ZERO;
            for _ in 0..iters {
                let reopened = Hako::open(&dir, cfg.clone()).expect("reopen");
                let mut q = Query::new("bench");
                q.filters.push(hakodb::query::filter::Filter {
                    field: "description".into(),
                    op: Operator::Eq,
                    value: Value::String("hakodb v0.7.1 bench payload 7".into()),
                });
                q.order_by.push(OrderBy {
                    field: "key".into(),
                    ascending: true,
                });
                q.limit = Some(100);
                let t = std::time::Instant::now();
                let rows = reopened.query(q).expect("scan");
                total += t.elapsed();
                criterion::black_box(rows.len());
                drop(reopened);
            }
            total
        });
    });
    group.finish();
    let _ = std::fs::remove_dir_all(&dir);
}

criterion_group!(
    name = benches;
    config = Criterion::default()
        .sample_size(200)
        .measurement_time(Duration::from_secs(3))
        .warm_up_time(Duration::from_secs(1));
    targets =
        bench_get,
        bench_query_eq,
        bench_query_composite,
        bench_query_offset,
        bench_query_cursor,
        bench_query_projection,
        bench_query_offset_big,
        bench_json_emit,
        bench_cold_scan,
);
criterion_main!(benches);

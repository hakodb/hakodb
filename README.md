# HakoDB

**Embedded document database with native vector + graph search and multi-plane sync, written in Rust.**

Stores typed JSON-like documents in binary form, runs **fully in-process** like SQLite (no server, no daemon), and exposes a **flat C ABI** (`hakodb.h`, generated per-target by the build) so any language can embed it. SDKs (Go, JS/TS, Pascal, Tauri, HTTP backend) live in their own repos under the [`hakodb`](https://github.com/hakodb) organization.

## What is HakoDB?

A document-oriented embedded database for applications that want:

- **Document ergonomics** — collections, `put/get/delete`, fluent queries (`where/orderBy/limit`), real-time change streams.
- **SQLite-style embedding** — link the library, open a file; nothing to install or operate.
- **Durability without sacrifice** — WAL + tiered-segment storage, configurable durability (`Always` / `Interval` / `Manual` / `OnCommit`), crash recovery.
- **Encryption at rest** — ChaCha20-Poly1305 for WAL and segment payloads via a master key.
- **Sync when you need it** (optional features) — peer-to-peer mesh over LAN (`net-sync`), or centralized client-server replication over WebSockets + MessagePack (`cloud-sync`).

Your app *is* the database host: ideal for local-first/offline-first products, desktop and CLI tooling, edge devices, and games.

## When to use it

| Scenario | Mode | Why |
|---|---|---|
| Desktop / CLI / tool with zero setup | Embedded (no sync) | In-process, single file. |
| Offline-first app syncing to a backend | Cloud Sync (client) | Works offline; deltas sync over `ws://`/`wss://`. |
| Hub collecting writes from many devices | Cloud Sync (server) | Thousands of concurrent clients, micro-batched writes. |
| Real-time collaboration on one LAN | Net Sync (mesh) | mDNS discovery, room-key isolation. |
| Reachable from other processes/languages | Embedded + FFI | C ABI plus per-language SDKs. |
| Analytics over large datasets | Embedded | Composite/FTS indexes, aggregates, parallel scans. |

## Key features

- **Engine** — `open/put/get/delete/query`, atomic `write_batch`, serializable transactions, `upsert` (write, or update the document that holds the conflict target's value), `upsert_batch` (many rows, one conflict resolution, one atomic batch), `watch_collection` streams, subcollections; `open_exclusive` refuses a second writable engine on one data dir, `ensure_indexes` declares the boot schema in one idempotent call.
- **Queries** — `eq/ne/gt/gte/lt/lte/in/notIn/arrayContains/match/contains/startsWith`, ordering, limit/offset, cursor bounds, `count/sum/avg/min/max`, `distinct` (one row per distinct value), cost-aware parallel planner with projection pushdown.
- **Indexes** — secondary B-Tree, composite, full-text, HNSW vector (KNN, plus scored/filtered variants and RRF-fused hybrid text+vector search), graph (BFS/Dijkstra) with edge predicates; built asynchronously in the background, or declared up front with idempotent `ensure_indexes`.
- **Storage** — tiered compaction, group-commit WAL, blob offloading, optional zstd compression (`compression` feature, default-on).
- **Operations** — collection-prefix allow/deny rules, audit logging, `flush/compact/backup`, one-call `ensure_indexes` / `drop_indexes` schema lifecycle, and `effective_config()` introspection (durability, indexes, quiescence, stats).
- **Deletes** — soft by default: tombstone + retention record, restore any time before the sweeper purges (`restore`/`restore_available`/`delete_queue`/`sweep_now`); `--force`-style hard delete stays available.

## Filter semantics

`where` compares values with a **total order over the types**. Two values
of the same type compare by their own rules (numbers across `Int`/`Float`,
strings lexicographically, ...); two values of **different** types compare
by their **type weight**:

`Null` < `Bool` < `Int`/`Float` < `Timestamp` < `String` < `Binary` < `Reference` < `Array` < `Map` < `ServerTimestamp`

So the ordering operators (`gt`/`gte`/`lt`/`lte`) decide a `null` bound by
that order, not by a special case:

| filter | matches |
|---|---|
| `gt: null` | every present, non-`null` value |
| `gte: null` | every present value, `null` included |
| `lt: null` | nothing |
| `lte: null` | only the `null` values |

A **missing** field matches **no** filter that compares a value (on an
absent field there is nothing to compare), so ask about `null` directly
with `is_null` / `is_not_null` / `exists` rather than with an ordering
comparison.

## Quick start (Rust)

```rust,ignore
use hakodb::config::HakoConfig;
use hakodb::document::hako_doc::HakoDoc;
use hakodb::document::value::Value;
use hakodb::engine::{BatchMutation, Hako};

let db = Hako::open("./data", HakoConfig::default())?;
let mut doc = HakoDoc::default();
doc.insert("name", Value::String("alice".to_string()));
doc.insert("age", Value::Int(30));
db.put("users", "1", &doc)?;

// atomic batch + serializable transaction + reactive watch
db.write_batch(vec![BatchMutation::Put { collection: "users".into(), doc_id: "2".into(), doc }])?;
let mut tx = db.begin_serializable_transaction();
tx.put("accounts", "alice", updated_balance_doc);
tx.commit(&db)?;
let rx = db.watch_collection("users");
while let Ok(event) = rx.recv() {
    println!("{:?} {}", event.kind, event.path);
}
```

See [`example/rust/basic`](example/rust/basic) for a complete runnable project.

## Vector search (KNN)

`create_vector_index(collection, field, dim, metric)` + `find_near(collection, field, query, k)`: nearest-first hits over a binary LE-`f32` field, cosine or L2, HNSW with exact rescore. The `_filtered` variants are canonical: they apply admission filters **before** rank truncation, so results are full-k within the filtered set (not top-k with mismatches dropped after). Unfiltered variants remain for compatibility; `find_near_scored_filtered` adds an optional raw-distance cap. In the JS SDK, `findNear()` and `hybridSearch()` accept optional filters and use the canonical filtered lanes.

> **The index does not embed.** Turning text/images into vectors needs an embedding model you operate separately; query and corpus must share one model (a dim mismatch is a hard error). **Sync carries index definitions, not graphs** — HNSW graphs rebuild locally from replicated documents.

## Graph traversal

`create_traverse_index(collection)` tracks `Reference` edges into a backlink index; `find_paths(collection, id, spec)` walks out/in/both with BFS (depth-capped, visited-set, deterministic order). For weighted shortest paths, `create_edge_index(edge_collection)` registers `_from`/`_to` edge docs and `TraverseSpec::via_edge` runs Dijkstra (missing weight = 1.0, negatives clamp 0; hits carry `cost`). `subgraph_json` exports a seed-scoped neighborhood as JSON — `subgraph_json_projected` keeps only named node fields so raw blobs (embeddings) never reach graph clients. Untracked incoming anchors fail loudly instead of returning empty. In the JS SDK, `findPathsFull()` / `shortestPathsFull()` (v4 FFI) are canonical; the older `findPaths()` / `shortestPaths()` aliases are advisory-deprecated.

> **Sync carries defs, not state** — backlink/edge indexes rebuild locally from replicated documents, same as HNSW graphs.

## HQL (the command language)

HQL is the **command language** over HakoDB's generic NoSQL API - a CQL/SQL-like surface for the select (with the **distinct**), the aggregate, the join, the mutation (insert, update, delete, upsert), the **write batch** (the `BATCH ... END` block and the inline multi-row form), the transaction, the graph and the vector commands. It is not a second query engine: every statement lowers to the engine's own calls, so the planner, the index selection, the residual filters, the cursor window and the ordering are the engine's.

```rust,ignore
let rows = db.hql("SELECT name, age FROM users WHERE age >= $min ORDER BY age DESC LIMIT 10",
    &HqlParams::new().with("min", Value::Int(18)))?;
```

The same script from C (`hk_hql_execute`) and from JS (`db.hql(...)`). The reference is in [docs/hql-reference.md](docs/hql-reference.md), the runnable tour in [docs/hql-examples.md](docs/hql-examples.md), and the study behind the language in [docs/hql-design.md](docs/hql-design.md).

## C ABI (multi-language)

Flat C API over opaque handles (`HK_Engine`, `HK_Doc`, `HK_Query`, `HK_Batch`, `HK_Transaction`, `HK_Watch`, `HK_ResultSet`, `HK_HqlSession`, sync handles): CRUD, upserts, batches (a batch can join a transaction), transactions, queries, HQL, watch, result sets, sync. Build outputs: `target/release/libhakodb.so` (Linux), `.dylib` (macOS), `hakodb.dll` (Windows) + per-target `hakodb.h`.

Use `hk_query_execute_ex` as the canonical query executor; plain page queries now take a pinned-byte JSON fast path, while projected/cancellable shapes keep the decoded path. Existing execute entry points remain for compatibility but are advisory-deprecated. For index schema lifecycle use `hk_engine_ensure_indexes` / `hk_engine_drop_indexes`; `hk_engine_effective_config` reports durability, index definitions, quiescence, and stats in one call. See [docs/ffi-query-lanes.md](docs/ffi-query-lanes.md) for the materialization trade-offs — the entry points differ in what they return, and only `execute_to_handles` matches `benchmark.cpp`.

```bash
cargo build --release                                   # full (sync + compression)
cargo build --release --no-default-features             # embedded core
cargo build --release --features header                 # also generates the C ABI header (target/release/hakodb.h)
```

## Sync

Two optional, independent replication layers:

```toml
[dependencies]
hakodb = { git = "https://github.com/hakodb/hakodb", features = ["net-sync"] }   # LAN mesh: mDNS discovery, room-key isolation, delta replication
hakodb = { git = "https://github.com/hakodb/hakodb", features = ["cloud-sync"] } # central hub: offline-first clients over ws(s), room isolation, auth tokens
```

Rooms isolate data (`room_name` + `room_key`); the cloud server is room-agnostic and hosts any room. Index definitions replicate; derived state (HNSW graphs) rebuilds locally.

### Encryption posture (read before encrypting)

At-rest encryption and sync-time plaintext are **independent**: an encrypted collection replicates as **plaintext on the wire** unless refused below. No silent path.

| Threat | Status |
|---|---|
| Disk/backup theft | Protected when the node holds the key. |
| Keyless or wrong-key peer | **Refused, loudly**, both directions. |
| Old (pre-capability) peer | Encrypted rooms pause for it; plaintext rooms keep syncing. Upgrade to resume. |
| Server operator / passive LAN observer | **Not protected** — use E2E rooms or `wss://`/mTLS segments. |

Rule: one room needs the **same** `encryption_key` on every sharing node (`encrypted_cols`, server uses `<prefix>_<collection>` storage names). There is intentionally **no override flag**.

## Contributing

The working agreement for a contribution — one issue, one effort, one PR, one
measurement — is in [contributions.md](contributions.md).

## License

MIT — see [LICENSE-MIT](LICENSE-MIT). Full history in [CHANGELOG](CHANGELOG.md).

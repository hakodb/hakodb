use crate::document::hako_doc::HakoDoc;
use crate::document::value::Value;
use hashbrown::HashMap;
use std::sync::Arc;

use super::composite::definition::CompositeIndexDefinition;
use super::composite::manager::CompositeIndexManager;
use super::inverted_index::InvertedIndex;
use super::traverse::BacklinkIndex;
use super::vector::{decode_f32s, validate_dim, HnswIndex, HnswParams, Metric, VectorDef};
use crate::index::composite::composite_index::CompositeIndex;
use crate::index::secondary_index::SecondaryIndex;

use crate::error::HakoError;

#[derive(Default)]
pub struct IndexManager {
    pub composite: CompositeIndexManager,
    pub secondary: HashMap<String, HashMap<String, SecondaryIndex>>,
    pub fts: HashMap<String, HashMap<String, InvertedIndex>>,
    /// Vector definitions per (collection, field). P0: definitions only
    /// (the exact scan needs dim/metric, no RAM structure); P1's HNSW
    /// hangs off this same registry.
    pub vector: HashMap<String, HashMap<String, VectorDef>>,
    /// P1 HNSW graphs, keyed identically to `vector`. Derived state:
    /// never snapshotted (rebuilt from docs on open/create); `complete`
    /// tells the executor whether ANN may run or exact must.
    pub hnsw: HashMap<String, HashMap<String, HnswIndex>>,
    /// Graph backlinks (issue #53, Phase A): reverse edges into tracked
    /// target collections. Derived like HNSW (hooks rebuild, never
    /// snapshotted); deletes clean both directions, overwrites dedupe +
    /// verify-at-query.
    pub traverse: BacklinkIndex,
    /// #243: sampled per-field cardinality, derived (never snapshotted).
    pub field_stats: std::sync::RwLock<crate::query::field_stats::FieldStats>,
}

/// WAL tails at snapshot time, per collection: (wal data_len, wal
/// file_len). Lets recovery tell a fresh snapshot from a stale one
/// (crash after the last snapshot) without trusting timestamps.
pub type WalTails = HashMap<String, (u64, u64)>;

/// Framed snapshot marker (#354): `b"HSF2"`, then `u16 version`, `u16
/// section count`, then per section `u8 kind | u64 len | bytes`.
const SNAP_FRAME_MAGIC: &[u8; 4] = b"HSF2";
const SNAP_SEC_SECONDARY: u8 = 1;
const SNAP_SEC_FTS: u8 = 2;
const SNAP_SEC_COMPOSITE: u8 = 3;
const SNAP_SEC_TAILS: u8 = 4;
const SNAP_SEC_HNSW: u8 = 5;

impl IndexManager {
    /// Register an FTS field. Returns true when the index was newly
    /// created — false = already present, no-op. The #217 P2 idempotent
    /// boot contract: re-declaring on every boot must NOT wipe a
    /// populated inverted index.
    pub fn create_fts_index(&mut self, collection: &str, field: &str) -> bool {
        let m = self.fts.entry(collection.to_string()).or_default();
        if m.contains_key(field) {
            return false;
        }
        m.insert(field.to_string(), InvertedIndex::default());
        true
    }

    /// Register a vector definition (P0: no RAM structure — the exact scan
    /// only needs dim + metric; dim mismatch at query time is fail-closed).
    /// Re-registering overwrites (same overwrite rule as fts/secondary).
    /// Register a vector definition (P0: no RAM structure — the exact scan
    /// only needs dim + metric; dim mismatch at query time is fail-closed).
    ///
    /// #217 P2 idempotent contract: an identical def is a no-op (returns
    /// `Ok(false)`); a DIFFERENT def on the same field is an error
    /// (drop the index first) — a silent replacement would strand the
    /// populated HNSW graph behind a mismatched definition.
    pub fn create_vector_index(
        &mut self,
        collection: &str,
        field: &str,
        dim: u32,
        metric: Metric,
        params: HnswParams,
    ) -> crate::error::Result<bool> {
        validate_dim(dim)?;
        if let Some(existing) = self.vector.get(collection).and_then(|m| m.get(field)) {
            if existing.dim == dim
                && existing.metric == metric
                && existing.m == params.m
                && existing.ef_construction == params.ef_construction
                && existing.ef_search == params.ef_search
                && existing.binary_stage1 == params.binary_stage1
            {
                return Ok(false);
            }
            return Err(crate::error::HakoError::InvalidInput(format!(
                "vector index {collection}.{field} already exists with dim {} metric {:?} — \
                 drop it before declaring a different definition",
                existing.dim, existing.metric
            )));
        }
        self.vector
            .entry(collection.to_string())
            .or_default()
            .insert(
                field.to_string(),
                VectorDef {
                    dim,
                    metric,
                    m: params.m,
                    ef_construction: params.ef_construction,
                    ef_search: params.ef_search,
                    binary_stage1: params.binary_stage1,
                },
            );
        Ok(true)
    }

    /// Ensure an (empty, incomplete) HNSW graph for a registered def.
    /// Called at create/restore before any backfill fills it. The def
    /// carries the HNSW params (#141-1), so restore rebuilds graphs with
    /// the same shape they were created with.
    pub fn ensure_vector_graph(&mut self, collection: &str, field: &str) {
        let def = match self.vector.get(collection).and_then(|m| m.get(field)) {
            Some(d) => (
                d.dim as usize,
                d.metric,
                HnswParams {
                    m: d.m,
                    ef_construction: d.ef_construction,
                    ef_search: d.ef_search,
                    binary_stage1: d.binary_stage1,
                },
            ),
            None => return,
        };
        self.hnsw
            .entry(collection.to_string())
            .or_default()
            .entry(field.to_string())
            .or_insert_with(|| HnswIndex::new(def.0, def.1, def.2));
    }

    /// Upsert one doc's embedding into every HNSW graph of `collection`
    /// that indexes its field. Wrong-dim / non-binary values are ignored
    /// (fail-closed, same rule as the planner gate). Deletes need no
    /// hook: graph nodes are never removed, the executor filters
    /// candidates against storage liveness.
    pub fn index_vector(&mut self, collection: &str, doc_id: &str, doc: &HakoDoc) {
        if let Some(graphs) = self.hnsw.get_mut(collection) {
            for (field_name, graph) in graphs.iter_mut() {
                if let Some(Value::Binary(b)) = doc.get(field_name) {
                    if let Ok(v) = decode_f32s(b) {
                        graph.upsert(doc_id, v);
                    }
                }
            }
        }
    }

    /// #195 parallel bulk build: swap a freshly merged graph in (the
    /// builder constructs it outside the manager lock; install is one
    /// pointer-assign under the caller's write lock). Same blind-insert
    /// semantics as the sequential `index_vector` path.
    pub fn install_vector_graph(&mut self, collection: &str, field: &str, graph: HnswIndex) {
        self.hnsw
            .entry(collection.to_string())
            .or_default()
            .insert(field.to_string(), graph);
    }

    /// Mark every graph of `collection` complete after a full pass
    /// (create backfill / recovery rescan) flowed through `index_vector`.
    /// Emptiness is data, not incompleteness: an empty pass still flips
    /// the flag, so later puts (hook-fed) serve ANN immediately instead
    /// of stranding the graph incomplete forever.
    pub fn complete_vector(&mut self, collection: &str) {
        if let Some(graphs) = self.hnsw.get_mut(collection) {
            for graph in graphs.values_mut() {
                graph.set_complete(true);
            }
        }
    }

    pub fn indexes_for_collection(
        &self,
        collection: &str,
    ) -> impl Iterator<Item = &CompositeIndex> {
        self.composite.indexes_for_collection(collection)
    }

    pub fn create_index(&mut self, definition: CompositeIndexDefinition) -> u32 {
        self.composite.create_index(definition)
    }

    pub fn has_index(&self, collection: &str, fields: &[String]) -> bool {
        if fields.is_empty() {
            return false;
        }

        self.composite
            .indexes_for_collection(collection)
            .any(|idx| {
                // An index can satisfy a query if the query fields 
                // are the leading prefix of the index fields.
                if idx.definition.fields.len() < fields.len() {
                    return false;
                }

                idx.definition
                    .fields
                    .iter()
                    .zip(fields)
                    .all(|(def, field)| def.field == field.as_str())
            })
    }

    pub fn exact_match_doc_ids(
        &self,
        collection: &str,
        fields: &[String],
        values: &[Value],
        // ) -> Option<Vec<String>> {
    ) -> Option<Vec<Arc<str>>> {
        self.composite
            .exact_match_doc_ids(collection, fields, values)
    }

    /// One per-document update across the five index families (#798).
    /// `old = None` is an insert, `new = None` a removal, both present a
    /// delta. Family coverage:
    ///
    /// | family | insert | remove | delta |
    /// |---|---|---|---|
    /// | secondary | encoded field insert | encoded field remove | skip equal encoded key (#761) |
    /// | composite | tree insert | tree remove | `update_document` (equal key skip, log ops) |
    /// | FTS | text insert | text remove | skip equal text (#442) |
    /// | vector HNSW | upsert binary | no-op (query liveness filters) | upsert changed, decodable binary |
    /// | traverse | outbound add | outbound remove | remove changed old outbound, add new (inbound kept) |
    ///
    /// Virtual fields resolve from `doc_id`/`doc._time` only in the shared
    /// `encode_index_field`. `remove_document` additionally drops inbound
    /// traverse edges. Callers fail closed to the full unindex + index path
    /// when the old state is unreadable; this helper never guesses a delta.
    pub fn apply_doc_delta(
        &mut self,
        collection: &str,
        doc_id: &str,
        old: Option<&HakoDoc>,
        new: Option<&HakoDoc>,
    ) -> Vec<(u32, crate::index::composite::composite_index::KeyBytes, bool)> {
        if old.is_none() && new.is_none() {
            return Vec::new();
        }

        // 1. Composite (+ its change log for an update).
        let log = match (old, new) {
            (Some(old), Some(new)) => self.composite.update_document(collection, doc_id, old, new),
            (None, Some(new)) => {
                self.composite.index_document(collection, doc_id, new);
                Vec::new()
            }
            (Some(old), None) => {
                self.composite.remove_document(collection, doc_id, old);
                Vec::new()
            }
            (None, None) => unreachable!(),
        };

        // 2. FTS: an unchanged field value is left alone (#442).
        if let Some(fields) = self.fts.get_mut(collection) {
            for (field_name, index) in fields.iter_mut() {
                let old_text = old.and_then(|d| match d.get(field_name) {
                    Some(Value::String(text)) => Some(text.as_str()),
                    _ => None,
                });
                let new_text = new.and_then(|d| match d.get(field_name) {
                    Some(Value::String(text)) => Some(text.as_str()),
                    _ => None,
                });
                if old.is_some() && new.is_some() && old_text == new_text {
                    continue;
                }
                if let Some(text) = old_text {
                    index.remove(text, doc_id);
                }
                if let Some(text) = new_text {
                    index.insert(text, doc_id.to_string());
                }
            }
        }

        // 3. Secondary: encoded-key comparison skips unchanged keys (#761).
        // ponytail: one shared id Arc across every field of this doc, keys
        // encoded into a reused scratch buffer with zero-alloc hits for hot
        // values via `insert_borrowed`, and no deep Value clone -
        // `encode_index_field` borrows straight from the doc.
        if let Some(sec_map) = self.secondary.get_mut(collection) {
            let id_shared: Arc<str> = Arc::from(doc_id);
            crate::index::index_key::ENC_SCRATCH.with(|scratch| {
                let mut old_enc = scratch.borrow_mut();
                let mut new_enc = Vec::new();
                let delta = old.is_some() && new.is_some();
                for (field_name, index) in sec_map.iter_mut() {
                    let field = field_name.as_str();
                    if delta {
                        old_enc.clear();
                        new_enc.clear();
                        let old_has = old
                            .is_some_and(|d| Self::encode_index_field(d, doc_id, field, &mut old_enc));
                        let new_has = new
                            .is_some_and(|d| Self::encode_index_field(d, doc_id, field, &mut new_enc));
                        if old_has == new_has && (!old_has || old_enc[..] == new_enc[..]) {
                            continue;
                        }
                        if old_has {
                            index.remove(&old_enc, doc_id);
                        }
                        if new_has {
                            index.insert_borrowed(&new_enc, id_shared.clone());
                        }
                        continue;
                    }
                    old_enc.clear();
                    if old.is_some_and(|d| Self::encode_index_field(d, doc_id, field, &mut old_enc)) {
                        index.remove(&old_enc, doc_id);
                    }
                    if new.is_some_and(|d| Self::encode_index_field(d, doc_id, field, &mut old_enc)) {
                        index.insert_borrowed(&old_enc, id_shared.clone());
                    }
                }
            });
        }

        // 4. Vector HNSW (P1): upsert changed embeddings only when the doc
        // carries a decodable binary field. Removal needs no hook (query
        // liveness filters graph candidates outside the graph).
        if let Some(graphs) = self.hnsw.get_mut(collection) {
            let update = old.is_some() && new.is_some();
            if let Some(new_doc) = new {
                for (field_name, graph) in graphs.iter_mut() {
                    if update && old.and_then(|d| d.get(field_name)) == new_doc.get(field_name) {
                        continue;
                    }
                    if let Some(Value::Binary(b)) = new_doc.get(field_name) {
                        if let Ok(v) = decode_f32s(b) {
                            graph.upsert(doc_id, v);
                        }
                    }
                }
            }
        }

        // 5. Graph backlinks (issue #53): self-gated (no-op when nothing
        // tracked). Delta preserves inbound edges into the still-live doc.
        match (old, new) {
            (Some(old), Some(new)) => self.traverse.update_doc(collection, doc_id, old, new),
            (Some(old), None) => self.traverse.remove_outbound(collection, doc_id, old),
            (None, Some(new)) => self.traverse.index_doc(collection, doc_id, new),
            (None, None) => {}
        }
        log
    }

    pub fn index_document(&mut self, collection: &str, doc_id: &str, doc: &HakoDoc) {
        let _ = self.apply_doc_delta(collection, doc_id, None, Some(doc));
    }

    pub fn index_batch<'a, I>(&mut self, collection: &str, docs: I)
    where
        I: IntoIterator<Item = (&'a str, &'a HakoDoc)> + Clone,
    {
        for (doc_id, doc) in docs {
            self.index_document(collection, doc_id, doc);
        }
    }

    /// True when the collection carries an index family whose state depends
    /// on the document's previous version (secondary, composite, FTS, vector
    /// or tracked traverse targets). The index worker asks this while it
    /// holds the lock; the write path must not (that would couple every
    /// write to the worker) (#438).
    pub fn has_posting_indexes(&self, collection: &str) -> bool {
        self.secondary.get(collection).is_some_and(|m| !m.is_empty())
            || self.fts.get(collection).is_some_and(|m| !m.is_empty())
            || self.composite.indexes_for_collection(collection).next().is_some()
            || self.hnsw.get(collection).is_some_and(|m| !m.is_empty())
            || !self.traverse.is_empty()
    }

    /// Update one document's index state from `old` to `new`, skipping
    /// unchanged keys (#761). Returns the composite log ops
    /// `(index_id, key_bytes, is_insert)` for the entries that changed.
    pub fn update_document(
        &mut self,
        collection: &str,
        doc_id: &str,
        old: &HakoDoc,
        new: &HakoDoc,
    ) -> Vec<(u32, crate::index::composite::composite_index::KeyBytes, bool)> {
        self.apply_doc_delta(collection, doc_id, Some(old), Some(new))
    }

    /// Encode a virtual secondary-index field ("id" from the key, "_time"
    /// from the doc metadata). Returns false for a normal field.
    pub(crate) fn encode_virtual_field(
        doc_id: &str,
        time: i64,
        field: &str,
        out: &mut Vec<u8>,
    ) -> bool {
        if field == "id" {
            crate::index::index_key::encode_str_scalar_into(doc_id, out);
            true
        } else if field == "_time" {
            crate::index::index_key::encode_scalar_into(&Value::Int(time), out);
            true
        } else {
            false
        }
    }

    /// Encode one indexed field value for every secondary path (insert,
    /// remove and delta). Returns false when the doc does not carry it.
    pub(crate) fn encode_index_field(
        doc: &HakoDoc,
        doc_id: &str,
        field: &str,
        out: &mut Vec<u8>,
    ) -> bool {
        if Self::encode_virtual_field(doc_id, doc._time, field, out) {
            return true;
        }
        if let Some(val) = doc.get(field) {
            crate::index::index_key::encode_scalar_into(val, out);
            true
        } else {
            false
        }
    }

    /// Drop every non-inbound index state of the doc's PREVIOUS version.
    /// Used by the full fallback path (unput then put) and by delete.
    pub fn unindex_document(&mut self, collection: &str, doc_id: &str, old: &HakoDoc) {
        let _ = self.apply_doc_delta(collection, doc_id, Some(old), None);
    }

    pub fn remove_document(&mut self, collection: &str, doc_id: &str, doc: &HakoDoc) {
        let _ = self.apply_doc_delta(collection, doc_id, Some(doc), None);
        // Graph backlinks: drop edges touching the deleted doc (both
        // directions; inbound edges survive unindex_document because the
        // doc may still exist after an unput).
        self.traverse.remove_inbound(collection, doc_id);
    }

    pub fn remove_batch<'a, I>(&mut self, collection: &str, docs: I)
    where
        I: IntoIterator<Item = (&'a str, &'a HakoDoc)> + Clone,
    {
        for (doc_id, doc) in docs {
            self.remove_document(collection, doc_id, doc);
        }
    }

    /// Registers a new single-field index
    pub fn create_secondary_index(&mut self, collection: &str, field: &str) {
        self.secondary
            .entry(collection.to_string())
            .or_default()
            .insert(field.to_string(), SecondaryIndex::default());
    }

    pub fn drop_secondary_index(&mut self, collection: &str, field: &str) -> bool {
        let removed = self
            .secondary
            .get_mut(collection)
            .is_some_and(|fields| fields.remove(field).is_some());
        if self
            .secondary
            .get(collection)
            .is_some_and(|fields| fields.is_empty())
        {
            self.secondary.remove(collection);
        }
        removed
    }

    pub fn drop_fts_index(&mut self, collection: &str, field: &str) -> bool {
        let removed = self
            .fts
            .get_mut(collection)
            .is_some_and(|fields| fields.remove(field).is_some());
        if self.fts.get(collection).is_some_and(|fields| fields.is_empty()) {
            self.fts.remove(collection);
        }
        removed
    }

    /// Remove a vector definition AND its derived HNSW graph. An in-flight
    /// backfill becomes a no-op on its next chunk (the def is gone).
    pub fn drop_vector_index(&mut self, collection: &str, field: &str) -> bool {
        let removed = self
            .vector
            .get_mut(collection)
            .is_some_and(|fields| fields.remove(field).is_some());
        if self
            .vector
            .get(collection)
            .is_some_and(|fields| fields.is_empty())
        {
            self.vector.remove(collection);
        }
        let dropped_graph = self
            .hnsw
            .get_mut(collection)
            .is_some_and(|graphs| graphs.remove(field).is_some());
        if self.hnsw.get(collection).is_some_and(|graphs| graphs.is_empty()) {
            self.hnsw.remove(collection);
        }
        removed || dropped_graph
    }

    pub fn drop_traverse_index(&mut self, collection: &str) -> bool {
        self.traverse.untrack(collection)
    }

    /// Optimized lookup: Check secondary indexes if no composite exists
    pub fn lookup_secondary(
        &self,
        collection: &str,
        field: &str,
        value: &[u8],
    ) -> Option<Vec<Arc<str>>> {
        self.secondary
            .get(collection)?
            .get(field)?
            .range_scan(value, value) // Exact match scan
            .into()
    }

    /// Exact-key borrowed postings for the mutation/conflict probe (#808):
    /// `Some(&[])` when the index exists but holds no such key, `None` when
    /// the collection/field has no secondary index.
    pub fn lookup_secondary_posting<'a>(
        &'a self,
        collection: &str,
        field: &str,
        value: &[u8],
    ) -> Option<&'a [Arc<str>]> {
        let sec = self.secondary.get(collection)?.get(field)?;
        Some(sec.exact_posting(value).unwrap_or(&[]))
    }

    pub fn export_state(&self) -> Result<Vec<u8>, HakoError> {
        // Composite rides along (hakodb#4): without it every restart
        // emptied composite indexes (probes missed -> full-sweep fallback
        // while secondary/fts survived). Old two-element files still load
        // via the legacy branch of import_state.
        bincode::serialize(&(&self.secondary, &self.fts, self.composite.export_snapshot()))
            .map_err(|e| HakoError::Corrupt(format!("Index export failed: {}", e)))
    }

    /// WAL tails at export, per collection: (wal data_len, wal file_len).
    /// Lets recovery tell a fresh snapshot from a stale one (crash after
    /// the last snapshot) without trusting timestamps.
    ///
    /// 5-element format (#189): the HNSW graphs ride along as derived
    /// state so reopen skips the full rebuild. Element 4 is the graphs
    /// keyed (collection, field) → graph; import validates each against
    /// the live def (dim/metric/params) and drops mismatches — a stale or
    /// foreign graph degrades to the rebuild path, never to wrong results.
    pub fn export_state_with_tails(&self, tails: &WalTails) -> Result<Vec<u8>, HakoError> {
        // Framed snapshot (#354): each index family is its own length-prefixed
        // bincode section, so recovery can deserialize them in parallel on
        // rayon workers. Import also accepts the old single-blob layout.
        let secondary = bincode::serialize(&self.secondary)
            .map_err(|e| HakoError::Corrupt(format!("Index export failed: {e}")))?;
        let fts = bincode::serialize(&self.fts)
            .map_err(|e| HakoError::Corrupt(format!("Index export failed: {e}")))?;
        let composite = bincode::serialize(&self.composite.export_snapshot())
            .map_err(|e| HakoError::Corrupt(format!("Index export failed: {e}")))?;
        let tails_b = bincode::serialize(tails)
            .map_err(|e| HakoError::Corrupt(format!("Index export failed: {e}")))?;
        let hnsw = bincode::serialize(&self.hnsw)
            .map_err(|e| HakoError::Corrupt(format!("Index export failed: {e}")))?;

        let sections: [(u8, &[u8]); 5] = [
            (SNAP_SEC_SECONDARY, &secondary),
            (SNAP_SEC_FTS, &fts),
            (SNAP_SEC_COMPOSITE, &composite),
            (SNAP_SEC_TAILS, &tails_b),
            (SNAP_SEC_HNSW, &hnsw),
        ];
        let mut out = Vec::with_capacity(
            secondary.len() + fts.len() + composite.len() + tails_b.len() + hnsw.len() + 32,
        );
        out.extend_from_slice(SNAP_FRAME_MAGIC);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&(sections.len() as u16).to_le_bytes());
        for (kind, body) in sections {
            out.push(kind);
            out.extend_from_slice(&(body.len() as u64).to_le_bytes());
            out.extend_from_slice(body);
        }
        Ok(out)
    }

    /// Framed import (#354): one length-prefixed section per index family.
    /// Returns `None` if the blob is not in the framed layout so the caller
    /// can fall through to the legacy single-blob branches.
    fn try_import_framed(
        &mut self,
        bytes: &[u8],
        skip: &std::collections::HashSet<String>,
    ) -> Option<(bool, Option<WalTails>)> {
        if bytes.len() < 8 || &bytes[..4] != SNAP_FRAME_MAGIC {
            return None;
        }
        let count = u16::from_le_bytes(bytes[6..8].try_into().ok()?) as usize;
        let mut pos = 8usize;
        let mut secondary_b = None;
        let mut fts_b = None;
        let mut composite_b = None;
        let mut tails_b = None;
        let mut hnsw_b = None;
        for _ in 0..count {
            let kind = *bytes.get(pos)?;
            pos += 1;
            let len = u64::from_le_bytes(bytes.get(pos..pos + 8)?.try_into().ok()?) as usize;
            pos += 8;
            let body = bytes.get(pos..pos + len)?;
            pos += len;
            match kind {
                SNAP_SEC_SECONDARY => secondary_b = Some(body),
                SNAP_SEC_FTS => fts_b = Some(body),
                SNAP_SEC_COMPOSITE => composite_b = Some(body),
                SNAP_SEC_TAILS => tails_b = Some(body),
                SNAP_SEC_HNSW => hnsw_b = Some(body),
                // Forward-compatible: skip derived sections the index importer
                // does not understand (e.g. the columnar sidecar section).
                _ => {}
            }
        }
        let tails: WalTails = match tails_b {
            Some(b) => bincode::deserialize(b).ok()?,
            None => Default::default(),
        };

        type SecMap =
            HashMap<String, HashMap<String, crate::index::secondary_index::SecondaryIndex>>;
        type FtsMap =
            HashMap<String, HashMap<String, crate::index::inverted_index::InvertedIndex>>;
        type Trees = HashMap<u32, crate::index::composite::composite_index::CompositeIndex>;
        type Graphs = HashMap<String, HashMap<String, crate::index::vector::HnswIndex>>;

        // Split the manager into disjoint fields so each family decodes and
        // merges on its own rayon task. Fields never alias, so there is no
        // lock and no shared mutable state between tasks.
        let Self { secondary, fts, composite, vector, hnsw, .. } = self;
        let ok = std::sync::atomic::AtomicBool::new(true);
        // A dedicated, lazily-created pool: reusing it avoids per-reopen
        // thread spawn, and keeping it separate from the global rayon pool
        // avoids starving the query executor that shares that pool.
        static IMPORT_POOL: std::sync::OnceLock<rayon::ThreadPool> = std::sync::OnceLock::new();
        let pool = IMPORT_POOL.get_or_init(|| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(4)
                .thread_name(|i| format!("hako-import-{i}"))
                .build()
                .expect("import pool")
        });
        pool.scope(|s| {
            s.spawn(|_| {
                if let Some(body) = secondary_b {
                    match bincode::deserialize::<SecMap>(body) {
                        Ok(sec) => Self::merge_maps_skipping(secondary, sec, skip),
                        Err(_) => ok.store(false, std::sync::atomic::Ordering::Relaxed),
                    }
                }
            });
            s.spawn(|_| {
                if let Some(body) = fts_b {
                    match bincode::deserialize::<FtsMap>(body) {
                        Ok(map) => Self::merge_maps_skipping(fts, map, skip),
                        Err(_) => ok.store(false, std::sync::atomic::Ordering::Relaxed),
                    }
                }
            });
            s.spawn(|_| {
                if let Some(body) = composite_b {
                    match bincode::deserialize::<(Trees, u32)>(body) {
                        Ok((trees, next_id)) => {
                            composite.import_snapshot_filtered(trees, next_id, skip)
                        }
                        Err(_) => ok.store(false, std::sync::atomic::Ordering::Relaxed),
                    }
                }
            });
            s.spawn(|_| {
                if let Some(body) = hnsw_b {
                    match bincode::deserialize::<Graphs>(body) {
                        Ok(graphs) => Self::import_graphs_into(vector, hnsw, graphs, skip),
                        Err(_) => ok.store(false, std::sync::atomic::Ordering::Relaxed),
                    }
                }
            });
        });
        if ok.load(std::sync::atomic::Ordering::Relaxed) {
            Some((true, Some(tails)))
        } else {
            None
        }
    }

    /// True when the manager holds any RAM entries for `collection`
    /// (secondary, fts, or composite trees). Vector counts as a
    /// registration (P0 keeps no RAM entries - rescan trivially holds).
    pub fn has_collection(&self, collection: &str) -> bool {
        self.secondary.contains_key(collection)
            || self.fts.contains_key(collection)
            || self.composite.has_collection(collection)
            || self.vector.contains_key(collection)
            || self.traverse.is_tracked(collection)
    }

    /// Swap secondary/composite trees for empty ones and return the old
    /// structures so the caller can drop them off the timed path. FTS/vector/
    /// traverse are still cleared in place by `clear_collection`.
    pub fn retire_collection(
        &mut self,
        collection: &str,
    ) -> (Vec<SecondaryIndex>, Vec<CompositeIndex>) {
        let mut secondary = Vec::new();
        if let Some(fields) = self.secondary.get_mut(collection) {
            for idx in fields.values_mut() {
                secondary.push(std::mem::take(idx));
            }
        }
        let composite = self.composite.retire_collection(collection);
        (secondary, composite)
    }

    /// Drop every RAM entry for `collection` while keeping all index
    /// registrations (rescan refills them). Definitions are untouched.
    pub fn clear_collection(&mut self, collection: &str) {
        if let Some(sec_map) = self.secondary.get_mut(collection) {
            for idx in sec_map.values_mut() {
                idx.clear();
            }
        }
        if let Some(fts_map) = self.fts.get_mut(collection) {
            for idx in fts_map.values_mut() {
                idx.clear();
            }
        }
        // Vector defs stay registered; graphs reset to incomplete (the
        // recovery rescan refills them via index_document, then marks
        // complete — same order as every other family).
        if let Some(graphs) = self.hnsw.get_mut(collection) {
            for graph in graphs.values_mut() {
                graph.clear();
            }
        }
        // Traverse defs stay registered; backlinks reset (rescan refills
        // via the hook - same order). Only this collection's outbound
        // edges drop: other collections' inbound refs into it survive
        // until their own clear/rescan or hook.
        self.traverse.clear_outbound(collection);
        self.composite.clear_collection(collection);
    }

    /// Remove every registration AND RAM structure for `collection`
    /// (issue #31 drop). Unlike [`Self::clear_collection`], definitions
    /// do not survive: the caller re-persists definitions.json after
    /// this, so a dropped collection's indexes are gone for good.
    pub fn drop_collection_defs(&mut self, collection: &str) {
        self.secondary.remove(collection);
        self.fts.remove(collection);
        self.vector.remove(collection);
        self.hnsw.remove(collection);
        self.traverse.untrack(collection);
        self.composite.drop_collection(collection);
    }

    // pub fn import_state(&mut self, bytes: &[u8]) -> Result<(), HakoError> {
    //     // By importing hashbrown::HashMap at the top, 'HashMap' here 
    //     // now correctly refers to the hashbrown version.
    //     let (sec, fts): (
    //         HashMap<String, HashMap<String, crate::index::secondary_index::SecondaryIndex>>,
    //         HashMap<String, HashMap<String, crate::index::inverted_index::InvertedIndex>>
    //     ) = bincode::deserialize(bytes)
    //         .map_err(|e| HakoError::Corrupt(format!("Index import failed: {}", e)))?;
        
    //     self.secondary = sec;
    //     self.fts = fts;
    //     Ok(())
    // }
     pub fn import_state(&mut self, bytes: &[u8], skip: &std::collections::HashSet<String>) -> Result<(bool, Option<WalTails>), HakoError> {
        // Framed snapshot (#354) first: per-family sections deserialize in
        // parallel on rayon. Fall through to the legacy single-blob layouts
        // when the marker is absent (old stores) or a section is corrupt.
        if let Some(done) = self.try_import_framed(bytes, skip) {
            return Ok(done);
        }
        // Legacy single-blob layouts: (sec, fts, (trees, next_id)) is the
        // 4-element form (no tails, so the caller rescans once), and the
        // oldest (sec, fts) form restores secondary/fts only and backfills
        // composites from data. `skip` marks collections rebuilt after open;
        // their entries are left alone either way.
        type Trees = HashMap<u32, crate::index::composite::composite_index::CompositeIndex>;
        // 5-element (#189): graphs ride along. Each graph is validated
        // against its live def (dim/metric/params) — mismatching or
        // unregistered fields drop to the rebuild path (graph stays
        // empty/incomplete; STEP C2's backfill fills it). Imported graphs
        // start `complete = false`: docs written after the snapshot must
        // re-upsert through the repair pass before ANN may serve.
        if let Ok((sec, fts, (trees, next_id), tails, graphs)) = bincode::deserialize::<(
            HashMap<String, HashMap<String, crate::index::secondary_index::SecondaryIndex>>,
            HashMap<String, HashMap<String, crate::index::inverted_index::InvertedIndex>>,
            (Trees, u32),
            WalTails,
            HashMap<String, HashMap<String, crate::index::vector::HnswIndex>>,
        )>(bytes)
        {
            Self::merge_maps_skipping(&mut self.secondary, sec, skip);
            Self::merge_maps_skipping(&mut self.fts, fts, skip);
            self.composite.import_snapshot_filtered(trees, next_id, skip);
            Self::import_graphs_into(&self.vector, &mut self.hnsw, graphs, skip);
            return Ok((true, Some(tails)));
        }
        if let Ok((sec, fts, (trees, next_id))) = bincode::deserialize::<(
            HashMap<String, HashMap<String, crate::index::secondary_index::SecondaryIndex>>,
            HashMap<String, HashMap<String, crate::index::inverted_index::InvertedIndex>>,
            (Trees, u32),
        )>(bytes)
        {
            Self::merge_maps_skipping(&mut self.secondary, sec, skip);
            Self::merge_maps_skipping(&mut self.fts, fts, skip);
            self.composite.import_snapshot_filtered(trees, next_id, skip);
            return Ok((true, None));
        }
        #[allow(clippy::type_complexity)]
        let (sec, fts): (
            HashMap<String, HashMap<String, crate::index::secondary_index::SecondaryIndex>>,
            HashMap<String, HashMap<String, crate::index::inverted_index::InvertedIndex>>,
        ) = bincode::deserialize(bytes)
            .map_err(|e| HakoError::Corrupt(format!("Index import failed: {}", e)))?;
        Self::merge_maps_skipping(&mut self.secondary, sec, skip);
        Self::merge_maps_skipping(&mut self.fts, fts, skip);
        Ok((false, None))
    }

    /// Install snapshot-carried HNSW graphs (#189): validate each against
    /// the live def (dim/metric/params must all match — a def edited
    /// between snapshots invalidates its graph), skip collections that
    /// were touched after open (fresher than any snapshot), and force
    /// `complete = false` so the repair pass gates ANN until it ran.
    fn import_graphs_into(
        vector: &HashMap<String, HashMap<String, VectorDef>>,
        hnsw: &mut HashMap<String, HashMap<String, HnswIndex>>,
        graphs: HashMap<String, HashMap<String, crate::index::vector::HnswIndex>>,
        skip: &std::collections::HashSet<String>,
    ) {
        for (col, fields) in graphs {
            if skip.contains(&col) {
                continue;
            }
            let defs = match vector.get(&col) {
                Some(d) => d,
                None => continue,
            };
            for (field, mut graph) in fields {
                let def = match defs.get(&field) {
                    Some(d) => d,
                    None => continue,
                };
                if !graph.matches_def(
                    def.dim,
                    def.metric,
                    crate::index::vector::HnswParams {
                        m: def.m,
                        ef_construction: def.ef_construction,
                        ef_search: def.ef_search,
                        binary_stage1: def.binary_stage1,
                    },
                ) {
                    continue;
                }
                graph.set_complete(false);
                hnsw.entry(col.clone())
                    .or_default()
                    .insert(field, graph);
            }
        }
    }

    fn merge_maps_skipping<K, V>(
        into: &mut HashMap<String, HashMap<K, V>>,
        from: HashMap<String, HashMap<K, V>>,
        skip: &std::collections::HashSet<String>,
    )
    where
        K: std::hash::Hash + Eq,
    {
        for (col, fields) in from {
            if skip.contains(&col) {
                continue;
            }
            // Only overwrite live definitions. A stale snapshot must not
            // recreate an empty collection entry for a dropped index.
            let Some(col_map) = into.get_mut(&col) else {
                continue;
            };
            for (field, index) in fields {
                if let Some(existing_index) = col_map.get_mut(&field) {
                    *existing_index = index;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::value::Value;
    use crate::index::composite::definition::SortDirection;

    fn doc(passw: &str, nim: &str) -> HakoDoc {
        let mut d = HakoDoc::default();
        d.insert("passw", Value::String(passw.into()));
        d.insert("nim", Value::String(nim.into()));
        d
    }

    fn manager_with_entries() -> IndexManager {
        let mut m = IndexManager::default();
        m.create_secondary_index("students", "nim");
        let id = m.create_index(
            CompositeIndexDefinition::new("students")
                .with_fields(vec![
                    ("passw".to_string(), SortDirection::Asc),
                    ("nim".to_string(), SortDirection::Asc),
                ]),
        );
        assert_eq!(id, 1);
        m.index_document("students", "d1", &doc("28021988", "F1"));
        m.index_document("students", "d2", &doc("28021988", "F2"));
        m
    }

    fn vec_def(m: &mut IndexManager, metric: Metric) {
        m.create_vector_index(
            "pts",
            "emb",
            4,
            metric,
            HnswParams { m: Some(16), ef_construction: Some(48), ef_search: Some(64), binary_stage1: false },
        )
        .unwrap();
        m.ensure_vector_graph("pts", "emb");
    }

    /// #189: a snapshot-carried graph restores node-for-node, gates ANN
    /// off (complete=false) until the repair pass ran, and a def mismatch
    /// (different metric) drops the graph to the rebuild path.
    #[test]
    fn fallback_unindex_plus_index_matches_delta_and_unchanged_rewrite_skips() {
        let setup = || {
            let mut m = IndexManager::default();
            m.create_secondary_index("records", "tenant");
            m.create_secondary_index("records", "id");
            m.create_index(CompositeIndexDefinition::new("records").with_fields(vec![
                ("tenant".to_string(), SortDirection::Asc),
                ("score".to_string(), SortDirection::Asc),
            ]));
            m.create_fts_index("records", "text");
            let mut old = HakoDoc::default();
            old.insert("score", Value::Int(1));
            old.insert("tenant", Value::String("t1".into()));
            old.insert("text", Value::String("alpha beta".into()));
            let mut new = old.clone();
            new.insert("tenant", Value::String("t2".into()));
            new.insert("score", Value::Int(2));
            new.insert("text", Value::String("gamma".into()));
            m.index_document("records", "r1", &old);
            (m, old, new)
        };
        let (mut delta, old, new) = setup();
        let (mut fallback, _, _) = setup();
        let log = delta.update_document("records", "r1", &old, &new);
        assert_eq!(log.len(), 2, "changed composite key logs delete+insert");
        fallback.unindex_document("records", "r1", &old);
        fallback.index_document("records", "r1", &new);
        assert_eq!(
            delta.export_state().unwrap(),
            fallback.export_state().unwrap(),
            "full fallback path must equal the delta path"
        );
        // #761: an unchanged rewrite must not rewrite or log the key.
        let log = delta.update_document("records", "r1", &new, &new);
        assert!(log.is_empty(), "unchanged composite key must not be logged");
        // Delta on the same doc leaves postings in place.
        let log = delta.update_document("records", "r1", &old, &old);
        assert!(log.is_empty());
    }

    #[test]
    fn doc_delta_update_removes_stale_traverse_outbound_and_keeps_inbound() {
        let mut m = IndexManager::default();
        m.traverse.track("target");
        let mut target = HakoDoc::default();
        target.insert("link", Value::Reference { collection: "target".into(), doc_id: "t".into() });
        let mut src_old = HakoDoc::default();
        src_old.insert("link", Value::Reference { collection: "target".into(), doc_id: "old".into() });
        let mut src_new = HakoDoc::default();
        src_new.insert("link", Value::Reference { collection: "target".into(), doc_id: "new".into() });
        m.index_document("src", "target", &target);
        m.index_document("src", "s", &src_old);
        m.index_document("target", "t", &HakoDoc::default());
        assert!(m.traverse.inbound("target", "old").is_some());
        // Delta: old outbound goes, new outbound lands, inbound into `t` stays.
        let log = m.update_document("src", "s", &src_old, &src_new);
        assert!(log.is_empty());
        assert!(m.traverse.inbound("target", "old").is_none(), "old outbound edge must go");
        assert!(m.traverse.inbound("target", "new").is_some(), "new outbound edge must land");
        assert!(m.traverse.inbound("target", "t").is_some(), "inbound into live doc must stay");
        // Delete: both directions go.
        m.remove_document("src", "s", &src_new);
        assert!(m.traverse.inbound("target", "new").is_none());
        m.remove_document("target", "t", &HakoDoc::default());
        assert!(m.traverse.inbound("target", "t").is_none());
        m.remove_document("src", "target", &target);
        assert!(m.traverse.inbound("target", "t").is_none());
    }

    #[test]
    fn hnsw_graph_roundtrips_through_snapshot() {
        let mut m = IndexManager::default();
        vec_def(&mut m, Metric::Cosine);
        {
            let g = m.hnsw.get_mut("pts").unwrap().get_mut("emb").unwrap();
            g.upsert("a", vec![1.0, 0.0, 0.0, 0.0]);
            g.upsert("b", vec![0.0, 1.0, 0.0, 0.0]);
            g.set_complete(true);
        }
        let bytes = m
            .export_state_with_tails(&Default::default())
            .expect("export");
        let mut m2 = IndexManager::default();
        vec_def(&mut m2, Metric::Cosine);
        let (restored, tails) = m2.import_state(&bytes, &Default::default()).expect("import");
        assert!(restored);
        assert!(tails.is_some(), "5-element format carries tails");
        let g = m2.hnsw.get("pts").unwrap().get("emb").unwrap();
        assert_eq!(g.len(), 2, "graph restores node-for-node");
        assert!(!g.complete(), "imported graphs gate ANN until repair");

        // Metric changed under the same field: the snapshot graph no
        // longer matches the def — dropped, rebuild path takes over.
        let mut m3 = IndexManager::default();
        vec_def(&mut m3, Metric::L2);
        let _ = m3.import_state(&bytes, &Default::default()).expect("import");
        assert_eq!(m3.hnsw.get("pts").unwrap().get("emb").unwrap().len(), 0);
    }

    #[test]
    fn export_import_round_trip_keeps_composite() {
        let m = manager_with_entries();
        let bytes = m.export_state().expect("export");
        // Fresh manager with the SAME definitions (as restored from
        // definitions.json before import runs in open()).
        let mut m2 = IndexManager::default();
        m2.create_secondary_index("students", "nim");
        m2.create_index(
            CompositeIndexDefinition::new("students")
                .with_fields(vec![
                    ("passw".to_string(), SortDirection::Asc),
                    ("nim".to_string(), SortDirection::Asc),
                ]),
        );
        assert!(m2.import_state(&bytes, &std::collections::HashSet::new()).expect("import").0);
        // Trees restored verbatim: point probe finds both rows.
        let ids = m2
            .composite
            .exact_match_doc_ids(
                "students",
                &["passw".to_string(), "nim".to_string()],
                &[Value::String("28021988".into()), Value::String("F1".into())],
            )
            .expect("probe");
        assert_eq!(ids.len(), 1);
        assert_eq!(&*ids[0], "d1");
    }

    #[test]
    fn import_legacy_two_element_file_reports_false() {
        let m = manager_with_entries();
        // Legacy shape: secondary + fts only (pre-fix files).
        let legacy: Vec<u8> =
            bincode::serialize(&(&m.secondary, &m.fts)).expect("legacy export");
        let mut m2 = IndexManager::default();
        m2.create_secondary_index("students", "nim");
        m2.create_index(
            CompositeIndexDefinition::new("students")
                .with_fields(vec![
                    ("passw".to_string(), SortDirection::Asc),
                    ("nim".to_string(), SortDirection::Asc),
                ]),
        );
        assert!(!m2.import_state(&legacy, &std::collections::HashSet::new()).expect("legacy import").0);
        // Secondary restored, composite untouched (empty, awaiting backfill).
        assert!(m2.secondary.get("students").is_some_and(|mm| mm.contains_key("nim")));
        assert!(m2
            .composite
            .exact_match_doc_ids(
                "students",
                &["passw".to_string(), "nim".to_string()],
                &[Value::String("28021988".into()), Value::String("F1".into())],
            )
            .is_none_or(|v| v.is_empty()));
    }

    #[test]
    fn stale_snapshot_does_not_recreate_dropped_entries() {
        let m = manager_with_entries();
        let legacy: Vec<u8> =
            bincode::serialize(&(&m.secondary, &m.fts)).expect("legacy export");
        let mut m2 = IndexManager::default();
        m2.import_state(&legacy, &std::collections::HashSet::new())
            .expect("legacy import");
        assert!(m2.secondary.is_empty());
        assert!(m2.fts.is_empty());
        assert!(!m2.has_collection("students"));
    }

    #[test]
    fn import_skips_definition_mismatch() {
        let m = manager_with_entries();
        let bytes = m.export_state().expect("export");
        // Same id, DIFFERENT fields: stale entry must not overwrite.
        let mut m2 = IndexManager::default();
        m2.create_secondary_index("students", "nim");
        m2.create_index(
            CompositeIndexDefinition::new("students")
                .with_fields(vec![("passw".to_string(), SortDirection::Asc)]),
        );
        assert!(m2.import_state(&bytes, &std::collections::HashSet::new()).expect("import").0);
        assert!(m2
            .composite
            .exact_match_doc_ids(
                "students",
                &["passw".to_string()],
                &[Value::String("28021988".into())],
            )
            .is_none_or(|v| v.is_empty()));
    }

    #[test]
    fn tails_roundtrip_and_clear_collection() {
        let m = manager_with_entries();
        let mut tails = WalTails::new();
        tails.insert("students".to_string(), (1234, 5678));
        let bytes = m.export_state_with_tails(&tails).expect("export");
        let mut m2 = IndexManager::default();
        // Definitions are restored before the snapshot on open; mirror
        // that here so import has a live registration to fill.
        m2.create_secondary_index("students", "nim");
        let (restored, got) = m2.import_state(&bytes, &std::collections::HashSet::new()).expect("import");
        assert!(restored);
        assert_eq!(got.expect("tails").get("students"), Some(&(1234, 5678)));
        assert!(m2.has_collection("students"));
        m2.clear_collection("students");
        // Entries gone, registrations kept (rescan refills them).
        assert!(m2.has_collection("students"));
        assert!(m2
            .secondary
            .get("students")
            .is_some_and(|mm| mm.values().all(|idx| idx.get_map().is_empty())));
        // Legacy three-element files report no tails (caller rescans).
        let legacy3 = m.export_state().expect("export");
        let mut m3 = IndexManager::default();
        let (_, tails3) = m3.import_state(&legacy3, &std::collections::HashSet::new()).expect("import");
        assert!(tails3.is_none());
    }

    #[test]
    fn import_skips_touched_collections() {
        let m = manager_with_entries();
        let bytes = m.export_state().expect("export");
        let mut skip = std::collections::HashSet::new();
        skip.insert("students".to_string());
        let mut m2 = IndexManager::default();
        m2.create_secondary_index("students", "nim");
        let (restored, _) = m2.import_state(&bytes, &skip).expect("import");
        assert!(restored);
        // Untouched families still merge; skipped collection stays empty.
        assert!(m2
            .secondary
            .get("students")
            .is_some_and(|mm| mm.values().all(|idx| idx.get_map().is_empty())));
    }
}

use std::collections::BTreeMap;
use smallvec::SmallVec;
use std::sync::Arc;

use crate::document::hako_doc::HakoDoc;
use crate::document::value::Value;

use super::definition::CompositeIndexDefinition;
use super::key_encoder::{
    composite_key_has_blob_tag, encode_composite_key, CompositeKey, OrderKey,
};

/// Encoded payload bytes of one composite key (#749).
pub type KeyBytes = SmallVec<[u8; 32]>;

#[derive(Debug, Clone, serde::Serialize)]
pub struct CompositeIndex {
    pub definition: CompositeIndexDefinition,
    // pub tree: BTreeMap<Vec<u8>, String>,
    pub tree: BTreeMap<CompositeKey, Arc<str>>,
    /// The number of documents the index holds an entry for (#477). The
    /// tree holds only the documents that carry EVERY indexed field, so
    /// this count is what tells the planner whether the index covers the
    /// whole collection - without it an index-served query drops the
    /// documents that lack a field.
    ///
    /// It is the #476 secondary-index pattern: a derived count, kept in
    /// step by the index's own writes, NOT persisted (the snapshot carries
    /// the tree alone, byte for byte as before) and rebuilt by the load
    /// path. A stale key the index itself writes (the key a document
    /// carried before it moved) counts as a document, so the count can be
    /// too HIGH there - the planner then falls back to the scan, which is
    /// the safe direction.
    #[serde(skip)]
    doc_count: usize,
    /// #662: does any indexed tuple carry a BlobLink (bare tag 11)? A
    /// blob-backed value is indexed under its link, not under the value's
    /// own key, so a String/Binary probe or range cannot see the row while
    /// the sweep resolves the blob and does. Same derived/monotonic
    /// contract as `SecondaryIndex::has_blob_key`: not persisted, rebuilt
    /// by the load path, never cleared by a removal.
    #[serde(skip)]
    has_blob_key: bool,
}

/// The load path rebuilds the order bytes: they are not persisted. The
/// wire format is unchanged - the tree keys are the old payload bytes.
impl<'de> serde::Deserialize<'de> for CompositeIndex {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(serde::Deserialize)]
        struct Raw {
            definition: CompositeIndexDefinition,
            tree: BTreeMap<SmallVec<[u8; 32]>, Arc<str>>,
        }
        let raw = Raw::deserialize(deserializer)?;
        let definition = raw.definition;
        let mut has_blob_key = false;
        let tree: BTreeMap<CompositeKey, Arc<str>> = raw
            .tree
            .into_iter()
            .map(|(bytes, doc_id)| {
                has_blob_key |= composite_key_has_blob_tag(&definition, &bytes);
                (
                    CompositeKey::new(&definition, bytes),
                    doc_id,
                )
            })
            .collect();
        let doc_count = tree.len();
        Ok(CompositeIndex {
            definition,
            doc_count,
            tree,
            has_blob_key,
        })
    }
}

impl CompositeIndex {
    pub fn new(definition: CompositeIndexDefinition) -> Self {
        Self {
            definition,
            tree: BTreeMap::new(),
            doc_count: 0,
            has_blob_key: false,
        }
    }

    /// The number of documents the index holds an entry for (#477): the
    /// index holds one entry per document that carries every indexed
    /// field, so the count is the index's row count.
    pub fn doc_count(&self) -> usize {
        self.doc_count
    }

    /// #662: any BlobLink key in this index (see the field doc).
    pub fn has_blob_key(&self) -> bool {
        self.has_blob_key
    }

    /// Drop all entries, keep the definition (stale-snapshot rescan).
    pub fn clear(&mut self) {
        self.tree.clear();
        self.doc_count = 0;
    }

    /// Tuple values for this index (delegates to the definition's
    /// dense/sparse rules — hakodb#71).
    pub fn document_values(&self, doc_id: &str, doc: &HakoDoc) -> Option<Vec<Value>> {
        self.definition.document_values_of(doc_id, doc)
    }

    /// Filtered-index predicate (delegates to the definition).
    fn filter_passes(&self, doc_id: &str, doc: &HakoDoc) -> bool {
        self.definition.filter_passes(doc_id, doc)
    }

    // pub fn index_document(&mut self, doc_id: &str, doc: &HakoDoc) {
    //     if let Some(values) = self.document_values(&doc_id, doc) {
    //         self.tree.insert(
    //             encode_composite_key(&self.definition, &values, doc_id),
    //             // doc_id.to_string(),
    //             Arc::from(doc_id),
    //         );
    //     }
    // }
    pub fn index_document(&mut self, doc_id: &str, doc: &HakoDoc) {
        if !self.filter_passes(doc_id, doc) {
            return;
        }
        if let Some(values) = self.document_values(doc_id, doc) {
            // Use the doc_id exactly as provided
            let bytes = encode_composite_key(&self.definition, &values, doc_id);
            if composite_key_has_blob_tag(&self.definition, &bytes) {
                self.has_blob_key = true;
            }
            let added = self
                .tree
                .insert(CompositeKey::new(&self.definition, bytes), Arc::from(doc_id))
                .is_none();
            if added {
                self.doc_count += 1;
            }
        }
    }

    pub fn index_batch<'a, I>(&mut self, docs: I)
    where
        I: IntoIterator<Item = (&'a str, &'a HakoDoc)>,
    {
        let definition = &self.definition;
        let mut has_blob_key = false;
        let new_entries = docs
            .into_iter()
            .filter_map(|(doc_id, doc)| {
                if !self.filter_passes(doc_id, doc) {
                    return None;
                }
                self.document_values(doc_id, doc).map(|values| {
                    let bytes = encode_composite_key(definition, &values, doc_id);
                    has_blob_key |= composite_key_has_blob_tag(definition, &bytes);
                    (
                        CompositeKey::new(definition, bytes),
                        Arc::from(doc_id),
                    )
                })
            })
            .collect::<Vec<_>>();

        let before = self.tree.len();
        self.tree.extend(new_entries);
        // The entries that were already there keep their document.
        self.doc_count += self.tree.len() - before;
        self.has_blob_key |= has_blob_key;
    }

    /// Update one document's entry: skip the tree work (and the persist
    /// log) when the encoded key is unchanged. Returns the old key to
    /// delete from the log and the new key to insert there.
    pub fn update_document(
        &mut self,
        doc_id: &str,
        old: &HakoDoc,
        new: &HakoDoc,
    ) -> (Option<KeyBytes>, Option<KeyBytes>) {
        let old_bytes = self.filter_passes(doc_id, old).then(|| {
            self.document_values(doc_id, old)
                .map(|values| encode_composite_key(&self.definition, &values, doc_id))
        }).flatten();
        let new_bytes = self.filter_passes(doc_id, new).then(|| {
            self.document_values(doc_id, new)
                .map(|values| encode_composite_key(&self.definition, &values, doc_id))
        }).flatten();
        if old_bytes == new_bytes {
            return (None, None);
        }
        if let Some(bytes) = old_bytes.clone() {
            if self
                .tree
                .remove(&CompositeKey::new(&self.definition, bytes))
                .is_some()
            {
                self.doc_count -= 1;
            }
        }
        if let Some(bytes) = new_bytes.clone() {
            if composite_key_has_blob_tag(&self.definition, &bytes) {
                self.has_blob_key = true;
            }
            let added = self
                .tree
                .insert(CompositeKey::new(&self.definition, bytes), Arc::from(doc_id))
                .is_none();
            if added {
                self.doc_count += 1;
            }
        }
        (old_bytes, new_bytes)
    }

    pub fn remove_document(&mut self, doc_id: &str, doc: &HakoDoc) {
        if !self.filter_passes(doc_id, doc) {
            return;
        }
        if let Some(values) = self.document_values(doc_id, doc) {
            let bytes = encode_composite_key(&self.definition, &values, doc_id);
            if self
                .tree
                .remove(&CompositeKey::new(&self.definition, bytes))
                .is_some()
            {
                self.doc_count -= 1;
            }
        }
    }

    pub fn remove_batch<'a, I>(&mut self, docs: I)
    where
        I: IntoIterator<Item = (&'a str, &'a HakoDoc)>,
    {
        for (doc_id, doc) in docs {
            if !self.filter_passes(doc_id, doc) {
                continue;
            }
            if let Some(values) = self.document_values(doc_id, doc) {
                let bytes = encode_composite_key(&self.definition, &values, doc_id);
                if self
                    .tree
                    .remove(&CompositeKey::new(&self.definition, bytes))
                    .is_some()
                {
                    self.doc_count -= 1;
                }
            }
        }
    }

    /// Insert a raw tree entry (the index-log replay, #477): the derived
    /// document count follows the tree.
    pub fn insert_entry(&mut self, key: CompositeKey, doc_id: Arc<str>) {
        if composite_key_has_blob_tag(&self.definition, key.as_bytes()) {
            self.has_blob_key = true;
        }
        if self.tree.insert(key, doc_id).is_none() {
            self.doc_count += 1;
        }
    }

    /// Remove a raw tree entry (the index-log replay, #477).
    pub fn remove_entry(&mut self, key: &CompositeKey) {
        if self.tree.remove(key).is_some() {
            self.doc_count -= 1;
        }
    }

    pub fn range_scan(&self, start: &OrderKey, end: &OrderKey) -> Vec<Arc<str>> {
        self.tree
            .range::<OrderKey, _>(start.clone()..=end.clone())
            .map(|(_, doc_id)| doc_id.clone())
            .collect()
    }

    /// ponytail: limit-aware walk — stops the BTree iteration after `limit`
    /// entries instead of materializing the whole prefix range first. For
    /// reverse scans this takes the LAST `limit` entries (via rev().take),
    /// which the old materialize-then-rev also did but only after cloning
    /// every key in the range.
    pub fn range_scan_limit(
        &self,
        start: &OrderKey,
        end: &OrderKey,
        limit: usize,
        reverse: bool,
    ) -> Vec<Arc<str>> {
        if reverse {
            self.tree
                .range::<OrderKey, _>(start.clone()..=end.clone())
                .rev()
                .take(limit)
                .map(|(_, doc_id)| doc_id.clone())
                .collect()
        } else {
            self.tree
                .range::<OrderKey, _>(start.clone()..=end.clone())
                .take(limit)
                .map(|(_, doc_id)| doc_id.clone())
                .collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::composite::definition::{CompositeField, SortDirection};

    fn def() -> CompositeIndexDefinition {
        CompositeIndexDefinition {
            id: 7,
            collection: "c".into(),
            fields: vec![CompositeField {
                field: "cat".into(),
                direction: SortDirection::Asc,
            }],
            unique: false,
            sparse: true,
            filter: None,
        }
    }

    fn index_with(names: &[&str]) -> CompositeIndex {
        let definition = def();
        let mut idx = CompositeIndex::new(definition.clone());
        for name in names {
            let bytes = encode_composite_key(
                &definition,
                &[Value::String((*name).to_string())],
                "doc",
            );
            idx.tree
                .insert(CompositeKey::new(&definition, bytes), Arc::from("doc"));
        }
        idx
    }

    /// The wire format must not change: the order bytes ride along
    /// unserialized, so a snapshot written by the old build loads (and
    /// writes back) byte for byte.
    #[test]
    fn the_persisted_bytes_are_unchanged() {
        /// The OLD shape: the tree keys were the payload bytes alone.
        #[derive(serde::Serialize)]
        struct Old {
            definition: CompositeIndexDefinition,
            tree: BTreeMap<SmallVec<[u8; 32]>, Arc<str>>,
        }
        let idx = index_with(&["a"]);
        let old = Old {
            definition: idx.definition.clone(),
            tree: idx
                .tree
                .iter()
                .map(|(k, v)| (k.bytes.clone(), v.clone()))
                .collect(),
        };
        assert_eq!(
            bincode::serialize(&idx).expect("serialize"),
            bincode::serialize(&old).expect("serialize"),
            "the composite snapshot format must not change"
        );
    }

    /// The load path rebuilds the order bytes: they are not persisted, so a
    /// restored tree must still walk in the VALUE order.
    #[test]
    fn a_restored_tree_walks_in_the_value_order() {
        let idx = index_with(&["b", "aa", "z", "a"]);
        let bytes = bincode::serialize(&idx).expect("serialize");
        let restored: CompositeIndex = bincode::deserialize(&bytes).expect("deserialize");
        // The tree is walked in the order bytes' order: "a" < "aa" < "b" <
        // "z" (the value order). The payload bytes sort them length-first
        // ("a", "b", "z", "aa").
        let names: Vec<String> = restored
            .tree
            .keys()
            .map(|key| {
                let mut out = Vec::new();
                assert!(
                    crate::index::composite::key_encoder::decode_composite_values(
                        &restored.definition,
                        key.as_bytes(),
                        &[0],
                        &mut out,
                    ),
                    "the payload must still decode"
                );
                format!("{:?}", out[0])
            })
            .collect();
        assert_eq!(
            names,
            vec![
                "String(\"a\")".to_string(),
                "String(\"aa\")".to_string(),
                "String(\"b\")".to_string(),
                "String(\"z\")".to_string(),
            ],
            "the restored tree must walk in the value order"
        );
    }

    /// #477: the derived document count follows the index's own writes, and
    /// the load path rebuilds it (it is not persisted).
    #[test]
    fn the_document_count_follows_the_writes() {
        use crate::document::hako_doc::HakoDoc;

        let definition = def();
        let mut idx = CompositeIndex::new(definition.clone());
        assert_eq!(idx.doc_count(), 0);

        let mut doc = HakoDoc::default();
        doc.insert("cat", Value::String("a".into()));
        idx.index_document("d1", &doc);
        idx.index_document("d2", &doc);
        assert_eq!(idx.doc_count(), 2, "two documents are indexed");

        // The same document again: the entry is replaced, not added.
        idx.index_document("d1", &doc);
        assert_eq!(idx.doc_count(), 2, "the same document counts once");

        // A document without the indexed field is not indexed at all.
        let mut bare = HakoDoc::default();
        bare.insert("other", Value::Int(1));
        idx.index_document("d3", &bare);
        assert_eq!(idx.doc_count(), 2, "a document without the field is skipped");

        idx.remove_document("d1", &doc);
        assert_eq!(idx.doc_count(), 1, "the removed document is gone");

        // The load path rebuilds the count: it is not persisted.
        let bytes = bincode::serialize(&idx).expect("serialize");
        let restored: CompositeIndex = bincode::deserialize(&bytes).expect("deserialize");
        assert_eq!(restored.doc_count(), 1, "the load path rebuilds the count");
    }

    /// #662: the blob-key flag follows the index's writes, is monotonic on
    /// removal, and the load path / log replay rebuild it from the keys.
    #[test]
    fn the_blob_key_flag_follows_writes_replay_and_reload() {
        use crate::document::hako_doc::HakoDoc;

        let definition = def();
        let mut idx = CompositeIndex::new(definition.clone());
        assert!(!idx.has_blob_key());

        let mut inline = HakoDoc::default();
        inline.insert("cat", Value::String("inline".into()));
        idx.index_document("d1", &inline);
        assert!(!idx.has_blob_key(), "an inline String key is not a blob key");

        let mut blob = HakoDoc::default();
        blob.insert("cat", Value::BlobLink { offset: 7, len: 9 });
        idx.index_document("d2", &blob);
        assert!(idx.has_blob_key(), "a BlobLink key sets the flag");

        // A snapshot does not carry the derived flag: the load path rebuilds
        // it from the persisted payload tags.
        let bytes = bincode::serialize(&idx).expect("serialize");
        let restored: CompositeIndex = bincode::deserialize(&bytes).expect("deserialize");
        assert!(restored.has_blob_key(), "the load path rebuilds the flag");

        // Monotonic in memory: removing the blob document does not clear it.
        idx.remove_document("d2", &blob);
        assert!(idx.has_blob_key(), "the flag stays set after removal");

        // Log replay inserts raw entries: the tag scan must set it there too.
        let mut replayed = CompositeIndex::new(definition.clone());
        let key_bytes = encode_composite_key(
            &definition,
            &[Value::BlobLink { offset: 1, len: 2 }],
            "d3",
        );
        replayed.insert_entry(CompositeKey::new(&definition, key_bytes), Arc::from("d3"));
        assert!(replayed.has_blob_key(), "log replay sets the flag");
    }
}
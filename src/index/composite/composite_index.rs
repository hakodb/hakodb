use std::collections::BTreeMap;
use smallvec::SmallVec;
use std::sync::Arc;

use crate::document::hako_doc::HakoDoc;
use crate::document::value::Value;

use super::definition::CompositeIndexDefinition;
use super::key_encoder::{encode_composite_key, CompositeKey, OrderKey};

#[derive(Debug, Clone, serde::Serialize)]
pub struct CompositeIndex {
    pub definition: CompositeIndexDefinition,
    // pub tree: BTreeMap<Vec<u8>, String>,
    pub tree: BTreeMap<CompositeKey, Arc<str>>,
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
        let tree = raw
            .tree
            .into_iter()
            .map(|(bytes, doc_id)| {
                (
                    CompositeKey::new(&raw.definition, bytes),
                    doc_id,
                )
            })
            .collect();
        Ok(CompositeIndex {
            definition: raw.definition,
            tree,
        })
    }
}

impl CompositeIndex {
    pub fn new(definition: CompositeIndexDefinition) -> Self {
        Self {
            definition,
            tree: BTreeMap::new(),
        }
    }

    /// Drop all entries, keep the definition (stale-snapshot rescan).
    pub fn clear(&mut self) {
        self.tree.clear();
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
            self.tree
                .insert(CompositeKey::new(&self.definition, bytes), Arc::from(doc_id));
        }
    }

    pub fn index_batch<'a, I>(&mut self, docs: I)
    where
        I: IntoIterator<Item = (&'a str, &'a HakoDoc)>,
    {
        let new_entries = docs
            .into_iter()
            .filter_map(|(doc_id, doc)| {
                if !self.filter_passes(doc_id, doc) {
                    return None;
                }
                self.document_values(doc_id, doc).map(|values| {
                    let bytes = encode_composite_key(&self.definition, &values, doc_id);
                    (
                        CompositeKey::new(&self.definition, bytes),
                        Arc::from(doc_id),
                    )
                })
            })
            .collect::<Vec<_>>();

        self.tree.extend(new_entries);
    }

    pub fn remove_document(&mut self, doc_id: &str, doc: &HakoDoc) {
        if !self.filter_passes(doc_id, doc) {
            return;
        }
        if let Some(values) = self.document_values(doc_id, doc) {
            let bytes = encode_composite_key(&self.definition, &values, doc_id);
            self.tree
                .remove(&CompositeKey::new(&self.definition, bytes));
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
                self.tree.remove(&CompositeKey::new(&self.definition, bytes));
            }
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
}
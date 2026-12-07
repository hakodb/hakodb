use crate::index::index_key::IndexKey;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;
use std::sync::Arc;
use serde::{Serialize, Deserialize};

#[derive(Default, Debug, Serialize)]
pub struct SecondaryIndex {
    /// The postings, keyed by the encoded value. The map orders the keys by
    /// the VALUE they carry, not by their raw bytes (#472): the encoded
    /// order put the negative Ints after the positives and sorted the
    /// Strings by length first, so a range pushdown and an ORDER BY that
    /// rode the index answered with the wrong rows.
    map: BTreeMap<IndexKey, BTreeSet<Arc<str>>>,
    /// The number of documents in the postings (#476). The index holds only
    /// the documents that CARRY the field, so this count is what tells the
    /// planner whether the index covers the whole collection - without it
    /// an index-served ORDER BY drops the documents that lack the field.
    ///
    /// Derived state: it is not persisted (the snapshot carries the map
    /// alone, byte for byte as before) and the load path rebuilds it.
    #[serde(skip)]
    doc_count: usize,
}

/// The load path rebuilds the derived count (#476). The bytes are the
/// map's bytes: a one-field struct serializes like its field, so a
/// snapshot written before the count existed still loads.
impl<'de> Deserialize<'de> for SecondaryIndex {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let map = BTreeMap::<IndexKey, BTreeSet<Arc<str>>>::deserialize(deserializer)?;
        let doc_count = map.values().map(|ids| ids.len()).sum();
        Ok(Self { map, doc_count })
    }
}

impl SecondaryIndex {

    pub fn get_map(&self) -> &BTreeMap<IndexKey, BTreeSet<Arc<str>>> {
        &self.map
    }

    /// The number of documents in the postings (#476): the index holds one
    /// posting per document that carries the field, so the count is the
    /// index's row count.
    pub fn doc_count(&self) -> usize {
        self.doc_count
    }

    pub fn insert(&mut self, key: IndexKey, doc_id: String) {
        if self.map.entry(key).or_default().insert(Arc::from(doc_id)) {
            self.doc_count += 1;
        }
    }

    /// ponytail: borrow the key — hot values (tenant-2, active=true) hit the
    /// existing entry and never allocate a key Vec (the probe is inline up
    /// to 32 bytes). The doc id rides an Arc shared across every secondary
    /// field of the same doc.
    pub fn insert_borrowed(&mut self, key: &[u8], doc_id: Arc<str>) {
        let probe = IndexKey::from_bytes(key);
        let added = match self.map.get_mut(&probe) {
            Some(ids) => ids.insert(doc_id),
            None => self.map.entry(probe).or_default().insert(doc_id),
        };
        if added {
            self.doc_count += 1;
        }
    }

    pub fn remove(&mut self, key: &[u8], doc_id: &str) {
        let probe = IndexKey::from_bytes(key);
        if let Some(ids) = self.map.get_mut(&probe) {
            if ids.remove(doc_id) {
                self.doc_count -= 1;
            }
            if ids.is_empty() {
                self.map.remove(&probe);
            }
        }
    }

    pub fn range_scan(&self, start: &[u8], end: &[u8]) -> Vec<Arc<str>> {
        self.map
            .range((
                Bound::Included(IndexKey::from_bytes(start)),
                Bound::Included(IndexKey::from_bytes(end)),
            ))
            .flat_map(|(_, ids)| ids.iter().cloned())
            .collect()
    }

    /// Drop all entries, keep the registration (stale-snapshot rescan).
    pub fn clear(&mut self) {
        self.map.clear();
        self.doc_count = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// The persisted bytes must not change: the map's key type changed (the
    /// plain `Vec<u8>` became the `IndexKey` newtype), but serde writes a
    /// newtype struct as its inner value, so a snapshot written by the old
    /// build still loads - with the entries re-sorted by the value order.
    #[test]
    fn the_persisted_bytes_stay_compatible() {
        let mut old: BTreeMap<Vec<u8>, BTreeSet<Arc<str>>> = BTreeMap::new();
        for (key, id) in [
            (vec![2u8, 0, 0, 0, 0, 0, 0, 0, 7], "positive"),
            (vec![2u8, 255, 255, 255, 255, 255, 255, 255, 249], "negative"),
            (vec![4u8, 0, 0, 0, 2, b'a', b'z'], "string"),
        ] {
            old.entry(key).or_default().insert(Arc::from(id));
        }
        let bytes = bincode::serialize(&old).expect("serialize");
        let new: BTreeMap<IndexKey, BTreeSet<Arc<str>>> =
            bincode::deserialize(&bytes).expect("deserialize");
        assert_eq!(new.len(), old.len());
        for (key, ids) in &old {
            assert_eq!(
                new.get(&IndexKey::from_bytes(key)),
                Some(ids),
                "the posting must survive the load"
            );
        }
        // The loaded map is ordered by the VALUE: the negative Int comes
        // before the positive one (the byte order had it the other way).
        let order: Vec<&[u8]> = new.keys().map(|k| k.as_bytes()).collect();
        assert_eq!(order[0], &[2u8, 255, 255, 255, 255, 255, 255, 255, 249][..]);
        assert_eq!(order[1], &[2u8, 0, 0, 0, 0, 0, 0, 0, 7][..]);
        assert_eq!(order[2], &[4u8, 0, 0, 0, 2, b'a', b'z'][..]);
    }

    /// The document count (#476) is derived: it must not reach the
    /// snapshot (the bytes stay the map's bytes) and the load path must
    /// rebuild it.
    #[test]
    fn the_document_count_is_derived_not_persisted() {
        let mut index = SecondaryIndex::default();
        let key = IndexKey::from_bytes(&[2u8, 0, 0, 0, 0, 0, 0, 0, 7]);
        index.insert(key.clone(), "d1".into());
        index.insert(key.clone(), "d2".into());
        index.insert(IndexKey::from_bytes(&[4u8, 0, 0, 0, 1, b'a']), "d3".into());
        // A re-index of the same document must not count twice.
        index.insert(key.clone(), "d1".into());
        assert_eq!(index.doc_count(), 3);

        // The bytes are the map's bytes: the old shape (a plain map) and
        // the new one (the struct with the skipped count) agree.
        let map: BTreeMap<IndexKey, BTreeSet<Arc<str>>> = index.get_map().clone();
        assert_eq!(
            bincode::serialize(&index).expect("serialize"),
            bincode::serialize(&map).expect("serialize"),
            "the count must not reach the snapshot"
        );

        let loaded: SecondaryIndex =
            bincode::deserialize(&bincode::serialize(&index).expect("serialize"))
                .expect("deserialize");
        assert_eq!(loaded.doc_count(), 3, "the load path rebuilds the count");
        assert_eq!(loaded.get_map().len(), index.get_map().len());

        // The removal mirrors the insertion.
        index.remove(key.as_bytes(), "d1");
        assert_eq!(index.doc_count(), 2);
        index.remove(key.as_bytes(), "d1");
        assert_eq!(index.doc_count(), 2, "a missing posting changes nothing");
        index.clear();
        assert_eq!(index.doc_count(), 0);
    }
}

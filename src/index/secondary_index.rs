use crate::index::index_key::IndexKey;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;
use std::sync::Arc;
use serde::{Serialize, Deserialize};

#[derive(Default, Debug, Serialize, Deserialize)]
pub struct SecondaryIndex {
    /// The postings, keyed by the encoded value. The map orders the keys by
    /// the VALUE they carry, not by their raw bytes (#472): the encoded
    /// order put the negative Ints after the positives and sorted the
    /// Strings by length first, so a range pushdown and an ORDER BY that
    /// rode the index answered with the wrong rows.
    map: BTreeMap<IndexKey, BTreeSet<Arc<str>>>,
}

impl SecondaryIndex {

    pub fn get_map(&self) -> &BTreeMap<IndexKey, BTreeSet<Arc<str>>> {
        &self.map
    }

    pub fn insert(&mut self, key: IndexKey, doc_id: String) {
        self.map.entry(key).or_default().insert(Arc::from(doc_id));
    }

    /// ponytail: borrow the key — hot values (tenant-2, active=true) hit the
    /// existing entry and never allocate a key Vec (the probe is inline up
    /// to 32 bytes). The doc id rides an Arc shared across every secondary
    /// field of the same doc.
    pub fn insert_borrowed(&mut self, key: &[u8], doc_id: Arc<str>) {
        let probe = IndexKey::from_bytes(key);
        if let Some(ids) = self.map.get_mut(&probe) {
            ids.insert(doc_id);
        } else {
            self.map.entry(probe).or_default().insert(doc_id);
        }
    }

    pub fn remove(&mut self, key: &[u8], doc_id: &str) {
        let probe = IndexKey::from_bytes(key);
        if let Some(ids) = self.map.get_mut(&probe) {
            ids.remove(doc_id);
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
}

//! #776: the secondary-index snapshot section stays byte-compatible: it is
//! the old `BTreeMap<IndexKey, BTreeSet<Arc<str>>>` wire (the derived doc-slot
//! handles are never persisted). A snapshot written by a handle-less build
//! imports cleanly, and the imported postings get hydrated after open.

use hakodb::index::index_key::IndexKey;
use hakodb::index::secondary_index::SecondaryIndex;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

#[test]
fn persisted_secondary_bytes_stay_id_sets() {
    let key = IndexKey::from_bytes(&[4u8, 0, 0, 0, 1, b'a']);
    let mut idx = SecondaryIndex::default();
    idx.insert(key.clone(), "d1".to_string());
    idx.insert(key.clone(), "d2".to_string());

    // The struct's bytes equal the plain id-set map's bytes (handles and
    // counters stay unserialized).
    let mut old: BTreeMap<IndexKey, BTreeSet<Arc<str>>> = BTreeMap::new();
    old.entry(key.clone()).or_default().insert(Arc::from("d1"));
    old.entry(key.clone()).or_default().insert(Arc::from("d2"));
    assert_eq!(
        bincode::serialize(&idx).expect("serialize"),
        bincode::serialize(&old).expect("serialize"),
        "the wire must stay the old id-set map"
    );

    // The old bytes deserialize into the new struct with unresolved handles
    // (the scan falls back to the primary map until hydration).
    let bytes = bincode::serialize(&old).expect("old serialize");
    let loaded: SecondaryIndex = bincode::deserialize(&bytes).expect("deserialize old");
    let postings = loaded.get_map().get(&key).expect("posting bucket");
    assert_eq!(postings.len(), 2);
    assert!(postings.iter().all(|(_, h)| h.is_none()), "handles are not persisted");
}

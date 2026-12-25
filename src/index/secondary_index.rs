use crate::index::index_key::IndexKey;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;
use std::sync::Arc;
use serde::{Serialize, Deserialize};

/// #776: a posting's derived handle into `StorageEngine`'s doc-slot table
/// (`slot` = array index, `gen` = the slot's generation). `NONE` means
/// unresolved (snapshot import, unit-test postings without a shard); every
/// scan falls back to the primary map for an unresolved handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DocHandle {
    pub slot: u32,
    pub gen: u64,
}

impl DocHandle {
    pub const NONE: Self = Self { slot: u32::MAX, gen: 0 };
    #[inline]
    pub fn is_none(self) -> bool {
        self.slot == u32::MAX
    }
}

impl Default for DocHandle {
    fn default() -> Self {
        Self::NONE
    }
}

/// #776: one posting bucket - doc id -> its derived doc-slot handle.
///
/// The bytes on the wire stay the old `BTreeSet<Arc<str>>` (a sequence of
/// id strings): `Serialize` writes the ids alone and `Deserialize` yields
/// unresolved handles, so snapshots stay byte-compatible and the handles
/// are rebuilt lazily/at backfill. Order is doc-id order, identical to the
/// BTreeSet it replaces.
#[derive(Default, Clone)]
pub struct Postings {
    map: BTreeMap<Arc<str>, DocHandle>,
}

impl std::fmt::Debug for Postings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Same shape as the BTreeSet it replaces (diagnostics only).
        f.debug_set().entries(self.map.keys().map(|id| id.as_ref())).finish()
    }
}

impl Postings {
    #[inline]
    pub fn len(&self) -> usize {
        self.map.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Insert a posting; updates the stored handle when the id is already
    /// present. Returns true when the id was newly added.
    pub fn insert(&mut self, id: Arc<str>, handle: DocHandle) -> bool {
        if let Some(existing) = self.map.get_mut(&id) {
            if !handle.is_none() {
                *existing = handle;
            }
            return false;
        }
        self.map.insert(id, handle);
        true
    }

    /// Ids in reverse document-order (for descending range walks).
    #[inline]
    pub fn iter_rev(&self) -> impl Iterator<Item = (&Arc<str>, DocHandle)> + '_ {
        self.map.iter().rev().map(|(id, h)| (id, *h))
    }

    /// Update only when the id is present (no posting is created).
    pub fn set_handle(&mut self, id: &str, handle: DocHandle) {
        if handle.is_none() {
            return;
        }
        if let Some(existing) = self.map.get_mut(id) {
            *existing = handle;
        }
    }

    pub fn remove(&mut self, id: &str) -> bool {
        self.map.remove(id).is_some()
    }

    #[inline]
    pub fn iter(&self) -> impl Iterator<Item = (&Arc<str>, DocHandle)> + '_ {
        self.map.iter().map(|(id, h)| (id, *h))
    }

    #[inline]
    pub fn ids(&self) -> impl Iterator<Item = &Arc<str>> + '_ {
        self.map.keys()
    }

    #[inline]
    pub fn contains_id(&self, id: &str) -> bool {
        self.map.contains_key(id)
    }

    #[inline]
    pub fn handle_of(&self, id: &str) -> DocHandle {
        self.map.get(id).copied().unwrap_or(DocHandle::NONE)
    }
}

impl Serialize for Postings {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let mut seq = serializer.serialize_seq(Some(self.map.len()))?;
        for id in self.map.keys() {
            seq.serialize_element(id.as_ref())?;
        }
        seq.end()
    }
}

impl<'de> Deserialize<'de> for Postings {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let set = BTreeSet::<Arc<str>>::deserialize(deserializer)?;
        Ok(Self {
            map: set.into_iter().map(|id| (id, DocHandle::NONE)).collect(),
        })
    }
}

#[derive(Default, Debug, Serialize)]
pub struct SecondaryIndex {
    /// The postings, keyed by the encoded value. The map orders the keys by
    /// the VALUE they carry, not by their raw bytes (#472): the encoded
    /// order put the negative Ints after the positives and sorted the
    /// Strings by length first, so a range pushdown and an ORDER BY that
    /// rode the index answered with the wrong rows.
    map: BTreeMap<IndexKey, Postings>,
    /// The number of documents in the postings (#476). The index holds only
    /// the documents that CARRY the field, so this count is what tells the
    /// planner whether the index covers the whole collection - without it
    /// an index-served ORDER BY drops the documents that lack the field.
    ///
    /// Derived state: it is not persisted (the snapshot carries the map
    /// alone, byte for byte as before) and the load path rebuilds it.
    #[serde(skip)]
    doc_count: usize,
    /// #526: does any key carry a String that parses as a number but
    /// is not the canonical spelling of that number ("0005", "5.0",
    /// "+5")? The planner's numeric-alternatives union probes the
    /// canonical spelling exactly, so only a non-canonical key can hide
    /// a row the union never probes — the flag lets the planner fail
    /// closed to a sweep in O(1) instead of enumerating keys per query.
    ///
    /// Derived state, same contract as `doc_count`: not persisted, the
    /// load path rebuilds it, insertions set it. Monotonic (removals
    /// never clear it - a stale `true` costs a sweep, never a wrong row).
    /// ponytail: boolean flags, not counts — ceiling is sweeps for a
    /// field that once held a numeric string until the index rebuilds;
    /// upgrade path is per-flag counts decremented in `remove`.
    #[serde(skip)]
    has_noncanonical_numeric_string: bool,
    /// #548: does any key carry a String that parses as a number (the
    /// canonical spelling included)? Tagged key order puts the whole
    /// String group after every Int/Float key, while the semantic
    /// compare bridges numeric strings to their number — so a RANGE
    /// claim over an Int/Float bound can hide or invent rows for any
    /// numeric string, canonical or not. Same derived contract.
    #[serde(skip)]
    has_numeric_string: bool,
    /// #526: does any key carry a Bool? `compare_values` accepts
    /// `Bool(true)` against `Eq Int(1)` (the bool bridge), which no
    /// numeric alternative probes. Same derived/monotonic contract.
    #[serde(skip)]
    has_bool_key: bool,
    /// #560: does any key carry an Int? The index's key order keeps the
    /// numeric types in separate TAG groups (`Int` before `Float`), while
    /// the semantic compare (`compare_values`) and the ORDER BY sort
    /// (`Value::cmp`) join them and compare them NUMERICALLY. A range
    /// claim over a field that holds both numeric types therefore answers
    /// the wrong rows, and the walk's order is not the numeric order.
    /// Same derived/monotonic contract.
    #[serde(skip)]
    has_int_key: bool,
    /// #560: does any key carry a Float? (see `has_int_key`.)
    #[serde(skip)]
    has_float_key: bool,
    /// #569: does any key carry a String? The Bool tag group is the
    /// FIRST one, so a Bool BOUND's range starts there and sweeps every
    /// later group - while the compare REJECTS a String row against a
    /// Bool bound (the String-vs-Bool arm fails the bool bridge), so the
    /// String rows ride into the answer wrongly. Same derived/monotonic
    /// contract.
    #[serde(skip)]
    has_string_key: bool,
    /// #573: does any key carry an `Int(0)` or an `Int(1)`? The semantic
    /// compare reads a Bool as 0/1 against an Int (`compare_values`'s
    /// bool/int bridge), so those two values are the only Int keys an
    /// `Eq Bool` candidate can match - and no exact-key probe of the Bool
    /// key can see them. Same derived/monotonic contract.
    #[serde(skip)]
    has_bridge_int_key: bool,
    /// #567: any BlobLink key in this index? A blob-backed value is
    /// indexed under its LINK (the offset), not under the value's own key,
    /// so an exact-key probe for the value's type cannot see the row: the
    /// sweep resolves the blob per the filter's type, the index cannot.
    /// Same derived/monotonic contract.
    #[serde(skip)]
    has_blob_key: bool,
}
/// (#526 cross-type risk of one encoded key; #560 the numeric TYPE it
/// carries): a Bool key (tag 1), or a String key (tag 4: len-prefixed
/// payload) whose payload parses as a number but is not that number's
/// canonical rendering (the union probes the canonical spelling exactly,
/// so "5" risks nothing for either an Int(5) or a Float(5.0) candidate).
/// Anything else — including a truncated key — risks nothing.
///
/// Returns (noncanonical, any-numeric, boolean, int, float, any-string).
fn key_cross_type_risk(bytes: &[u8]) -> (bool, bool, bool, bool, bool, bool) {
    match bytes.first() {
        Some(1) => (false, false, true, false, false, false),
        Some(2) => (false, false, false, true, false, false),
        Some(3) => (false, false, false, false, true, false),
        Some(4) => {
            let len = bytes
                .get(1..5)
                .map(|b| u32::from_be_bytes(b.try_into().unwrap()) as usize);
            let payload = len.and_then(|n| bytes.get(5..5 + n));
            // (noncanonical, any-numeric): canonicality is judged
            // against the i64 rendering first, else the f64 one -
            // the same two parses compare_values' numeric arms use.
            let (noncanonical, numeric) = payload
                .and_then(|p| std::str::from_utf8(p).ok())
                .map_or((false, false), |s| {
                    s.parse::<i64>().map_or_else(
                        |_| s.parse::<f64>().map_or((false, false), |f| (f.to_string() != s, true)),
                        |i| (i.to_string() != s, true),
                    )
                });
            (noncanonical, numeric, false, false, false, true)
        }
        _ => (false, false, false, false, false, false),
    }
}

/// #573: does this key carry an `Int(0)` or an `Int(1)`? The semantic
/// compare reads a Bool as 0/1 against an Int (`compare_values`'s
/// bool/int bridge), so those two values are the only Int keys an
/// `Eq Bool` candidate can match - and no exact-key probe of the Bool key
/// can see them.
fn is_bridge_int_key(bytes: &[u8]) -> bool {
    bytes.first() == Some(&2)
        && bytes
            .get(1..9)
            .and_then(|b| <[u8; 8]>::try_from(b).ok())
            .map(i64::from_be_bytes)
            .is_some_and(|v| v == 0 || v == 1)
}

/// The load path rebuilds the derived count (#476). The bytes are the
/// map's bytes: a one-field struct serializes like its field, so a
/// snapshot written before the count existed still loads.
impl<'de> Deserialize<'de> for SecondaryIndex {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let map = BTreeMap::<IndexKey, Postings>::deserialize(deserializer)?;
        let doc_count = map.values().map(|ids| ids.len()).sum();
        let (mut has_noncanonical_numeric_string, mut has_numeric_string, mut has_bool_key) =
            (false, false, false);
        let (mut has_int_key, mut has_float_key, mut has_string_key, mut has_bridge_int_key) =
            (false, false, false, false);
        let mut has_blob_key = false;
        for key in map.keys() {
            let (noncanonical, numeric, boolean, int, float, string) =
                key_cross_type_risk(key.as_bytes());
            has_noncanonical_numeric_string |= noncanonical;
            has_numeric_string |= numeric;
            has_bool_key |= boolean;
            has_int_key |= int;
            has_float_key |= float;
            has_string_key |= string;
            has_bridge_int_key |= is_bridge_int_key(key.as_bytes());
            has_blob_key |= key.as_bytes().first() == Some(&11);
        }
        Ok(Self {
            map,
            doc_count,
            has_noncanonical_numeric_string,
            has_numeric_string,
            has_bool_key,
            has_int_key,
            has_float_key,
            has_string_key,
            has_bridge_int_key,
            has_blob_key,
        })
    }
}

impl SecondaryIndex {

    pub fn get_map(&self) -> &BTreeMap<IndexKey, Postings> {
        &self.map
    }

    /// #776: stamp only the unresolved postings (snapshot import leaves them
    /// `NONE`) from `handle_of`. A posting that already carries a handle is
    /// never overwritten - a live write's handle stays authoritative. The
    /// engine calls this once after snapshot import / recovery rescan.
    pub fn fill_unresolved_handles(&mut self, handle_of: &dyn Fn(&str) -> DocHandle) {
        for postings in self.map.values_mut() {
            for (id, handle) in postings.map.iter_mut() {
                if handle.is_none() {
                    *handle = handle_of(id.as_ref());
                }
            }
        }
    }

    /// #776: stamp the handle of one doc id if the postings already carry it.
    pub fn set_handle(&mut self, key: &[u8], doc_id: &str, handle: DocHandle) {
        let probe = IndexKey::from_bytes(key);
        if let Some(p) = self.map.get_mut(&probe) {
            p.set_handle(doc_id, handle);
        }
    }

    /// The number of documents in the postings (#476): the index holds one
    /// posting per document that carries the field, so the count is the
    /// index's row count.
    pub fn doc_count(&self) -> usize {
        self.doc_count
    }

    /// #526: any non-canonical numeric String key in this index (see
    /// the field doc). The planner reads this in O(1) per query.
    pub fn has_noncanonical_numeric_string(&self) -> bool {
        self.has_noncanonical_numeric_string
    }

    /// #548: any numeric-parsing String key in this index, canonical
    /// spelling included (see the field doc).
    pub fn has_numeric_string(&self) -> bool {
        self.has_numeric_string
    }

    /// #526: any Bool key in this index (see the field doc).
    pub fn has_bool_key(&self) -> bool {
        self.has_bool_key
    }

    /// #560: any Int key in this index (see the field doc).
    pub fn has_int_key(&self) -> bool {
        self.has_int_key
    }

    /// #560: any Float key in this index (see the field doc).
    pub fn has_float_key(&self) -> bool {
        self.has_float_key
    }

    /// #573: any `Int(0)`/`Int(1)` key in this index (see the field doc).
    pub fn has_bridge_int_key(&self) -> bool {
        self.has_bridge_int_key
    }

    /// #567: any BlobLink key in this index (see the field doc).
    pub fn has_blob_key(&self) -> bool {
        self.has_blob_key
    }

    /// #560: does this index hold BOTH numeric types? Then its key order
    /// (the Int group before the Float group) is not the numeric order
    /// the semantic compare and the ORDER BY sort use.
    pub fn has_mixed_numeric_keys(&self) -> bool {
        self.has_int_key && self.has_float_key
    }

    /// #569: any String key in this index (see the field doc).
    pub fn has_string_key(&self) -> bool {
        self.has_string_key
    }

    fn note_key(&mut self, bytes: &[u8]) {
        let (noncanonical, numeric, boolean, int, float, string) = key_cross_type_risk(bytes);
        self.has_noncanonical_numeric_string |= noncanonical;
        self.has_numeric_string |= numeric;
        self.has_bool_key |= boolean;
        self.has_int_key |= int;
        self.has_float_key |= float;
        self.has_string_key |= string;
        self.has_bridge_int_key |= is_bridge_int_key(bytes);
        // #567: the BlobLink tag (11) - the blob's offset, not its value.
        self.has_blob_key |= bytes.first() == Some(&11);
    }

    pub fn insert(&mut self, key: IndexKey, doc_id: String) {
        self.insert_with_handle(key, Arc::from(doc_id), DocHandle::NONE);
    }

    /// #776: insert with the doc's derived slot handle (from the storage
    /// write path / backfill). Unresolved callers pass `DocHandle::NONE`.
    pub fn insert_with_handle(&mut self, key: IndexKey, doc_id: Arc<str>, handle: DocHandle) {
        self.note_key(key.as_bytes());
        if self.map.entry(key).or_default().insert(doc_id, handle) {
            self.doc_count += 1;
        }
    }

    /// ponytail: borrow the key - hot values (tenant-2, active=true) hit the
    /// existing entry and never allocate a key Vec (the probe is inline up
    /// to 32 bytes). The doc id rides an Arc shared across every secondary
    /// field of the same doc.
    pub fn insert_borrowed(&mut self, key: &[u8], doc_id: Arc<str>) {
        self.insert_borrowed_with_handle(key, doc_id, DocHandle::NONE);
    }

    pub fn insert_borrowed_with_handle(&mut self, key: &[u8], doc_id: Arc<str>, handle: DocHandle) {
        self.note_key(key);
        let probe = IndexKey::from_bytes(key);
        let added = match self.map.get_mut(&probe) {
            Some(ids) => ids.insert(doc_id, handle),
            None => self.map.entry(probe).or_default().insert(doc_id, handle),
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
            .flat_map(|(_, ids)| ids.ids().cloned())
            .collect()
    }

    /// Drop all entries, keep the registration (stale-snapshot rescan).
    pub fn clear(&mut self) {
        self.map.clear();
        self.doc_count = 0;
        self.has_noncanonical_numeric_string = false;
        self.has_numeric_string = false;
        self.has_bool_key = false;
        self.has_int_key = false;
        self.has_float_key = false;
        self.has_string_key = false;
        self.has_bridge_int_key = false;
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

        // The bytes are the map's bytes: the old shape (a plain map of id
        // sets) and the new one (the struct with the skipped count and the
        // non-persisted doc-slot handles) agree.
        let map: BTreeMap<IndexKey, BTreeSet<Arc<str>>> = index
            .get_map()
            .iter()
            .map(|(k, p)| (k.clone(), p.ids().cloned().collect()))
            .collect();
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

    /// #526: the cross-type flags are derived like the count (never
    /// persisted, rebuilt on load), set on insert, monotonic across
    /// removal, and reset by `clear`.
    #[test]
    fn the_cross_type_flags_are_derived_and_monotonic() {
        let mut index = SecondaryIndex::default();
        // A plain string and an Int risk nothing.
        index.insert(IndexKey::from_bytes(&[4u8, 0, 0, 0, 1, b'a']), "d1".into());
        index.insert(IndexKey::from_bytes(&[2u8, 0, 0, 0, 0, 0, 0, 0, 7]), "d2".into());
        assert!(!index.has_noncanonical_numeric_string() && !index.has_bool_key());
        // The canonical spelling "5" risks nothing for an exact-key
        // claim: the alternatives union probes it exactly for both
        // Int(5) and Float(5.0). It still counts for RANGE claims
        // (#548), where any numeric string can diverge.
        let canonical = IndexKey::from_bytes(&[4u8, 0, 0, 0, 1, b'5']);
        index.insert_borrowed(canonical.as_bytes(), Arc::from("d1b"));
        assert!(!index.has_noncanonical_numeric_string());
        assert!(index.has_numeric_string());

        let numeric = IndexKey::from_bytes(&[4u8, 0, 0, 0, 4, b'0', b'0', b'0', b'5']);
        index.insert_borrowed(numeric.as_bytes(), Arc::from("d3"));
        index.insert_borrowed(&[1u8, 1], Arc::from("d4"));
        assert!(index.has_noncanonical_numeric_string() && index.has_bool_key());

        // Load rebuilds both.
        let loaded: SecondaryIndex =
            bincode::deserialize(&bincode::serialize(&index).expect("serialize"))
                .expect("deserialize");
        assert!(loaded.has_noncanonical_numeric_string() && loaded.has_bool_key());

        // Removal never clears (monotonic by contract); clear resets.
        index.remove(numeric.as_bytes(), "d3");
        assert!(index.has_noncanonical_numeric_string(), "removal never clears the flag");
        index.clear();
        assert!(!index.has_noncanonical_numeric_string() && !index.has_bool_key());
        assert!(!index.has_numeric_string());
    }
}

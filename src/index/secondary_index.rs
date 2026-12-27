use crate::index::index_key::IndexKey;
use smallvec::SmallVec;
use std::cmp::Ordering;
use std::ops::{Bound, Deref, RangeBounds};
use std::sync::Arc;
use serde::{Serialize, Deserialize};

/// The sorted posting ids of one index key (#787).
///
/// Replaces `BTreeSet<Arc<str>>`: a unique field's bucket holds its single
/// id inline (no B-tree leaf allocation per key), and a multi-id bucket
/// spills to one contiguous slice instead of a node chain. Order and
/// dedupe semantics are the old `BTreeSet`'s: ids stay sorted, so every
/// scan walks them in the same order.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PostingList(SmallVec<[Arc<str>; 1]>);

impl PostingList {
    pub fn insert(&mut self, id: Arc<str>) -> bool {
        // Sorted append (the bulk-load order) skips the binary search.
        if let Some(last) = self.0.last() {
            match last.as_ref().cmp(id.as_ref()) {
                Ordering::Less => {
                    self.0.push(id);
                    return true;
                }
                Ordering::Equal => return false,
                Ordering::Greater => {}
            }
        } else {
            self.0.push(id);
            return true;
        }
        match self
            .0
            .binary_search_by(|probe| probe.as_ref().cmp(id.as_ref()))
        {
            Ok(_) => false,
            Err(pos) => {
                self.0.insert(pos, id);
                true
            }
        }
    }

    pub fn remove(&mut self, id: &str) -> bool {
        match self
            .0
            .binary_search_by(|probe| probe.as_ref().cmp(id))
        {
            Ok(pos) => {
                self.0.remove(pos);
                true
            }
            Err(_) => false,
        }
    }
}

impl Deref for PostingList {
    type Target = [Arc<str>];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<'a> IntoIterator for &'a PostingList {
    type Item = &'a Arc<str>;
    type IntoIter = std::slice::Iter<'a, Arc<str>>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

/// Keys per chunk of [`PostingMap`] (#802). A new unique key shifts at most
/// one chunk's entries; a range walk iterates contiguous chunk slices.
const CHUNK_KEYS: usize = 64;

/// Chunked sorted map from an encoded index key to its posting list (#802).
///
/// Replaces the outer `BTreeMap<IndexKey, PostingList>`: the sorted entries
/// live in contiguous chunks (at most `CHUNK_KEYS` entries), so a range walk
/// steps flat slices instead of chasing tree nodes, can be split at chunk
/// boundaries, and a write never memmoves the whole collection. The
/// persisted bytes are the old map's bytes: length followed by sorted
/// `(key, posting)` entries (custom `Serialize`/`Deserialize` below).
#[derive(Default, Debug)]
pub struct PostingMap {
    chunks: Vec<Vec<(IndexKey, PostingList)>>,
    len: usize,
}

impl PostingMap {
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn clear(&mut self) {
        self.chunks.clear();
        self.len = 0;
    }

    /// First chunk whose last key is >= `key` (chunks are non-empty and
    /// ordered, so the predicate is monotonic).
    fn chunk_index(&self, key: &IndexKey) -> usize {
        self.chunks.partition_point(|chunk| {
            chunk
                .last()
                .is_some_and(|(last, _)| last.cmp(key) == Ordering::Less)
        })
    }

    pub fn get(&self, key: &IndexKey) -> Option<&PostingList> {
        let ci = self.chunk_index(key);
        let chunk = self.chunks.get(ci)?;
        match chunk.binary_search_by(|(k, _)| k.cmp(key)) {
            Ok(i) => Some(&chunk[i].1),
            Err(_) => None,
        }
    }

    /// Add `doc_id` to the key's posting bucket, creating the bucket when the
    /// key is new. Returns whether the posting was added (dedupe keeps the
    /// old answer false).
    fn insert_doc(&mut self, key: IndexKey, doc_id: Arc<str>) -> bool {
        if self.chunks.is_empty() {
            let mut ids = PostingList::default();
            ids.insert(doc_id);
            self.chunks.push(vec![(key, ids)]);
            self.len = 1;
            return true;
        }
        // Sorted bulk load: the new key sorts after the tail entry.
        let tail = self.chunks.last().expect("chunks are never empty");
        if tail
            .last()
            .is_some_and(|(last, _)| last.cmp(&key) == Ordering::Less)
        {
            if tail.len() >= CHUNK_KEYS {
                self.chunks.push(Vec::with_capacity(CHUNK_KEYS / 2));
            }
            let tail = self.chunks.last_mut().expect("chunks are never empty");
            let mut ids = PostingList::default();
            ids.insert(doc_id);
            tail.push((key, ids));
            self.len += 1;
            return true;
        }
        let ci = self.chunk_index(&key);
        if ci == self.chunks.len() {
            let mut ids = PostingList::default();
            ids.insert(doc_id);
            self.chunks.last_mut().expect("chunks are never empty").push((key, ids));
            self.len += 1;
            return true;
        }
        let chunk = &mut self.chunks[ci];
        match chunk.binary_search_by(|(k, _)| k.cmp(&key)) {
            Ok(i) => chunk[i].1.insert(doc_id),
            Err(i) => {
                let mut ids = PostingList::default();
                ids.insert(doc_id);
                chunk.insert(i, (key, ids));
                self.len += 1;
                if chunk.len() > CHUNK_KEYS {
                    let tail = chunk.split_off(chunk.len() / 2);
                    self.chunks.insert(ci + 1, tail);
                }
                true
            }
        }
    }

    /// Remove `doc_id` from the key's bucket; an emptied bucket drops the key,
    /// and an emptied chunk drops (small neighbours merge when they fit).
    fn remove_doc(&mut self, key: &IndexKey, doc_id: &str) -> bool {
        let ci = self.chunk_index(key);
        if ci >= self.chunks.len() {
            return false;
        }
        let pos = match self.chunks[ci].binary_search_by(|(k, _)| k.cmp(key)) {
            Ok(pos) => pos,
            Err(_) => return false,
        };
        if !self.chunks[ci][pos].1.remove(doc_id) {
            return false;
        }
        if self.chunks[ci][pos].1.is_empty() {
            self.chunks[ci].remove(pos);
            self.len -= 1;
            if self.chunks[ci].is_empty() {
                self.chunks.remove(ci);
            } else if self.chunks[ci].len() < CHUNK_KEYS / 2 {
                if ci + 1 < self.chunks.len()
                    && self.chunks[ci].len() + self.chunks[ci + 1].len() <= CHUNK_KEYS
                {
                    let next = self.chunks.remove(ci + 1);
                    self.chunks[ci].extend(next);
                } else if ci > 0
                    && self.chunks[ci - 1].len() + self.chunks[ci].len() <= CHUNK_KEYS
                {
                    let cur = self.chunks.remove(ci);
                    self.chunks[ci - 1].extend(cur);
                }
            }
        }
        true
    }

    /// First position (chunk, index) whose key is `>` `key` when `strict`,
    /// else `>=` `key`. `(chunks.len(), 0)` means past the last entry.
    fn first_accepting(chunks: &[Vec<(IndexKey, PostingList)>], key: &IndexKey, strict: bool) -> (usize, usize) {
        let ci = chunks.partition_point(|chunk| match chunk.last() {
            Some((last, _)) => {
                if strict {
                    last.cmp(key) != Ordering::Greater
                } else {
                    last.cmp(key) == Ordering::Less
                }
            }
            None => true,
        });
        let Some(chunk) = chunks.get(ci) else {
            return (chunks.len(), 0);
        };
        let idx = chunk.partition_point(|(k, _)| {
            if strict {
                k.cmp(key) != Ordering::Greater
            } else {
                k.cmp(key) == Ordering::Less
            }
        });
        (ci, idx)
    }

    fn start_pos(chunks: &[Vec<(IndexKey, PostingList)>], bound: Bound<&IndexKey>) -> (usize, usize) {
        match bound {
            Bound::Unbounded => (0, 0),
            Bound::Included(k) => Self::first_accepting(chunks, k, false),
            Bound::Excluded(k) => Self::first_accepting(chunks, k, true),
        }
    }

    fn end_pos(chunks: &[Vec<(IndexKey, PostingList)>], bound: Bound<&IndexKey>) -> (usize, usize) {
        match bound {
            Bound::Unbounded => (chunks.len(), 0),
            Bound::Included(k) => Self::first_accepting(chunks, k, true),
            Bound::Excluded(k) => Self::first_accepting(chunks, k, false),
        }
    }

    /// Forward/reverse iterator over `(key, posting)` entries in the range,
    /// in the same value order as the old `BTreeMap::range`.
    pub fn range<R: RangeBounds<IndexKey>>(&self, bounds: R) -> PostingIter<'_> {
        let (front_chunk, front_idx) = Self::start_pos(&self.chunks, bounds.start_bound());
        let (back_chunk, back_idx) = Self::end_pos(&self.chunks, bounds.end_bound());
        PostingIter {
            chunks: &self.chunks,
            front_chunk,
            front_idx,
            back_chunk,
            back_idx,
        }
    }

    pub fn iter(&self) -> PostingIter<'_> {
        self.range(..)
    }

    pub fn keys(&self) -> impl DoubleEndedIterator<Item = &IndexKey> + '_ {
        self.iter().map(|(k, _)| k)
    }

    pub fn values(&self) -> impl DoubleEndedIterator<Item = &PostingList> + '_ {
        self.iter().map(|(_, v)| v)
    }

    /// Contiguous chunk slices covering the range in ascending order; the
    /// caller walks slices in reverse (and each slice reversed) for the
    /// descending order. Splittable by chunk boundary without changing row
    /// order or early stop (#802).
    pub fn range_slices<R: RangeBounds<IndexKey>>(&self, bounds: R) -> PostingSlices<'_> {
        let (front_chunk, front_idx) = Self::start_pos(&self.chunks, bounds.start_bound());
        let (back_chunk, back_idx) = Self::end_pos(&self.chunks, bounds.end_bound());
        PostingSlices {
            chunks: &self.chunks,
            front_chunk,
            front_idx,
            back_chunk,
            back_idx,
        }
    }
}

impl<'a> IntoIterator for &'a PostingMap {
    type Item = (&'a IndexKey, &'a PostingList);
    type IntoIter = PostingIter<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// Range iterator over [`PostingMap`] entries, double-ended for `.rev()`.
pub struct PostingIter<'a> {
    chunks: &'a [Vec<(IndexKey, PostingList)>],
    /// Inclusive front position.
    front_chunk: usize,
    front_idx: usize,
    /// Exclusive back position; `(chunks.len(), 0)` is past the last entry.
    back_chunk: usize,
    back_idx: usize,
}

impl<'a> PostingIter<'a> {
    #[inline]
    fn exhausted(&self) -> bool {
        (self.front_chunk, self.front_idx) >= (self.back_chunk, self.back_idx)
    }

    #[inline]
    fn advance_front(&mut self) {
        if self.front_chunk < self.chunks.len()
            && self.front_idx >= self.chunks[self.front_chunk].len()
        {
            self.front_chunk += 1;
            self.front_idx = 0;
        }
    }
}

impl<'a> Iterator for PostingIter<'a> {
    type Item = (&'a IndexKey, &'a PostingList);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.exhausted() || self.front_chunk >= self.chunks.len() {
                return None;
            }
            let chunk = &self.chunks[self.front_chunk];
            if self.front_idx < chunk.len() {
                let (key, posting) = &chunk[self.front_idx];
                self.front_idx += 1;
                self.advance_front();
                return Some((key, posting));
            }
            self.front_chunk += 1;
            self.front_idx = 0;
        }
    }
}

impl<'a> DoubleEndedIterator for PostingIter<'a> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        loop {
            if self.exhausted() {
                return None;
            }
            if self.back_chunk >= self.chunks.len() {
                let last = self.chunks.len().checked_sub(1)?;
                self.back_chunk = last;
                self.back_idx = self.chunks[last].len();
                continue;
            }
            if self.back_idx == 0 {
                if self.back_chunk == 0 {
                    return None;
                }
                self.back_chunk -= 1;
                self.back_idx = self.chunks[self.back_chunk].len();
                continue;
            }
            self.back_idx -= 1;
            let (key, posting) = &self.chunks[self.back_chunk][self.back_idx];
            return Some((key, posting));
        }
    }
}

/// Double-ended iterator over the contiguous chunk slices of a range.
pub struct PostingSlices<'a> {
    chunks: &'a [Vec<(IndexKey, PostingList)>],
    front_chunk: usize,
    front_idx: usize,
    back_chunk: usize,
    back_idx: usize,
}

impl<'a> Iterator for PostingSlices<'a> {
    type Item = &'a [(IndexKey, PostingList)];

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if (self.front_chunk, self.front_idx) >= (self.back_chunk, self.back_idx)
                || self.front_chunk >= self.chunks.len()
            {
                return None;
            }
            let chunk = &self.chunks[self.front_chunk];
            let start = self.front_idx;
            let end = if self.front_chunk == self.back_chunk {
                self.back_idx
            } else {
                chunk.len()
            };
            if start < end {
                if self.front_chunk == self.back_chunk {
                    self.front_idx = self.back_idx;
                } else {
                    self.front_chunk += 1;
                    self.front_idx = 0;
                }
                return Some(&chunk[start..end]);
            }
            self.front_chunk += 1;
            self.front_idx = 0;
        }
    }
}

impl<'a> DoubleEndedIterator for PostingSlices<'a> {
    fn next_back(&mut self) -> Option<Self::Item> {
        loop {
            if (self.front_chunk, self.front_idx) >= (self.back_chunk, self.back_idx) {
                return None;
            }
            if self.back_chunk >= self.chunks.len() {
                let last = self.chunks.len().checked_sub(1)?;
                self.back_chunk = last;
                self.back_idx = self.chunks[last].len();
                continue;
            }
            if self.back_idx == 0 {
                if self.back_chunk == 0 {
                    return None;
                }
                self.back_chunk -= 1;
                self.back_idx = self.chunks[self.back_chunk].len();
                continue;
            }
            let chunk = &self.chunks[self.back_chunk];
            let start = if self.front_chunk == self.back_chunk {
                self.front_idx
            } else {
                0
            };
            let end = self.back_idx;
            if start < end {
                if self.front_chunk == self.back_chunk {
                    self.back_idx = self.front_idx;
                } else {
                    self.back_chunk -= 1;
                    self.back_idx = if self.back_chunk < self.chunks.len() {
                        self.chunks[self.back_chunk].len()
                    } else {
                        0
                    };
                }
                return Some(&chunk[start..end]);
            }
            self.back_idx = 0;
        }
    }
}

impl Serialize for PostingMap {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(self.len))?;
        for (key, posting) in self.iter() {
            map.serialize_entry(key, posting)?;
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for PostingMap {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct MapVisitor;
        impl<'de> serde::de::Visitor<'de> for MapVisitor {
            type Value = PostingMap;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a posting map")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut entries: Vec<(IndexKey, PostingList)> =
                    Vec::with_capacity(map.size_hint().unwrap_or(0));
                while let Some((key, posting)) = map.next_entry::<IndexKey, PostingList>()? {
                    entries.push((key, posting));
                }
                if !entries.windows(2).all(|w| w[0].0.cmp(&w[1].0) != Ordering::Greater) {
                    // Old snapshots persisted the raw-byte map order; the
                    // BTreeMap load re-sorted by value order - same here.
                    entries.sort_by(|a, b| a.0.cmp(&b.0));
                }
                let mut chunks: Vec<Vec<(IndexKey, PostingList)>> =
                    Vec::with_capacity(entries.len() / CHUNK_KEYS + 1);
                let mut iter = entries.into_iter().peekable();
                let mut len = 0usize;
                while iter.peek().is_some() {
                    let mut chunk = Vec::with_capacity(CHUNK_KEYS);
                    while chunk.len() < CHUNK_KEYS {
                        if let Some(entry) = iter.next() {
                            chunk.push(entry);
                        } else {
                            break;
                        }
                    }
                    len += chunk.len();
                    chunks.push(chunk);
                }
                Ok(PostingMap { chunks, len })
            }
        }
        deserializer.deserialize_map(MapVisitor)
    }
}

#[derive(Default, Debug, Serialize)]
pub struct SecondaryIndex {
    /// The postings, keyed by the encoded value. The map orders the keys by
    /// the VALUE they carry, not by their raw bytes (#472): the encoded
    /// order put the negative Ints after the positives and sorted the
    /// Strings by length first, so a range pushdown and an ORDER BY that
    /// rode the index answered with the wrong rows.
    map: PostingMap,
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
        let map = PostingMap::deserialize(deserializer)?;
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

    pub fn get_map(&self) -> &PostingMap {
        &self.map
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
        self.note_key(key.as_bytes());
        if self.map.insert_doc(key, Arc::from(doc_id)) {
            self.doc_count += 1;
        }
    }

    /// ponytail: borrow the key — hot values (tenant-2, active=true) hit the
    /// existing entry and never allocate a key Vec (the probe is inline up
    /// to 32 bytes). The doc id rides an Arc shared across every secondary
    /// field of the same doc.
    pub fn insert_borrowed(&mut self, key: &[u8], doc_id: Arc<str>) {
        self.note_key(key);
        let probe = IndexKey::from_bytes(key);
        if self.map.insert_doc(probe, doc_id) {
            self.doc_count += 1;
        }
    }

    pub fn remove(&mut self, key: &[u8], doc_id: &str) {
        let probe = IndexKey::from_bytes(key);
        if self.map.remove_doc(&probe, doc_id) {
            self.doc_count -= 1;
        }
    }

    /// Borrowed sorted posting ids of one exact key (#808 follow-up) - the
    /// mutation/conflict probe reads the posting slice without cloning a Vec.
    /// `None` when the key is absent.
    pub fn exact_posting(&self, key: &[u8]) -> Option<&[Arc<str>]> {
        self.map
            .get(&IndexKey::from_bytes(key))
            .map(|ids| &ids[..])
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
    use crate::document::value::Value;
    use std::collections::{BTreeMap, BTreeSet};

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
        let new: BTreeMap<IndexKey, PostingList> =
            bincode::deserialize(&bytes).expect("deserialize");
        assert_eq!(new.len(), old.len());
        for (key, ids) in &old {
            let loaded = new.get(&IndexKey::from_bytes(key)).expect("posting present");
            let expected: Vec<Arc<str>> = ids.iter().cloned().collect();
            assert_eq!(
                &loaded[..],
                &expected[..],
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

        // The bytes are the old map's bytes: serialize the same entries in
        // the pre-#787 `BTreeSet` shape and compare.
        let map: BTreeMap<IndexKey, BTreeSet<Arc<str>>> = index
            .get_map()
            .iter()
            .map(|(k, ids)| (k.clone(), ids.iter().cloned().collect()))
            .collect();
        assert_eq!(
            bincode::serialize(&index).expect("serialize"),
            bincode::serialize(&map).expect("serialize"),
            "the count and the dense representation must not reach the snapshot"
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

    /// #787: the dense posting list keeps the old BTreeSet contract -
    /// sorted ids, dedupe, remove, and the snapshot round trip.
    #[test]
    fn the_posting_list_keeps_sorted_dedupe_and_remove_semantics() {
        let mut list = PostingList::default();
        // Unsorted inserts must come out sorted, and duplicates reject.
        for id in ["d3", "d1", "d2", "d2", "d0"] {
            list.insert(Arc::from(id));
        }
        let ids: Vec<&str> = list.iter().map(|s| s.as_ref()).collect();
        assert_eq!(ids, vec!["d0", "d1", "d2", "d3"]);
        assert_eq!(list.len(), 4);
        assert!(!list.insert(Arc::from("d2")), "duplicate rejected");
        assert!(list.remove("d1"));
        assert!(!list.remove("d1"), "missing remove changes nothing");
        let ids: Vec<&str> = list.iter().map(|s| s.as_ref()).collect();
        assert_eq!(ids, vec!["d0", "d2", "d3"]);
        // Reverse iteration (the reverse scan path) stays available.
        let rev: Vec<&str> = list.iter().rev().map(|s| s.as_ref()).collect();
        assert_eq!(rev, vec!["d3", "d2", "d0"]);

        let bytes = bincode::serialize(&list).expect("serialize");
        let loaded: PostingList = bincode::deserialize(&bytes).expect("deserialize");
        assert_eq!(loaded.len(), 3);
        let ids: Vec<&str> = loaded.iter().map(|s| s.as_ref()).collect();
        assert_eq!(ids, vec!["d0", "d2", "d3"]);
        let back = bincode::serialize(&loaded).expect("re-serialize");
        assert_eq!(bytes, back, "snapshot bytes stable across load");
    }

    /// #802: the chunked map must answer exactly like the old `BTreeMap`
    /// for get/insert/remove/range/reverse/slices, split and merge the
    /// chunks on growth and shrink, and keep the persisted bytes identical.
    #[test]
    fn posting_map_matches_btreemap_across_chunk_boundaries() {
        use std::ops::Bound;
        let mut oracle: BTreeMap<IndexKey, BTreeSet<Arc<str>>> = BTreeMap::new();
        let mut map = PostingMap::default();
        // Deterministic pseudo-random keys/ids crossing several chunks.
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for step in 0..600usize {
            let k = (next() % 200) as i64 - 100;
            let key_bytes = crate::index::index_key::encode_scalar(&Value::Int(k));
            let id = format!("d{:04}", next() % 40);
            let key = IndexKey::from_bytes(&key_bytes);
            if step % 3 == 2 {
                // Remove path (bucket empty drops the key and may merge).
                let existed = oracle
                    .get_mut(&key)
                    .map(|set| set.remove(id.as_str()))
                    .unwrap_or(false);
                assert_eq!(map.remove_doc(&key, &id), existed, "remove step {step}");
                if oracle.get(&key).is_some_and(|set| set.is_empty()) {
                    // Oracle drops the emptied bucket like the index does.
                    oracle.remove(&key);
                }
            } else {
                let added = oracle
                    .entry(key.clone())
                    .or_default()
                    .insert(Arc::<str>::from(id.as_str()));
                assert_eq!(map.insert_doc(key.clone(), Arc::from(id.as_str())), added, "insert step {step}");
            }
            assert_eq!(map.len(), oracle.len(), "len step {step}");
            if step % 50 == 0 {
                for (k, ids) in &oracle {
                    let got = map.get(k).expect("key present");
                    let want: Vec<&str> = ids.iter().map(|s| s.as_ref()).collect();
                    let got: Vec<&str> = got.iter().map(|s| s.as_ref()).collect();
                    assert_eq!(got, want, "get step {step}");
                }
            }
        }
        // Full walk, reverse walk, range bounds in both directions.
        let full: Vec<(Vec<u8>, Vec<String>)> = map
            .iter()
            .map(|(k, ids)| (k.as_bytes().to_vec(), ids.iter().map(|s| s.to_string()).collect()))
            .collect();
        let want_full: Vec<(Vec<u8>, Vec<String>)> = oracle
            .iter()
            .map(|(k, ids)| (k.as_bytes().to_vec(), ids.iter().map(|s| s.to_string()).collect()))
            .collect();
        assert_eq!(full, want_full, "full order");
        let rev_keys: Vec<Vec<u8>> = map.keys().rev().map(|k| k.as_bytes().to_vec()).collect();
        let want_rev: Vec<Vec<u8>> = oracle.keys().rev().map(|k| k.as_bytes().to_vec()).collect();
        assert_eq!(rev_keys, want_rev, "reverse order");
        for (lo, hi, lo_inc, hi_inc) in [
            (-50i64, 50i64, true, true),
            (-50, 50, false, true),
            (-50, 50, true, false),
            (-100, 20, false, false),
            (-20, 200, true, true),
        ] {
            let lo_key = IndexKey::from_bytes(&crate::index::index_key::encode_scalar(&Value::Int(lo)));
            let hi_key = IndexKey::from_bytes(&crate::index::index_key::encode_scalar(&Value::Int(hi)));
            let sb = if lo_inc { Bound::Included(lo_key.clone()) } else { Bound::Excluded(lo_key.clone()) };
            let eb = if hi_inc { Bound::Included(hi_key.clone()) } else { Bound::Excluded(hi_key.clone()) };
            let got: Vec<Vec<u8>> = map
                .range((sb.clone(), eb.clone()))
                .map(|(k, _)| k.as_bytes().to_vec())
                .collect();
            let want: Vec<Vec<u8>> = oracle
                .range((sb.clone(), eb.clone()))
                .map(|(k, _)| k.as_bytes().to_vec())
                .collect();
            assert_eq!(got, want, "range {lo}..{hi} inc={lo_inc}/{hi_inc}");
            // The chunk slices flatten to the same sequence, both directions.
            let flat: Vec<Vec<u8>> = map
                .range_slices((sb.clone(), eb.clone()))
                .flat_map(|chunk| chunk.iter())
                .map(|(k, _)| k.as_bytes().to_vec())
                .collect();
            assert_eq!(flat, want, "slices forward {lo}..{hi}");
            let flat_rev: Vec<Vec<u8>> = map
                .range_slices((sb.clone(), eb.clone()))
                .rev()
                .flat_map(|chunk| chunk.iter().rev())
                .map(|(k, _)| k.as_bytes().to_vec())
                .collect();
            let want_rev: Vec<Vec<u8>> = want.iter().rev().cloned().collect();
            assert_eq!(flat_rev, want_rev, "slices reverse {lo}..{hi}");
        }
        // Snapshot bytes: the same serialized map as before chunking, the
        // same bytes on re-serialize, and the map survives a load.
        let bytes = bincode::serialize(&map).expect("serialize");
        let old_shape: BTreeMap<IndexKey, PostingList> = oracle
            .iter()
            .map(|(k, ids)| {
                (
                    k.clone(),
                    {
                        let mut list = PostingList::default();
                        for id in ids {
                            list.insert(id.clone());
                        }
                        list
                    },
                )
            })
            .collect();
        assert_eq!(
            bytes,
            bincode::serialize(&old_shape).expect("serialize old"),
            "persisted bytes equal the BTreeMap shape"
        );
        let loaded: PostingMap = bincode::deserialize(&bytes).expect("deserialize");
        assert_eq!(loaded.len(), map.len());
        assert_eq!(bincode::serialize(&loaded).expect("re-serialize"), bytes);
    }

    /// #802: the deserializer also accepts an old raw-byte-ordered snapshot
    /// (the BTreeMap load re-sorted by value order) and chunks it.
    #[test]
    fn posting_map_deserializes_old_ordered_snapshots() {
        let mut old: BTreeMap<IndexKey, PostingList> = BTreeMap::new();
        for (raw, id) in [
            (vec![2u8, 0, 0, 0, 0, 0, 0, 0, 7], "positive"),
            (vec![2u8, 255, 255, 255, 255, 255, 255, 255, 249], "negative"),
            (vec![4u8, 0, 0, 0, 2, b'a', b'z'], "string"),
        ] {
            let mut list = PostingList::default();
            list.insert(Arc::from(id));
            old.insert(IndexKey::from_bytes(&raw), list);
        }
        let bytes = bincode::serialize(&old).expect("serialize");
        let loaded: PostingMap = bincode::deserialize(&bytes).expect("deserialize");
        let order: Vec<&[u8]> = loaded.keys().map(|k| k.as_bytes()).collect();
        assert_eq!(order[0], &[2u8, 255, 255, 255, 255, 255, 255, 255, 249][..]);
        assert_eq!(order[1], &[2u8, 0, 0, 0, 0, 0, 0, 0, 7][..]);
        assert_eq!(order[2], &[4u8, 0, 0, 0, 2, b'a', b'z'][..]);
    }
}

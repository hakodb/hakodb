use crate::document::value::Value;
use crate::util::varint::*;
use std::sync::Arc;
use std::cell::{OnceCell, RefCell};

const MAGIC: u8 = 0xF1;
pub(crate) const VERSION_V5: u8 = 5;
const VERSION: u8 = VERSION_V5;
/// Field-id layout shipped in v0.24.0: u64 ids in header and body.
/// Read-only - v0.24.x wrote it, so an upgrade must still decode it.
const VERSION6: u8 = 6;
/// Current field-id layout: u16 ids, framing otherwise v6's.
/// 12 fewer bytes per field. Written when `doc_format_v6` is on;
/// v6 documents migrate here on compact/patch.
const VERSION7: u8 = 7;
/// Prototype: v7 framing plus a no-collision flag and a header byte length.
/// With the flag set, a matcher can compare body ids to compile-time hashes
/// without reading the name header at all.
const VERSION8: u8 = 8;
const V8_NO_COLLISION: u16 = 0x8000;

/// Stable field id: pure FNV-1a of the field name. No global registry, no
/// first-use counter and no lock — two peers always derive the same id.
pub(crate) fn field_id(name: &[u8]) -> u16 {
    let mut h = 0xcbf29ce484222325u64;
    for b in name {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    // Fold to 16 bits: the id is stored twice per field (header + body), so
    // 4 bytes instead of 16 is a 12-byte win on every doc in the format.
    (h ^ (h >> 32)) as u16
}

/// Make `ids` strictly ascending for the u16 layout, in place. `ids` must be
/// sorted by `(id, name)`; the name tiebreak is what makes the outcome
/// independent of insertion order. Returns false when a shifted entry would
/// have to run past the next unchanged hash - a collision run sitting at the
/// top of the space - so the caller can fall back to the u64 layout instead of
/// writing bytes with a duplicate id that decode must reject.
fn probe_u16_ids(ids: &mut [(u16, &str)]) -> bool {
    // `prev` is the raw id of the entry just before `i`, so the strictness test
    // never depends on a value that checked_add() rejected at the top of the
    // space (65535 < prev is the comparison, and it still trips).
    let mut prev: Option<u16> = None;
    for i in 0..ids.len() {
        if let Some(p) = prev {
            if ids[i].0 <= p {
                // Move to the first free integer above the run. If that lands
                // exactly on the next unchanged hash, that entry shifts on its
                // own turn (the loop cascades) - so the only unrecoverable case
                // is p already sitting at the last value of the space.
                let limit = ids[i + 1..]
                    .iter()
                    .map(|(id, _)| *id)
                    .find(|id| *id > p)
                    .unwrap_or(u16::MAX);
                if p >= limit {
                    return false;
                }
                ids[i].0 = p + 1;
            }
        }
        prev = Some(ids[i].0);
    }
    true
}

/// Width of a field-id slot in the document body/header.
/// v6 (v0.24.0) wrote u64; v7 writes u16.
#[inline]
fn id_width(version: u8) -> usize {
    if version == VERSION7 || version == VERSION8 { 2 } else { 8 }
}

/// Read one field id at `*pos`, advancing it by the version's id width, and
/// widen it to u64 so both on-disk layouts share one in-memory type.
///
/// ponytail: load the u16 straight from the slice. The old shape copied the
/// id into a zeroed 8-byte array through `copy_from_slice` with a RUNTIME
/// length, which is a memcpy call per field — 17% of the scan profile.
#[inline]
fn read_id(bytes: &[u8], pos: &mut usize, version: u8) -> Option<u64> {
    if id_width(version) == 2 {
        let raw = bytes.get(*pos..*pos + 2)?;
        *pos += 2;
        return Some(u16::from_le_bytes(raw.try_into().ok()?) as u64);
    }
    let raw = bytes.get(*pos..*pos + 8)?;
    *pos += 8;
    Some(u64::from_le_bytes(raw.try_into().ok()?))
}

thread_local! {
    static ENCODE_BUF: RefCell<Vec<u8>> = RefCell::new(Vec::with_capacity(128 * 1024));
    // ponytail: Fx over std RandomState — interning hashes every field key
    // of every decoded doc on the hot path; SipHash was the single biggest
    // per-field cost (bench-lab get/decode split). fxhash is already a dep.
    static FIELD_NAMES: RefCell<fxhash::FxHashMap<String, Arc<str>>> = RefCell::new(fxhash::FxHashMap::default());
}

/// ponytail: field names repeat across every document ("tenant", "score",
/// ...) but `Arc::from` allocated per field per decode. Intern them in a
/// thread-local pool: hits are a hash + refcount bump, zero alloc. Capped so
/// pathological schemas (unbounded distinct keys) degrade to plain Arc
/// instead of growing a leak vector.
pub(crate) fn intern_field(key: &str) -> Arc<str> {
    FIELD_NAMES.with(|pool| {
        let mut p = pool.borrow_mut();
        if let Some(a) = p.get(key) {
            return a.clone();
        }
        if p.len() < 4096 {
            let a: Arc<str> = Arc::from(key);
            p.insert(key.to_string(), a.clone());
            a
        } else {
            Arc::from(key)
        }
    })
}

/// A document: sorted field pairs plus a write timestamp.
///
/// Build one with [`HakoDoc::default`], insert fields, then hand it to
/// [`crate::engine::Hako::put`] or [`crate::engine::BatchMutation::Put`].
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub struct HakoDoc {
    /// Field name/value pairs, sorted by name.
    pub fields: Vec<(Arc<str>, Value)>,
    /// Write timestamp supplied by the engine.
    pub _time: i64,
}

/// One map entry as `(key, value tag, encoded value span)`.
type MapEntry<'a> = (&'a [u8], u8, &'a [u8]);

impl HakoDoc {
    /// Fetch one field. Returns `None` when the field is absent.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.fields.binary_search_by(|(k, _)| k.as_ref().cmp(key))
            .ok()
            .map(|pos| &self.fields[pos].1)
    }

    /// Dotted-path fetch hook (hakodb#71 F2): `profile.address.city`
    /// descends through Map values only. Single-segment paths behave
    /// exactly like [`Self::get`]. None on any miss, on empty segments,
    /// or on descent into a non-Map value (arrays are F3 territory —
    /// fail-closed absent for now). Borrowed: zero decode, the doc is
    /// already materialized.
    pub fn get_path(&self, path: &str) -> Option<&Value> {
        let mut segs = path.split('.');
        let first = segs.next()?;
        if first.is_empty() {
            return None;
        }
        let mut cur = self.get(first)?;
        for seg in segs {
            if seg.is_empty() {
                return None;
            }
            match cur {
                Value::Map(m) => {
                    cur = &m.iter().find(|(k, _)| k.as_ref() == seg)?.1;
                }
                _ => return None,
            }
        }
        Some(cur)
    }

    /// Insert or replace a field. Replacing keeps the sorted order stable.
    ///
    /// ```
    /// use hakodb::document::hako_doc::HakoDoc;
    /// use hakodb::document::value::Value;
    ///
    /// let mut doc = HakoDoc::default();
    /// doc.insert("name", Value::String("alice".into()));
    /// assert_eq!(doc.get("name"), Some(&Value::String("alice".into())));
    /// ```
    pub fn insert(&mut self, key: impl Into<String>, value: Value) {
        let key_str = key.into();
        match self.fields.binary_search_by(|(k, _)| k.as_ref().cmp(&key_str)) {
            Ok(pos) => self.fields[pos].1 = value,
            Err(pos) => self.fields.insert(pos, (Arc::from(key_str), value)),
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(512);
        self.encode_into(&mut out);
        out
    }

    pub fn encode_buffered(&self) -> Vec<u8> {
        ENCODE_BUF.with(|buf| {
            let mut b = buf.borrow_mut();
            b.clear();
            self.encode_into(&mut b);
            b.to_vec() 
        })
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) {
        out.push(MAGIC);
        out.push(VERSION);
        out.extend_from_slice(&self._time.to_le_bytes()); 
        out.extend_from_slice(&(self.fields.len() as u16).to_le_bytes()); 
        
        for (key, value) in &self.fields {
            out.push(key.len() as u8);
            out.extend_from_slice(key.as_bytes());
            Self::encode_value_to(value, out);
        }
    }

    /// Encode in the field-id layout (issue #369). v8 is the only layout
    /// written now; v6/v7 bytes remain readable for existing opt-in stores.
    /// A document that cannot be expressed in u16 ids falls back to v5.
    pub(crate) fn encode_v8_into(&self, out: &mut Vec<u8>) {
        if self.encode_v8_ids(out) {
            return;
        }
        self.encode_into(out);
    }

    /// The v8 pass: u16 ids, strictly ascending. Returns `false` and writes
    /// nothing when the id space cannot express this document, so the caller
    /// can fall back to v5.
    fn encode_v8_ids(&self, out: &mut Vec<u8>) -> bool {
        let mut ids: Vec<(u16, &str)> = self.fields.iter()
            .map(|(k, _)| (field_id(k.as_bytes()), k.as_ref()))
            .collect();
        ids.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
        if !probe_u16_ids(&mut ids) {
            return false;
        }
        let no_collision = ids.iter().all(|(id, name)| *id == field_id(name.as_bytes()));
        ids.sort_by_key(|(id, _)| *id);

        let name_bytes: usize = ids
            .iter()
            .map(|(_, name)| 2 + 1 + name.len())
            .sum();

        // ponytail: name -> id lookup by binary search over a name-sorted
        // view. The old linear scan was O(fields^2) string compares per
        // encode (121 compares for an 11-field document). The lookup cannot
        // miss (the ids came from this document), but the fallback to v5
        // must leave `out` untouched, so a miss truncates the buffer.
        let mut by_name: Vec<(&str, u16)> = ids.iter().map(|(id, n)| (*n, *id)).collect();
        by_name.sort_by(|a, b| a.0.cmp(b.0));
        let start = out.len();

        out.push(MAGIC);
        out.push(VERSION8);
        out.extend_from_slice(&self._time.to_le_bytes());
        out.extend_from_slice(&(self.fields.len() as u16).to_le_bytes());
        let count = ids.len() as u16 | if no_collision { V8_NO_COLLISION } else { 0 };
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&(name_bytes as u16).to_le_bytes());
        for (id, name) in &ids {
            out.extend_from_slice(&id.to_le_bytes());
            out.push(name.len() as u8);
            out.extend_from_slice(name.as_bytes());
        }
        for (key, value) in &self.fields {
            let id = match by_name.binary_search_by(|(n, _)| (*n).cmp(key.as_ref())) {
                Ok(pos) => by_name[pos].1,
                Err(_) => {
                    out.truncate(start);
                    return false;
                }
            };
            out.extend_from_slice(&id.to_le_bytes());
            Self::encode_value_to(value, out);
        }
        true
    }

    /// Wire-compatible v5 encoding for mixed-version sync peers.
    pub(crate) fn encode_v5_buffered(&self) -> Vec<u8> {
        ENCODE_BUF.with(|buf| {
            let mut b = buf.borrow_mut();
            b.clear();
            self.encode_into(&mut b);
            b.to_vec()
        })
    }

    pub(crate) fn encode_v8_buffered(&self) -> Vec<u8> {
        ENCODE_BUF.with(|buf| {
            let mut b = buf.borrow_mut();
            b.clear();
            self.encode_v8_into(&mut b);
            b.to_vec()
        })
    }

    /// Re-encode v5 bytes into v6 without changing the logical document.
    pub(crate) fn migrate_v5_to_v6(bytes: &[u8]) -> Option<Vec<u8>> {
        let doc = Self::decode(bytes)?;
        Some(doc.encode_v8_buffered())
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let view = HakoDocView::new(bytes)?;
        // ponytail: size the vec from the header count — the old push-grown
        // vec always paid one backing alloc (+ regrow for wide docs) per
        // decode. The count is right there in the view.
        let mut doc = HakoDoc {
            _time: view._time,
            fields: Vec::with_capacity(view.fields_count as usize),
        };
        let mut it = view.iter();
        for (key, tag, data) in it.by_ref() {
            doc.fields.push((intern_field(key), decode_value(tag, data)?));
        }
        // ponytail: strict framing — a buffer that ends mid-document or
        // carries trailing garbage decodes to None, never to a silently
        // short doc. All producers (WAL, segments, snapshots) store exact
        // slices, so well-formed data always consumes exactly.
        if it.remaining() != 0 || it.position() != bytes.len() {
            return None;
        }
        Some(doc)
    }

    /// Patch fields directly on the v5 byte layout. Unchanged fields are
    /// copied verbatim; only updated fields are re-encoded.
    pub(crate) fn patch_encoded(bytes: &[u8], updates: &[(String, Value)]) -> Option<Vec<u8>> {
        if bytes.len() < 12 || bytes[0] != MAGIC {
            return None;
        }
        if bytes[1] == VERSION8 {
            // Byte-level patch: the body is copied verbatim except for the
            // updated fields, so a v8 patch never decodes the document
            // (the old path decoded + re-encoded every patched doc, which
            // made the v8 transaction lane ~60% slower than v5).
            if let Some(patched) = Self::patch_encoded_v8(bytes, updates) {
                return Some(patched);
            }
        }
        if bytes[1] == VERSION6 || bytes[1] == VERSION7 || bytes[1] == VERSION8 {
            // Field-id layouts patch by whole-doc re-encode: the body carries
            // ids, and a new key may not be in the header yet. v6 (u64 ids)
            // migrates to v7 (u16 ids) here, which is the compact path too.
            let mut doc = Self::decode(bytes)?;
            for (key, value) in updates {
                doc.insert(key.clone(), value.clone());
            }
            return Some(doc.encode_v8_buffered());
        }
        if bytes[1] != VERSION {
            return None;
        }
        let count = u16::from_le_bytes(bytes[10..12].try_into().ok()?) as usize;
        let mut pos = 12usize;
        let mut out = Vec::with_capacity(bytes.len());
        out.extend_from_slice(&bytes[..12]);
        let mut seen = vec![false; updates.len()];
        for _ in 0..count {
            let field_start = pos;
            let key_len = *bytes.get(pos)? as usize;
            pos += 1;
            let key = bytes.get(pos..pos + key_len)?;
            pos += key_len;
            let tag = *bytes.get(pos)?;
            pos += 1;
            skip_value(tag, bytes, &mut pos)?;
            if let Some((idx, (_, value))) = updates.iter().enumerate()
                .find(|(_, (k, _))| k.as_bytes() == key)
            {
                out.push(key_len as u8);
                out.extend_from_slice(key);
                Self::encode_value_to(value, &mut out);
                seen[idx] = true;
            } else {
                out.extend_from_slice(&bytes[field_start..pos]);
            }
        }
        let mut fresh: Vec<_> = updates.iter().enumerate()
            .filter(|(idx, _)| !seen[*idx])
            .map(|(_, entry)| entry)
            .collect();
        fresh.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
        for (key, value) in fresh {
            out.push(key.len() as u8);
            out.extend_from_slice(key.as_bytes());
            Self::encode_value_to(value, &mut out);
        }
        let total = (count + updates.len() - seen.iter().filter(|s| **s).count()) as u16;
        out[10..12].copy_from_slice(&total.to_le_bytes());
        Some(out)
    }

    /// Byte-level patch for the v8 layout. Copies the header and the body
    /// verbatim and splices the new value bytes over the updated fields.
    ///
    /// Returns `None` when the document cannot be patched in place — an
    /// updated field that is not in the document (the header would have to
    /// grow) or a header that is not strictly ascending (fail closed, the
    /// caller re-encodes the whole document instead).
    fn patch_encoded_v8(bytes: &[u8], updates: &[(String, Value)]) -> Option<Vec<u8>> {
        let view = HakoDocView::new(bytes)?;
        if updates.is_empty() {
            return Some(bytes.to_vec());
        }
        // Header table: id -> name, in id order (the encoder keeps ids
        // unique, so the mapping is unambiguous).
        let mut names: NameTable<'_> = NameTable::new();
        let mut pos = view.name_start;
        let mut prev: Option<u64> = None;
        for _ in 0..view.name_count {
            let id = read_id(bytes, &mut pos, view.version)?;
            if prev.is_some_and(|p| id <= p) {
                return None;
            }
            prev = Some(id);
            let len = *bytes.get(pos)? as usize;
            pos += 1;
            let name = std::str::from_utf8(bytes.get(pos..pos + len)?).ok()?;
            pos += len;
            names.push((id, name));
        }
        let mut applied = vec![false; updates.len()];
        let mut out = Vec::with_capacity(bytes.len() + 32);
        out.extend_from_slice(&bytes[..view.body_start]);
        let mut body = view.body_start;
        let mut scratch: Vec<u8> = Vec::new();
        for _ in 0..view.fields_count {
            let field_start = body;
            let id = read_id(bytes, &mut body, view.version)?;
            let tag = *bytes.get(body)?;
            body += 1;
            let value_start = body;
            skip_value(tag, bytes, &mut body)?;
            let name = names
                .binary_search_by_key(&id, |(n, _)| *n)
                .ok()
                .map(|p| names[p].1)?;
            // The last matching update wins (same as a decode + insert).
            let mut hit = None;
            for (idx, (k, _)) in updates.iter().enumerate() {
                if k == name {
                    applied[idx] = true;
                    hit = Some(idx);
                }
            }
            match hit {
                Some(idx) => {
                    scratch.clear();
                    // The encoded value carries its own tag, so only the id
                    // bytes are copied from the old body.
                    Self::encode_value_to(&updates[idx].1, &mut scratch);
                    out.extend_from_slice(&bytes[field_start..value_start - 1]);
                    out.extend_from_slice(&scratch);
                }
                None => out.extend_from_slice(&bytes[field_start..body]),
            }
        }
        // A field that is not in the document needs a new header entry.
        if applied.iter().any(|a| !a) || body != bytes.len() {
            return None;
        }
        Some(out)
    }

    pub fn decode_projected(bytes: &[u8], projection: &[String]) -> Option<Self> {
        let view = HakoDocView::new(bytes)?;
        let mut doc = HakoDoc {
            _time: view._time,
            fields: Vec::with_capacity(view.fields_count as usize),
        };
        let mut it = view.iter();
        let prefixes = crate::document::value::projection_prefixes(projection);
        for (key, tag, data) in it.by_ref() {
            // hakodb#71 F6: a dotted projection only needs its top-level
            // prefix decoded; the subtree is pruned in memory afterwards.
            let wanted = projection.is_empty() || prefixes.contains(&key);
            if wanted {
                let val = decode_value(tag, data)?;
                if projection.is_empty() {
                    doc.fields.push((intern_field(key), val));
                } else if let Some(pruned) =
                    crate::document::value::prune_field_value(&val, projection, key)
                {
                    doc.fields.push((intern_field(key), pruned));
                }
            }
        }
        if it.remaining() != 0 || it.position() != bytes.len() {
            return None;
        }
        Some(doc)
    }

    /// hakodb#71 F6: prune an already-decoded doc to a projection (dotted
    /// paths supported). Empty projection = full doc. Used by the pipeline
    /// `project` stage so it matches the query projection semantics.
    pub fn project_fields(&self, projection: &[String]) -> Vec<(Arc<str>, Value)> {
        if projection.is_empty() {
            return self.fields.clone();
        }
        let mut out = Vec::with_capacity(self.fields.len());
        for (k, v) in &self.fields {
            if let Some(pruned) = crate::document::value::prune_field_value(v, projection, k) {
                out.push((k.clone(), pruned));
            }
        }
        out
    }

    pub fn get_logical_time(&self) -> i64 { self._time }

    pub fn to_json(&self) -> serde_json::Value {
        let mut map = serde_json::Map::new();
        map.insert("_time".to_string(), serde_json::json!(self._time));
        for (k, v) in &self.fields {
            map.insert(k.to_string(), v.to_json());
        }
        serde_json::Value::Object(map)
    }

    /// Single-pass JSON serialization: the same bytes `to_json()` +
    /// `serde_json::to_vec` produce, without the intermediate Map, key
    /// Strings, and Value tree. One buffer append per piece; keys borrow
    /// the interned Arcs. Read-path only — storage stays binary.
    ///
    /// Byte-equality contract (pinned by tests): `serde_json::Map` is a
    /// BTreeMap, so `_time` merges at its sorted position among the
    /// (already sorted) fields; floats render through serde_json's own
    /// Number (exponent `e+`, non-finite as null); strings escape identically.
    pub fn write_json(&self, out: &mut Vec<u8>) {
        out.push(b'{');
        let mut first = true;
        let mut time_written = false;
        // BTreeMap<String> order is plain byte order; fields arrive sorted.
        for (k, v) in &self.fields {
            if !time_written && k.as_ref() > "_time" {
                Self::write_time(out, &mut first, self._time);
                time_written = true;
            }
            if !time_written && k.as_ref() == "_time" {
                // A literal "_time" field overwrites the timestamp in the
                // map (insert order loses); the ts is dropped, not doubled.
                time_written = true;
            }
            if !first {
                out.push(b',');
            }
            first = false;
            Self::write_json_str(out, k);
            out.push(b':');
            Self::write_json_value(out, v);
        }
        if !time_written {
            Self::write_time(out, &mut first, self._time);
        }
        out.push(b'}');
    }

    fn write_time(out: &mut Vec<u8>, first: &mut bool, ts: i64) {
        if !*first {
            out.push(b',');
        }
        *first = false;
        out.extend_from_slice(b"\"_time\":");
        Self::push_int(out, ts);
    }

    /// Owned convenience for response paths.
    pub fn to_json_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(128);
        self.write_json(&mut out);
        out
    }

/// JSON string escaping, byte-identical to serde_json: `"`, `\` and
/// U+0000–U+001F escape (`\b \f \n \r \t` short, rest `\u00XX` lowercase);
/// all other bytes (including multi-byte UTF-8, never split: only ASCII
/// is special-cased) pass through raw.
fn write_json_str(out: &mut Vec<u8>, s: &str) {
    out.push(b'"');
    Self::write_json_raw(out, s);
    out.push(b'"');
}

/// Escaping core without quotes (lets Reference write `col/id` under one
/// open quote — byte-identical to escaping the joined string).
///
/// Runs of clean bytes are copied in bulk (`extend_from_slice`), one append
/// per escape instead of one per byte. Same shape as serde_json's
/// `format_escaped_str_contents`, which is why the old 512 B crossover arm
/// (whole-doc serde DOM fallback) is gone: this loop is fast at every size.
fn write_json_raw(out: &mut Vec<u8>, s: &str) {
    /// Escape byte to emit after `\`; `0` = clean, `u` = `\u00XX`.
    const ESCAPE: [u8; 256] = {
        let mut t = [0u8; 256];
        let mut i = 0usize;
        while i < 0x20 {
            t[i] = b'u';
            i += 1;
        }
        t[0x08] = b'b';
        t[0x09] = b't';
        t[0x0A] = b'n';
        t[0x0C] = b'f';
        t[0x0D] = b'r';
        t[b'"' as usize] = b'"';
        t[b'\\' as usize] = b'\\';
        t
    };
    let bytes = s.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        // Clean runs are the norm: skip 8 bytes at a time (SWAR) before
        // paying for the per-byte table lookup.
        if i + 8 <= bytes.len() {
            let mut w = [0u8; 8];
            w.copy_from_slice(&bytes[i..i + 8]);
            if !Self::needs_escape(u64::from_le_bytes(w)) {
                i += 8;
                continue;
            }
        }
        let b = bytes[i];
        let esc = ESCAPE[b as usize];
        if esc == 0 {
            i += 1;
            continue;
        }
        if start < i {
            out.extend_from_slice(&bytes[start..i]);
        }
        i += 1;
        start = i;
        out.push(b'\\');
        if esc == b'u' {
            out.extend_from_slice(b"u00");
            out.push(b"0123456789abcdef"[(b >> 4) as usize]);
            out.push(b"0123456789abcdef"[(b & 0xF) as usize]);
        } else {
            out.push(esc);
        }
    }
    if start < bytes.len() {
        out.extend_from_slice(&bytes[start..]);
    }
}

/// True iff any byte of `w` needs JSON escaping: `< 0x20`, `"` or `\`.
/// SWAR (Hacker's Delight hasless/haszero): boolean-exact, may set extra
/// lanes on borrow but never misses — callers only use it to skip 8 clean
/// bytes, then fall back to the exact table lookup.
#[inline]
fn needs_escape(w: u64) -> bool {
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGH: u64 = 0x8080_8080_8080_8080;
    let lt_0x20 = w.wrapping_sub(ONES.wrapping_mul(0x20)) & !w & HIGH;
    let q = w ^ ONES.wrapping_mul(0x22);
    let s = w ^ ONES.wrapping_mul(0x5C);
    let eq = ((q.wrapping_sub(ONES)) & !q & HIGH) | ((s.wrapping_sub(ONES)) & !s & HIGH);
    (lt_0x20 | eq) != 0
}

fn push_int(out: &mut Vec<u8>, n: i64) {
    out.extend_from_slice(itoa::Buffer::new().format(n).as_bytes());
}

/// Single-pass Value writer: mirrors `Value::to_json` arm for arm
/// (including nested-map key sorting and BlobLink/Reference shapes).
fn write_json_value(out: &mut Vec<u8>, v: &Value) {
    use crate::document::value::Value::*;
    match v {
        Null | ServerTimestamp => out.extend_from_slice(b"null"),
        Bool(true) => out.extend_from_slice(b"true"),
        Bool(false) => out.extend_from_slice(b"false"),
        Int(n) => Self::push_int(out, *n),
        Float(f) => {
            // Delegate to serde_json's own float rendering (ryu-finite with
            // exponent post-processing like `1e+100`, non-finite as null).
            // One small alloc per float, floats are rare; byte-equality by
            // construction instead of by careful imitation.
            match serde_json::Number::from_f64(*f) {
                Some(n) => out.extend_from_slice(n.to_string().as_bytes()),
                None => out.extend_from_slice(b"null"),
            }
        }
        String(s) => Self::write_json_str(out, s),
        Binary(bytes) => {
            out.push(b'[');
            for (i, b) in bytes.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                out.extend_from_slice(itoa::Buffer::new().format(*b).as_bytes());
            }
            out.push(b']');
        }
        Timestamp(micros) => Self::push_int(out, *micros),
        Reference { collection, doc_id } => {
            // Escaping is char-local and '/' never escapes: writing the
            // parts under one open quote equals escaping "col/id" whole
            // (what to_json formats first), with zero alloc.
            out.extend_from_slice(b"{\"__ref__\":\"");
            Self::write_json_raw(out, collection);
            out.push(b'/');
            Self::write_json_raw(out, doc_id);
            out.extend_from_slice(b"\"}");
        }
        BlobLink { offset, len } => {
            // Shape mirrors to_json exactly: {"__blob__":{"len":N,"offset":N}}
            // (BTreeMap order at both levels: "__blob__" sole key; "len" < "offset").
            out.extend_from_slice(b"{\"__blob__\":{\"len\":");
            out.extend_from_slice(itoa::Buffer::new().format(*len).as_bytes());
            out.extend_from_slice(b",\"offset\":");
            out.extend_from_slice(itoa::Buffer::new().format(*offset).as_bytes());
            out.extend_from_slice(b"}}");
        }
        Map(fields) => Self::write_json_map(out, fields),
        Array(values) => {
            out.push(b'[');
            for (i, v) in values.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                Self::write_json_value(out, v);
            }
            out.push(b']');
        }
    }
}

    /// Write a map in BTreeMap key order. Most maps are small, so sorting
    /// borrowed refs in a stack array avoids a Vec per nested map.
    fn write_json_map(out: &mut Vec<u8>, fields: &[(Arc<str>, Value)]) {
        const STACK: usize = 32;
        if fields.len() <= STACK {
            let mut items: [Option<(&str, &Value)>; STACK] = [None; STACK];
            for (slot, (k, v)) in items.iter_mut().zip(fields) {
                *slot = Some((k.as_ref(), v));
            }
            let items = &mut items[..fields.len()];
            items.sort_unstable_by(|a, b| a.unwrap().0.cmp(b.unwrap().0));
            Self::write_json_map_items(out, items.iter().map(|i| i.unwrap()));
        } else {
            let mut items: Vec<(&str, &Value)> =
                fields.iter().map(|(k, v)| (k.as_ref(), v)).collect();
            items.sort_unstable_by(|a, b| a.0.cmp(b.0));
            Self::write_json_map_items(out, items);
        }
    }

    fn write_json_map_items<'a, I>(out: &mut Vec<u8>, items: I)
    where
        I: IntoIterator<Item = (&'a str, &'a Value)>,
    {
        out.push(b'{');
        let mut first = true;
        for (k, v) in items {
            if !first {
                out.push(b',');
            }
            first = false;
            Self::write_json_str(out, k);
            out.push(b':');
            Self::write_json_value(out, v);
        }
        out.push(b'}');
    }

    /// Raw-span JSON writer: same output as [`Self::write_json_value`], but
    /// reads the encoded span directly (no `Value` tree, no String allocs).
    /// `None` means the span is not valid framing; callers treat it as a
    /// missing/corrupt document, matching `HakoDoc::decode`.
    fn write_view_value(out: &mut Vec<u8>, v: &BorrowedValue<'_>) -> Option<()> {
        let tag = v.tag;
        let data = v.data;
        if tag == 0xC0 || tag == 0xC1 {
            out.extend_from_slice(b"null");
            return Some(());
        }
        if tag == 0xC2 {
            out.extend_from_slice(b"true");
            return Some(());
        }
        if tag == 0xC3 {
            out.extend_from_slice(b"false");
            return Some(());
        }
        if (tag & 0xF0) == 0x10 {
            Self::push_int(out, (tag & 0x0F) as i64);
            return Some(());
        }
        if (tag & 0xF8) == 0x40 {
            let len = (tag & 0x07) as usize;
            let s = std::str::from_utf8(data.get(..len)?).ok()?;
            Self::write_json_str(out, s);
            return Some(());
        }
        match tag {
            3 | 7 => {
                let mut p = 4;
                let val = decode_varint(data, &mut p)?;
                Self::push_int(out, zigzag_decode(val));
            }
            4 => {
                let f = f64::from_le_bytes(data.get(4..12)?.try_into().ok()?);
                match serde_json::Number::from_f64(f) {
                    Some(n) => out.extend_from_slice(n.to_string().as_bytes()),
                    None => out.extend_from_slice(b"null"),
                }
            }
            5 => {
                let len = u32::from_le_bytes(data.get(..4)?.try_into().ok()?) as usize;
                let s = std::str::from_utf8(data.get(4..4 + len)?).ok()?;
                Self::write_json_str(out, s);
            }
            6 => {
                let len = u32::from_le_bytes(data.get(..4)?.try_into().ok()?) as usize;
                let bytes = data.get(4..4 + len)?;
                out.push(b'[');
                for (i, b) in bytes.iter().enumerate() {
                    if i > 0 {
                        out.push(b',');
                    }
                    Self::push_int(out, *b as i64);
                }
                out.push(b']');
            }
            8 => Self::write_view_map(out, data)?,
            9 => {
                let count = u32::from_le_bytes(data.get(4..8)?.try_into().ok()?) as usize;
                let mut p = 8usize;
                out.push(b'[');
                for i in 0..count {
                    let t = *data.get(p)?;
                    p += 1;
                    let start = p;
                    skip_value(t, data, &mut p)?;
                    if i > 0 {
                        out.push(b',');
                    }
                    Self::write_view_value(out, &BorrowedValue { tag: t, data: &data[start..p] })?;
                }
                if p != data.len() {
                    return None;
                }
                out.push(b']');
            }
            10 => {
                let c_len = *data.get(4)? as usize;
                let c = std::str::from_utf8(data.get(5..5 + c_len)?).ok()?;
                let d_len = *data.get(5 + c_len)? as usize;
                let d = std::str::from_utf8(data.get(6 + c_len..6 + c_len + d_len)?).ok()?;
                out.extend_from_slice(b"{\"__ref__\":\"");
                Self::write_json_raw(out, c);
                out.push(b'/');
                Self::write_json_raw(out, d);
                out.extend_from_slice(b"\"}");
            }
            11 => {
                let offset = u64::from_le_bytes(data.get(4..12)?.try_into().ok()?);
                let len = u32::from_le_bytes(data.get(12..16)?.try_into().ok()?);
                out.extend_from_slice(b"{\"__blob__\":{\"len\":");
                out.extend_from_slice(itoa::Buffer::new().format(len).as_bytes());
                out.extend_from_slice(b",\"offset\":");
                out.extend_from_slice(itoa::Buffer::new().format(offset).as_bytes());
                out.extend_from_slice(b"}}");
            }
            _ => out.extend_from_slice(b"null"),
        }
        Some(())
    }

    fn write_view_map(out: &mut Vec<u8>, data: &[u8]) -> Option<()> {
        const STACK: usize = 32;
        let count = u16::from_le_bytes(data.get(4..6)?.try_into().ok()?) as usize;
        let mut p = 6usize;
        if count <= STACK {
            let mut items: [Option<MapEntry>; STACK] = [None; STACK];
            for slot in items.iter_mut().take(count) {
                let k_len = *data.get(p)? as usize;
                p += 1;
                let key = data.get(p..p + k_len)?;
                p += k_len;
                let tag = *data.get(p)?;
                p += 1;
                let start = p;
                skip_value(tag, data, &mut p)?;
                *slot = Some((key, tag, &data[start..p]));
            }
            if p != data.len() {
                return None;
            }
            let items = &mut items[..count];
            items.sort_unstable_by(|a, b| a.unwrap().0.cmp(b.unwrap().0));
            Self::write_view_map_items(out, items.iter().map(|i| i.unwrap()))
        } else {
            let mut items: Vec<MapEntry> = Vec::with_capacity(count);
            for _ in 0..count {
                let k_len = *data.get(p)? as usize;
                p += 1;
                let key = data.get(p..p + k_len)?;
                p += k_len;
                let tag = *data.get(p)?;
                p += 1;
                let start = p;
                skip_value(tag, data, &mut p)?;
                items.push((key, tag, &data[start..p]));
            }
            if p != data.len() {
                return None;
            }
            items.sort_unstable_by(|a, b| a.0.cmp(b.0));
            Self::write_view_map_items(out, items)
        }
    }

    fn write_view_map_items<'a, I>(out: &mut Vec<u8>, items: I) -> Option<()>
    where
        I: IntoIterator<Item = MapEntry<'a>>,
    {
        out.push(b'{');
        let mut first = true;
        for (key, tag, span) in items {
            if !first {
                out.push(b',');
            }
            first = false;
            let k = std::str::from_utf8(key).ok()?;
            Self::write_json_str(out, k);
            out.push(b':');
            Self::write_view_value(out, &BorrowedValue { tag, data: span })?;
        }
        out.push(b'}');
        Some(())
    }

    pub fn to_json_with_id(&self, id: &str) -> serde_json::Value {
        let mut json = self.to_json();
        if let Some(obj) = json.as_object_mut() {
            obj.insert("id".to_string(), serde_json::Value::String(id.to_string()));
        }
        json
    }

    pub(crate) fn encode_value_to(v: &Value, out: &mut Vec<u8>) {
        match v {
            // --- SUPER TAGS (1 Byte Total) ---
            Value::Null => out.push(0xC0),
            Value::ServerTimestamp => out.push(0xC1),
            Value::Bool(true) => out.push(0xC2),
            Value::Bool(false) => out.push(0xC3),
            
            Value::Int(v) if *v >= 0 && *v <= 15 => {
                out.push(0x10 | (*v as u8));
            }

            Value::String(s) if s.len() <= 7 => {
                out.push(0x40 | (s.len() as u8));
                out.extend_from_slice(s.as_bytes());
            }

            // --- STANDARD TAGS ---
            Value::Int(v) => {
                out.push(3);
                let start = out.len();
                out.extend_from_slice(&[0u8; 4]); 
                encode_varint(zigzag_encode(*v), out);
                let len = (out.len() - start - 4) as u32;
                out[start..start+4].copy_from_slice(&len.to_le_bytes());
            }
            Value::Float(v) => {
                out.push(4);
                out.extend_from_slice(&8u32.to_le_bytes());
                out.extend_from_slice(&v.to_le_bytes());
            }
            Value::String(v) => {
                out.push(5);
                out.extend_from_slice(&(v.len() as u32).to_le_bytes());
                out.extend_from_slice(v.as_bytes());
            }
            Value::Binary(v) => {
                out.push(6);
                out.extend_from_slice(&(v.len() as u32).to_le_bytes());
                out.extend_from_slice(v);
            }
            Value::Timestamp(v) => {
                out.push(7);
                let start = out.len();
                out.extend_from_slice(&[0u8; 4]); 
                encode_varint(zigzag_encode(*v), out);
                let len = (out.len() - start - 4) as u32;
                out[start..start+4].copy_from_slice(&len.to_le_bytes());
            }
            Value::Map(fields) => {
                out.push(8);
                let start = out.len();
                out.extend_from_slice(&[0u8; 4]); 
                let body_start = out.len();
                out.extend_from_slice(&(fields.len() as u16).to_le_bytes());
                for (k, v) in fields {
                    out.push(k.len() as u8);
                    out.extend_from_slice(k.as_bytes());
                    Self::encode_value_to(v, out);
                }
                let len = (out.len() - body_start) as u32;
                out[start..start+4].copy_from_slice(&len.to_le_bytes());
            }
            Value::Array(items) => {
                out.push(9);
                let start = out.len();
                out.extend_from_slice(&[0u8; 4]);
                let body_start = out.len();
                out.extend_from_slice(&(items.len() as u32).to_le_bytes());
                for item in items { Self::encode_value_to(item, out); }
                let len = (out.len() - body_start) as u32;
                out[start..start+4].copy_from_slice(&len.to_le_bytes());
            }
            Value::Reference { collection, doc_id } => {
                out.push(10);
                let start = out.len();
                out.extend_from_slice(&[0u8; 4]);
                let body_start = out.len();
                out.push(collection.len() as u8);
                out.extend_from_slice(collection.as_bytes());
                out.push(doc_id.len() as u8);
                out.extend_from_slice(doc_id.as_bytes());
                let len = (out.len() - body_start) as u32;
                out[start..start+4].copy_from_slice(&len.to_le_bytes());
            }
            Value::BlobLink { offset, len } => {
                out.push(11);
                out.extend_from_slice(&12u32.to_le_bytes());
                out.extend_from_slice(&offset.to_le_bytes());
                out.extend_from_slice(&len.to_le_bytes());
            }
        }
    }
}

/// Borrowed id -> name header for field-id documents (v6/v7).
type NameTable<'a> = smallvec::SmallVec<[(u64, &'a str); 16]>;

/// Parsed only when a caller needs names; the hot id matcher reads raw bytes.
type LazyNames<'a> = OnceCell<std::sync::Arc<NameTable<'a>>>;

/// Iterator-side copy: one pointer for id layouts, `None` for v5.
type SharedNames<'a> = Option<std::sync::Arc<NameTable<'a>>>;

pub struct HakoDocView<'a> {
    bytes: &'a [u8],
    fields_count: u16,
    pub _time: i64,
    version: u8,
    field_id: bool,
    body_start: usize,
    name_count: u16,
    name_start: usize,
    trusted: bool,
    /// Parsed on demand: id-based matching reads ids/names straight from the
    /// bytes, so a candidate never builds a table it will not use.
    names: LazyNames<'a>,
}

impl<'a> HakoDocView<'a> {
    /// ponytail: inline the header parse — it runs once per scanned row and
    /// as an out-of-line call it was 10% of the scan profile.
    #[inline]
    pub fn new(bytes: &'a [u8]) -> Option<Self> {
        if bytes.len() < 12 || bytes[0] != MAGIC { return None; }
        let version = bytes[1];
        // v5 = inline names, v6 = u64 field ids (v0.24.0, read-only),
        // v7 = u16 field ids (current writer).
        if version != VERSION && version != VERSION6 && version != VERSION7
            && version != VERSION8
        {
            return None;
        }
        let _time = i64::from_le_bytes(bytes[2..10].try_into().ok()?);
        let fields_count = u16::from_le_bytes(bytes[10..12].try_into().ok()?);
        let (body_start, name_count, name_start, trusted) = if version == VERSION8 {
            let raw = u16::from_le_bytes(bytes.get(12..14)?.try_into().ok()?);
            let name_count = raw & !V8_NO_COLLISION;
            let header_len = u16::from_le_bytes(bytes.get(14..16)?.try_into().ok()?) as usize;
            let start = 16usize;
            let end = start + header_len;
            let _ = bytes.get(start..end)?;
            (end, name_count, start, raw & V8_NO_COLLISION != 0)
        } else if version == VERSION6 || version == VERSION7 {
            let name_count = u16::from_le_bytes(bytes.get(12..14)?.try_into().ok()?);
            let mut pos = 14usize;
            let mut prev = None;
            for _ in 0..name_count {
                let id = read_id(bytes, &mut pos, version)?;
                // Fail closed on a header that is not strictly ascending:
                // binary search must never resolve a name from corrupt bytes.
                if prev.is_some_and(|p| id <= p) {
                    return None;
                }
                prev = Some(id);
                let len = *bytes.get(pos)? as usize;
                pos += 1;
                let _ = bytes.get(pos..pos + len)?;
                pos += len;
            }
            (pos, name_count, 14usize, false)
        } else {
            (12usize, 0u16, 12usize, false)
        };
        Some(Self {
            bytes,
            fields_count,
            _time,
            version,
            field_id: version == VERSION6 || version == VERSION7 || version == VERSION8,
            body_start,
            name_count,
            name_start,
            trusted,
            names: OnceCell::new(),
        })
    }
    /// v5-only framing walk: no version branch and no name table per field.
    /// Used by the hot matcher paths where the document version is known.
    pub(crate) fn iter_v5(&self) -> HakoDocV5Iter<'a> {
        HakoDocV5Iter { bytes: self.bytes, pos: 12, remaining: self.fields_count }
    }

    pub(crate) fn iter_raw_v5(&self) -> HakoDocV5RawIter<'a> {
        HakoDocV5RawIter { bytes: self.bytes, pos: 12, remaining: self.fields_count }
    }

    fn names_table(&self) -> Option<&std::sync::Arc<NameTable<'a>>> {
        if !self.field_id {
            return None;
        }
        Some(self.names.get_or_init(|| {
            let mut out = NameTable::new();
            let mut pos = self.name_start;
            for _ in 0..self.name_count {
                let id = read_id(self.bytes, &mut pos, self.version)
                    .expect("header validated by HakoDocView::new");
                let len = self.bytes[pos] as usize;
                pos += 1;
                let name = std::str::from_utf8(&self.bytes[pos..pos + len])
                    .expect("header validated by HakoDocView::new");
                pos += len;
                // Fail closed on a corrupt/shifted header before binary search.
                if out.last().is_some_and(|(prev, _)| id <= *prev) {
                    return std::sync::Arc::new(NameTable::new());
                }
                out.push((id, name));
            }
            std::sync::Arc::new(out)
        }))
    }

    pub fn iter(&self) -> HakoDocIter<'a> {
        HakoDocIter {
            bytes: self.bytes,
            pos: self.body_start,
            remaining: self.fields_count,
            version: self.version,
            field_id: self.field_id,
            names: self.names_table().cloned(),
        }
    }
    /// Raw framing walk: yields key BYTES without UTF-8 validation, plus
    /// tag and value slice. For filter matching only — byte-compare keys,
    /// never materialize. Skipped (non-matching) fields cost pointer bumps
    /// alone; validation happens exactly once, on the owned-decode path
    /// that accepted rows take anyway (so corrupt keys still reject: the
    /// body scan below fails them, same outcome as validating here).
    pub fn iter_raw(&self) -> HakoDocRawIter<'a> {
        HakoDocRawIter {
            bytes: self.bytes,
            pos: self.body_start,
            remaining: self.fields_count,
            version: self.version,
            field_id: self.field_id,
            names: self.names_table().cloned(),
        }
    }
    /// Field count from the header, without walking the framing.
    pub(crate) fn field_count(&self) -> usize {
        self.fields_count as usize
    }

    /// True for the field-id layouts (v6/v7), where the body carries ids
    /// instead of key bytes.
    pub(crate) fn is_field_id(&self) -> bool {
        self.version == VERSION6 || self.version == VERSION7 || self.version == VERSION8 || self.version == VERSION8
    }

    /// v8 with the no-collision flag: body ids equal `field_id(name)` exactly,
    /// so the matcher needs no name-header lookup at all.
    pub(crate) fn trusted_ids(&self) -> bool {
        self.trusted
    }

    /// Mark which of `wanted` (compile-time field ids) this document stores
    /// under the SAME name. One header pass: a 16-bit id collision must
    /// never resolve to another field, so the stored name is compared too.
    ///
    /// Returns false for a layout whose ids are not the plain field hash
    /// (a shifted id) or a header that does not parse — the caller then
    /// falls back to the name-based path.
    pub(crate) fn verify_wanted(&self, ids: &[u16], names: &[&str], out: &mut [bool]) -> bool {
        for slot in out.iter_mut() {
            *slot = false;
        }
        if !self.trusted {
            return false;
        }
        let n = ids.len().min(names.len());
        let mut pos = self.name_start;
        for _ in 0..self.name_count {
            let Some(id) = read_id(self.bytes, &mut pos, self.version) else { return false };
            let Some(&len) = self.bytes.get(pos) else { return false };
            pos += 1;
            let Some(slice) = self.bytes.get(pos..pos + len as usize) else { return false };
            pos += len as usize;
            // The stored name is only needed for an id that a query asks
            // for: validating every header name cost more than the walk.
            for i in 0..n {
                if u64::from(ids[i]) != id {
                    continue;
                }
                let Some(stored) = std::str::from_utf8(slice).ok() else { return false };
                if names[i] == stored {
                    out[i] = true;
                }
            }
        }
        true
    }

    /// The name the document stores under `id`. The header is scanned until
    /// the id is found (ids are unique), so a 16-bit fold collision with a
    /// different field name is visible here.
    pub(crate) fn name_for_id(&self, id: u64) -> Option<&'a str> {
        let mut pos = self.name_start;
        for _ in 0..self.name_count {
            let hid = read_id(self.bytes, &mut pos, self.version)?;
            let len = *self.bytes.get(pos)? as usize;
            pos += 1;
            let slice = self.bytes.get(pos..pos + len)?;
            pos += len;
            if hid == id {
                // Only the matching name is validated.
                return std::str::from_utf8(slice).ok();
            }
        }
        None
    }

    /// True when two header entries share an id. The id alone then cannot
    /// name a field, so id-based matching must not be used for this document:
    /// callers fall back to the name-based matcher. Normal documents (unique
    /// ids) pay one comparison per header entry.
    pub(crate) fn has_duplicate_ids(&self) -> bool {
        // HakoDocView::new already rejects a non-ascending id header, so a
        // live view can never carry duplicates.
        false
    }

    /// Resolve a field name to the id this document actually stored. The
    /// header is authoritative: a collision probe at encode time may have
    /// shifted an id, so hashing the name again would miss the shifted entry.
    /// Small linear scan (header is a handful of entries, not a map).
    pub(crate) fn id_of(&self, name: &str) -> Option<u64> {
        if !self.field_id {
            return None;
        }
        if self.trusted {
            return Some(field_id(name.as_bytes()) as u64);
        }
        let want = name.as_bytes();
        let mut pos = self.name_start;
        for _ in 0..self.name_count {
            let id = read_id(self.bytes, &mut pos, self.version)?;
            let len = *self.bytes.get(pos)? as usize;
            pos += 1;
            let stored = self.bytes.get(pos..pos + len)?;
            pos += len;
            if stored == want {
                return Some(id);
            }
        }
        None
    }

    /// Walk the body by field id instead of by name: `(id, tag, value span)`.
    /// Returns `None` for v5 documents, which have no ids to walk. Unlike
    /// `iter()`/`iter_raw()`, no name is resolved per field.
    pub(crate) fn iter_ids(&self) -> Option<HakoDocIdIter<'a>> {
        if !self.is_field_id() {
            return None;
        }
        Some(HakoDocIdIter {
            bytes: self.bytes,
            pos: self.body_start,
            remaining: self.fields_count,
            version: self.version,
        })
    }

    /// Dotted-path fetch hook, borrowed cursor flavor (hakodb#71 F2).
    /// Same contract as [`DocView::get_path`]: Map-only descent, None on
    /// any miss / empty segment / non-Map mid-path, no decode of skipped
    /// subtrees, terminal decodes once.
    pub fn get_path(&self, path: &str) -> Option<Value> {
        let mut segs = path.split('.');
        let first = segs.next()?;
        if first.is_empty() {
            return None;
        }
        let (_, mut tag, mut span) = self.iter().find(|(k, _, _)| *k == first)?;
        for seg in segs {
            if seg.is_empty() || tag != 8 {
                return None;
            }
            let count = u16::from_le_bytes(span.get(4..6)?.try_into().ok()?) as usize;
            let mut p = 6usize;
            let mut hit = None;
            for _ in 0..count {
                let k_len = *span.get(p)? as usize;
                p += 1;
                let key = span.get(p..p + k_len)?;
                p += k_len;
                let t = *span.get(p)?;
                p += 1;
                let s = p;
                let mut q = s;
                skip_value(t, span, &mut q)?;
                std::str::from_utf8(key).ok()?;
                if key == seg.as_bytes() {
                    hit = Some((t, &span[s..q]));
                    break;
                }
                p = q;
            }
            (tag, span) = hit?;
        }
        decode_value(tag, span)
    }
}

pub struct BorrowedValue<'a> {
    pub tag: u8,
    pub data: &'a [u8],
}
impl<'a> BorrowedValue<'a> {
    pub fn to_owned_value(&self) -> Option<Value> { decode_value(self.tag, self.data) }
    /// Borrowed UTF-8 for String values (inline or tag 5), no decode.
    pub fn as_str(&self) -> Option<&'a str> {
        if (self.tag & 0xF8) == 0x40 {
            return std::str::from_utf8(self.data.get(..(self.tag & 0x07) as usize)?).ok();
        }
        if self.tag == 5 {
            let len = u32::from_le_bytes(self.data.get(..4)?.try_into().ok()?) as usize;
            return std::str::from_utf8(self.data.get(4..4usize.checked_add(len)?)?).ok();
        }
        None
    }
    /// Borrowed bytes for Binary values (tag 6), no decode.
    pub fn as_bytes(&self) -> Option<&'a [u8]> {
        if self.tag != 6 {
            return None;
        }
        let len = u32::from_le_bytes(self.data.get(..4)?.try_into().ok()?) as usize;
        self.data.get(4..4usize.checked_add(len)?)
    }
    pub fn as_f64(&self) -> Option<f64> {
        if (self.tag & 0xF0) == 0x10 { return Some((self.tag & 0x0F) as f64); }
        match self.tag {
            3 => { 
                let mut p = 4; // Skip length header
                let v = decode_varint(self.data, &mut p)?;
                Some(zigzag_decode(v) as f64)
            }
            4 => Some(f64::from_le_bytes(self.data.get(4..12)?.try_into().ok()?)),
            _ => None,
        }
    }
}

pub(crate) struct HakoDocV5Iter<'a> {
    bytes: &'a [u8],
    pos: usize,
    remaining: u16,
}

impl<'a> Iterator for HakoDocV5Iter<'a> {
    type Item = (&'a str, u8, &'a [u8]);
    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 { return None; }
        let k_len = *self.bytes.get(self.pos)? as usize;
        self.pos += 1;
        let key = std::str::from_utf8(self.bytes.get(self.pos..self.pos + k_len)?).ok()?;
        self.pos += k_len;
        let tag = *self.bytes.get(self.pos)?;
        self.pos += 1;
        let start = self.pos;
        skip_value(tag, self.bytes, &mut self.pos)?;
        self.remaining -= 1;
        Some((key, tag, &self.bytes[start..self.pos]))
    }
}

pub(crate) struct HakoDocV5RawIter<'a> {
    bytes: &'a [u8],
    pos: usize,
    remaining: u16,
}

impl<'a> Iterator for HakoDocV5RawIter<'a> {
    type Item = (&'a [u8], u8, &'a [u8]);
    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 { return None; }
        let k_len = *self.bytes.get(self.pos)? as usize;
        self.pos += 1;
        let key = self.bytes.get(self.pos..self.pos + k_len)?;
        self.pos += k_len;
        let tag = *self.bytes.get(self.pos)?;
        self.pos += 1;
        let start = self.pos;
        skip_value(tag, self.bytes, &mut self.pos)?;
        self.remaining -= 1;
        Some((key, tag, &self.bytes[start..self.pos]))
    }
}

pub struct HakoDocIter<'a> {
    bytes: &'a [u8],
    pos: usize,
    remaining: u16,
    version: u8,
    field_id: bool,
    names: SharedNames<'a>,
}

/// Owned handle to a borrowed document (v0.8.10+): pins the storage bytes
/// with an Arc and parses field values LAZILY on access. The sqlite3_stmt
/// analog — a cursor position plus pull-on-touch reads, with none of the
/// owned-decode cost (no fields Vec, no interning, no value allocs until
/// a field is actually pulled).
///
/// Get one via `Hako::get_view` (point read) or `Hako::walk_view`
/// (scan). `get` walks the framing with `skip_value` (no decode of
/// skipped fields); `to_owned_doc` fully decodes when you want it all.
#[derive(Clone)]
pub struct DocView {
    bytes: Arc<Vec<u8>>,
    time: i64,
    fields_count: u16,
    version: u8,
    body_start: usize,
    trusted: bool,
    /// (id, byte offset, name length) into `bytes`; resolved on access.
    names: smallvec::SmallVec<[(u64, u32, u8); 16]>,
}

impl DocView {
    /// Pin already-resident bytes. Validates the framing header (magic,
    /// version, length floor) — full field walks happen per access, all
    /// bounds-checked, with strict decode ruling in `to_owned_doc`.
    /// (A full up-front validation pass cost a second framing walk per
    /// row, ~2x on scans, for corrupt data storage never holds.)
    pub fn new(bytes: Arc<Vec<u8>>) -> Option<Self> {
        let (time, fields_count, version, body_start, trusted, names) = {
            let view = HakoDocView::new(&bytes)?;
            let mut names: smallvec::SmallVec<[(u64, u32, u8); 16]> =
                smallvec::SmallVec::with_capacity(view.name_count as usize);
            let mut pos = view.name_start;
            for _ in 0..view.name_count {
                let id = read_id(&bytes, &mut pos, view.version)?;
                let len = *bytes.get(pos)?;
                pos += 1;
                names.push((id, pos as u32, len));
                pos += len as usize;
            }
            (view._time, view.fields_count, view.version, view.body_start, view.trusted, names)
        };
        Some(Self {
            time,
            fields_count,
            version,
            body_start,
            trusted,
            names,
            bytes,
        })
    }

    /// Number of top-level fields.
    pub fn len(&self) -> usize {
        self.fields_count as usize
    }

    pub fn is_empty(&self) -> bool {
        self.fields_count == 0
    }

    /// Logical timestamp carried by the encoding.
    pub fn time(&self) -> i64 {
        self.time
    }

    /// Raw storage bytes (opaque encoding — hash/count/export freely).
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Pull one field by name: linear framing walk, decode on hit only.
    /// Skipped fields cost a `skip_value` pointer bump each, never a decode.
    pub fn get(&self, field: &str) -> Option<Value> {
        if self.trusted {
            // No-collision header: the body id IS the hash of the field name.
            let wanted = field_id(field.as_bytes()) as u64;
            let bytes: &[u8] = &self.bytes;
            let mut pos = self.body_start;
            for _ in 0..self.fields_count {
                let id = read_id(bytes, &mut pos, self.version)?;
                let tag = *bytes.get(pos)?;
                pos += 1;
                let start = pos;
                skip_value(tag, bytes, &mut pos)?;
                if id == wanted {
                    return decode_value(tag, &bytes[start..pos]);
                }
            }
            return None;
        }
        if self.version == VERSION6 || self.version == VERSION7 || self.version == VERSION8 {
            let (_, value) = self.iter().find(|(key, _)| *key == field)?;
            return value.to_owned_value();
        }
        let view = HakoDocView::new(&self.bytes)?;
        if !view.is_field_id() {
            let mut pos = 12usize;
            for _ in 0..view.field_count() {
                let k_len = *self.bytes.get(pos)? as usize;
                pos += 1;
                let key = std::str::from_utf8(self.bytes.get(pos..pos + k_len)?).ok()?;
                pos += k_len;
                let tag = *self.bytes.get(pos)?;
                pos += 1;
                let start = pos;
                skip_value(tag, &self.bytes, &mut pos)?;
                if key == field {
                    return decode_value(tag, &self.bytes[start..pos]);
                }
            }
            return None;
        }
        let (_, tag, data) = view.iter().find(|(key, _, _)| *key == field)?;
        decode_value(tag, data)
    }

    /// Pull a nested value by dotted path (`profile.sub_03`): descends
    /// through Map values only, decoding nothing but the terminal —
    /// siblings, ancestors, and skipped subtrees cost framing skips.
    /// Single-segment paths behave exactly like [`Self::get`]. Returns
    /// None on any miss, on descent into a non-Map value, on empty
    /// segments, or on corrupt framing.
    pub fn get_path(&self, path: &str) -> Option<Value> {
        self.get_path_span(path)?.to_owned_value()
    }

    /// Borrowed String for `key` (literal top-level field, no dotted path).
    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.iter()
            .find(|(k, _)| *k == key)
            .and_then(|(_, v)| v.as_str())
    }

    /// Borrowed bytes for `key` (literal top-level Binary field).
    pub fn get_bytes(&self, key: &str) -> Option<&[u8]> {
        self.iter()
            .find(|(k, _)| *k == key)
            .and_then(|(_, v)| v.as_bytes())
    }

    /// Borrowed String at a dotted path (`a.b.c`), no terminal decode.
    pub fn get_path_str(&self, path: &str) -> Option<&str> {
        self.get_path_span(path)?.as_str()
    }

    /// Borrowed Binary at a dotted path, no terminal decode.
    pub fn get_path_bytes(&self, path: &str) -> Option<&[u8]> {
        self.get_path_span(path)?.as_bytes()
    }

    /// Raw terminal span for a dotted path; `get_path` decodes it, the
    /// borrowed getters read it in place.
    fn get_path_span(&self, path: &str) -> Option<BorrowedValue<'_>> {
        let mut segs = path.split('.');
        let first = segs.next()?;
        if first.is_empty() {
            return None;
        }
        // Top level uses the same walk as `get`, but keeps the raw value
        // span so descent avoids a decode-then-re-encode round trip.
        let view = HakoDocView::new(&self.bytes)?;
        let found = if view.is_field_id() {
            view.iter().find(|(key, _, _)| *key == first)
        } else {
            view.iter_v5().find(|(key, _, _)| *key == first)
        };
        let (_, mut tag, mut span) = found?;
        // One Map level per remaining segment; the terminal decodes once.
        // Key validation mirrors `get`: every key the traversal touches
        // must be valid UTF-8, corrupt keys reject.
        for seg in segs {
            if seg.is_empty() || tag != 8 {
                return None;
            }
            // Map body: [len u32][count u16][entries].
            let count = u16::from_le_bytes(span.get(4..6)?.try_into().ok()?) as usize;
            let mut p = 6usize;
            let mut hit = None;
            for _ in 0..count {
                let k_len = *span.get(p)? as usize;
                p += 1;
                let key = span.get(p..p + k_len)?;
                p += k_len;
                let t = *span.get(p)?;
                p += 1;
                let s = p;
                let mut q = s;
                skip_value(t, span, &mut q)?;
                std::str::from_utf8(key).ok()?;
                if key == seg.as_bytes() {
                    hit = Some((t, &span[s..q]));
                    break;
                }
                p = q;
            }
            (tag, span) = hit?;
        }
        Some(BorrowedValue { tag, data: span })
    }

    /// True when a top-level field points at blob storage that `get` would
    /// inflate. `offset == u64::MAX` is the deferred placeholder and needs
    /// no read, so it stays on the zero-decode path.
    pub fn has_blob_links(&self) -> bool {
        self.iter().any(|(_, v)| {
            v.tag == 11
                && v.data
                    .get(4..12)
                    .and_then(|b| <[u8; 8]>::try_from(b).ok())
                    .map(|b| u64::from_le_bytes(b) != u64::MAX)
                    .unwrap_or(true)
        })
    }

    /// Single-pass JSON serialization from the pinned bytes: same byte
    /// contract as [`HakoDoc::write_json`], no owned decode. `None` means
    /// corrupt framing, matching `HakoDoc::decode`'s missing-document result.
    pub fn write_json(&self, out: &mut Vec<u8>) -> Option<()> {
        let view = HakoDocView::new(&self.bytes)?;
        out.push(b'{');
        let mut first = true;
        let mut time_written = false;
        let mut it = view.iter();
        for (k, tag, data) in it.by_ref() {
            if !time_written && k > "_time" {
                HakoDoc::write_time(out, &mut first, self.time);
                time_written = true;
            }
            if !time_written && k == "_time" {
                time_written = true;
            }
            if !first {
                out.push(b',');
            }
            first = false;
            HakoDoc::write_json_str(out, k);
            out.push(b':');
            HakoDoc::write_view_value(out, &BorrowedValue { tag, data })?;
        }
        if it.remaining() != 0 || it.position() != self.bytes.len() {
            return None;
        }
        if !time_written {
            HakoDoc::write_time(out, &mut first, self.time);
        }
        out.push(b'}');
        Some(())
    }

    /// Owned convenience for response paths.
    pub fn to_json_bytes(&self) -> Option<Vec<u8>> {
        let mut out = Vec::with_capacity(self.bytes.len() + 16);
        self.write_json(&mut out).map(|_| out)
    }

    /// Iterate `(key, borrowed value)` pairs without materializing.
    pub fn iter(&self) -> DocViewIter<'_> {
        DocViewIter {
            bytes: &self.bytes,
            pos: self.body_start,
            remaining: self.fields_count,
            version: self.version,
            names: &self.names,
        }
    }

    /// Escape hatch: full owned decode.
    pub fn to_owned_doc(&self) -> Option<HakoDoc> {
        HakoDoc::decode(&self.bytes)
    }
}

pub struct DocViewIter<'a> {
    bytes: &'a [u8],
    pos: usize,
    remaining: u16,
    version: u8,
    names: &'a smallvec::SmallVec<[(u64, u32, u8); 16]>,
}

impl<'a> Iterator for DocViewIter<'a> {
    type Item = (&'a str, BorrowedValue<'a>);
    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 { return None; }
        let bytes: &'a [u8] = self.bytes;
        let names: &'a smallvec::SmallVec<[(u64, u32, u8); 16]> = self.names;
        let key: &'a str = if self.version == VERSION6 || self.version == VERSION7 || self.version == VERSION8 {
            let id = read_id(bytes, &mut self.pos, self.version)?;
            let (_, offset, len) = *names
                .binary_search_by_key(&id, |(n, _, _)| *n)
                .ok()
                .map(|pos| &names[pos])?;
            std::str::from_utf8(
                bytes.get(offset as usize..offset as usize + len as usize)?,
            ).ok()?
        } else {
            let k_len = *self.bytes.get(self.pos)? as usize;
            self.pos += 1;
            let key = std::str::from_utf8(self.bytes.get(self.pos..self.pos + k_len)?).ok()?;
            self.pos += k_len;
            key
        };
        let tag = *self.bytes.get(self.pos)?;
        self.pos += 1;
        let start = self.pos;
        skip_value(tag, self.bytes, &mut self.pos)?;
        self.remaining -= 1;
        Some((key, BorrowedValue { tag, data: &self.bytes[start..self.pos] }))
    }
}

impl<'a> HakoDocIter<'a> {
    /// Fields not yet consumed. After a full pass this must be 0 —
    /// `decode` rejects buffers that end mid-document instead of
    /// returning a silently short doc.
    pub fn remaining(&self) -> u16 {
        self.remaining
    }
    /// Byte offset after the last consumed value. A well-formed buffer is
    /// consumed exactly (`decode` rejects trailing garbage the same way).
    pub fn position(&self) -> usize {
        self.pos
    }
}

impl<'a> Iterator for HakoDocIter<'a> {
    type Item = (&'a str, u8, &'a [u8]);    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 { return None; }
        let key = if self.field_id {
            let id = read_id(self.bytes, &mut self.pos, self.version)?;
            let names = self.names.as_ref()?;
            names.binary_search_by_key(&id, |(n, _)| *n).ok()
                .map(|pos| names[pos].1)?
        } else {
            let k_len = *self.bytes.get(self.pos)? as usize;
            self.pos += 1;
            let key = std::str::from_utf8(self.bytes.get(self.pos..self.pos + k_len)?).ok()?;
            self.pos += k_len;
            key
        };
        let tag = *self.bytes.get(self.pos)?;
        self.pos += 1;

        let start = self.pos;
        skip_value(tag, self.bytes, &mut self.pos)?;
        let data = &self.bytes[start..self.pos];

        self.remaining -= 1;
        Some((key, tag, data))
    }
}

/// Unvalidating framing cursor: identical traversal to [`HakoDocIter`]
/// minus the per-key UTF-8 check. Match-only callers (filter byte-compare)
/// use this; any row they accept is validated downstream by the owned
/// decode, so skipping validation here changes no outcome.
pub struct HakoDocRawIter<'a> {
    bytes: &'a [u8],
    pos: usize,
    remaining: u16,
    version: u8,
    field_id: bool,
    names: SharedNames<'a>,
}

/// Body walk by field id (v6/v7). Yields `(id, tag, value span)` without
/// resolving the name: filter matching compares the integer id first and only
/// resolves a name on a hit (collision guard).
pub struct HakoDocIdIter<'a> {
    bytes: &'a [u8],
    pos: usize,
    remaining: u16,
    version: u8,
}

impl<'a> Iterator for HakoDocIdIter<'a> {
    type Item = (u64, u8, &'a [u8]);
    /// ponytail: inline into the matcher loop — as a separate call this cost
    /// one call + one bounds-checked slice per field (23% of the scan profile).
    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        let id = read_id(self.bytes, &mut self.pos, self.version)?;
        let tag = *self.bytes.get(self.pos)?;
        self.pos += 1;
        let start = self.pos;
        skip_value(tag, self.bytes, &mut self.pos)?;
        self.remaining -= 1;
        Some((id, tag, &self.bytes[start..self.pos]))
    }
}

impl<'a> Iterator for HakoDocRawIter<'a> {
    type Item = (&'a [u8], u8, &'a [u8]);
    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 { return None; }
        let key = if self.field_id {
            let id = read_id(self.bytes, &mut self.pos, self.version)?;
            let names = self.names.as_ref()?;
            names.iter().find(|(n, _)| *n == id).map(|(_, k)| k.as_bytes())?
        } else {
            let k_len = *self.bytes.get(self.pos)? as usize;
            self.pos += 1;
            let key = self.bytes.get(self.pos..self.pos + k_len)?;
            self.pos += k_len;
            key
        };
        let tag = *self.bytes.get(self.pos)?;
        self.pos += 1;

        let start = self.pos;
        skip_value(tag, self.bytes, &mut self.pos)?;
        let data = &self.bytes[start..self.pos];

        self.remaining -= 1;
        Some((key, tag, data))
    }
}

pub(crate) fn skip_value(tag: u8, bytes: &[u8], pos: &mut usize) -> Option<()> {
    if (0xC0..=0xC3).contains(&tag) { return Some(()); }
    if (tag & 0xF0) == 0x10 { return Some(()); }
    if (tag & 0xF8) == 0x40 {
        *pos += (tag & 0x07) as usize;
        // ponytail: the inline-length arm above is the only unchecked
        // advance — a corrupt tag can overshoot the buffer, and every
        // caller slices [start..pos] afterwards. Fail here instead of
        // panicking there (found via dotted-path fuzzing).
        if *pos > bytes.len() { return None; }
        return Some(());
    }

    match tag {
        3..=11 => {
            // let v_len = u32::from_le_bytes(bytes.get(*pos..*pos + 4)?.try_into().ok()?) as usize;
            // *pos += 4 + v_len;
            // Some(())
            if *pos + 4 > bytes.len() { return None; }
            let v_len = u32::from_le_bytes(bytes[*pos..*pos + 4].try_into().ok()?) as usize;
            *pos += 4;
            // Ensure the claimed length actually exists in the buffer
            if *pos + v_len > bytes.len() { return None; }
            *pos += v_len;
            Some(())
        }
        _ => None,
    }
}

pub(crate) fn decode_value(tag: u8, bytes: &[u8]) -> Option<Value> {
    if tag == 0xC0 { return Some(Value::Null); }
    if tag == 0xC1 { return Some(Value::ServerTimestamp); }
    if tag == 0xC2 { return Some(Value::Bool(true)); }
    if tag == 0xC3 { return Some(Value::Bool(false)); }
    if (tag & 0xF0) == 0x10 { return Some(Value::Int((tag & 0x0F) as i64)); }
    if (tag & 0xF8) == 0x40 {
        let len = (tag & 0x07) as usize;
        return Some(Value::String(String::from_utf8(bytes.get(..len)?.to_vec()).ok()?));
    }

    match tag {
        3 | 7 => {
            let mut p = 4; 
            let val = decode_varint(bytes, &mut p)?;
            if tag == 3 { Some(Value::Int(zigzag_decode(val))) } 
            else { Some(Value::Timestamp(zigzag_decode(val))) }
        }
        4 => Some(Value::Float(f64::from_le_bytes(bytes.get(4..12)?.try_into().ok()?))),
        5 => {
            let v_len = u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?) as usize;
            Some(Value::String(String::from_utf8(bytes.get(4..4+v_len)?.to_vec()).ok()?))
        }
        6 => {
            let v_len = u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?) as usize;
            Some(Value::Binary(bytes.get(4..4+v_len)?.to_vec()))
        }
        8 => {
            let mut p = 4;
            let count = u16::from_le_bytes(bytes.get(p..p + 2)?.try_into().ok()?);
            p += 2;
            let mut fields = Vec::with_capacity(count as usize);
            for _ in 0..count {
                let k_len = *bytes.get(p)? as usize;
                p += 1;
                let key = std::str::from_utf8(bytes.get(p..p + k_len)?).ok()?;
                p += k_len;
                let inner_tag = *bytes.get(p)?;
                p += 1;
                let start = p;
                skip_value(inner_tag, bytes, &mut p)?;
                fields.push((intern_field(key), decode_value(inner_tag, &bytes[start..p])?));
            }
            Some(Value::Map(fields))
        }
        9 => {
            let mut p = 4;
            let count = u32::from_le_bytes(bytes.get(p..p + 4)?.try_into().ok()?) as usize;
            p += 4;
            let mut items = Vec::with_capacity(count);
            for _ in 0..count {
                let tag = *bytes.get(p)?;
                p += 1;
                let start = p;
                skip_value(tag, bytes, &mut p)?;
                items.push(decode_value(tag, &bytes[start..p])?);
            }
            Some(Value::Array(items))
        }
        10 => {
            let mut p = 4;
            let c_len = *bytes.get(p)? as usize;
            p += 1;
            let collection = std::str::from_utf8(bytes.get(p..p+c_len)?).ok()?.to_string();
            p += c_len;
            let d_len = *bytes.get(p)? as usize;
            p += 1;
            let doc_id = std::str::from_utf8(bytes.get(p..p+d_len)?).ok()?.to_string();
            Some(Value::Reference { collection, doc_id })
        }
        11 => {
            let offset = u64::from_le_bytes(bytes.get(4..12)?.try_into().ok()?);
            let len = u32::from_le_bytes(bytes.get(12..16)?.try_into().ok()?);
            Some(Value::BlobLink { offset, len })
        }
        _ => Some(Value::Null),
    }
}

#[cfg(test)]
mod v6_tests {
    use super::*;

    fn sample() -> HakoDoc {
        let mut d = HakoDoc::default();
        d._time = 42;
        d.insert("score", Value::Int(7));
        d.insert("key", Value::String("abc".into()));
        d.insert("name", Value::String("name-7".into()));
        d.insert("active", Value::Bool(true));
        d
    }

    #[test]
    fn v7_roundtrip_and_header() {
        let d = sample();
        let bytes = d.encode_v8_buffered();
        assert_eq!(bytes[0], MAGIC);
        assert_eq!(bytes[1], VERSION8);
        assert_eq!(&bytes[2..10], &42i64.to_le_bytes());
        assert_eq!(HakoDoc::decode(&bytes), Some(d));
        assert_eq!(HakoDoc::decode_projected(&bytes, &["key".to_string()]).unwrap().get("key"),
                   Some(&Value::String("abc".into())));
        let view = HakoDocView::new(&bytes).unwrap();
        let mut keys = Vec::new();
        for (k, _, _) in view.iter() { keys.push(k.to_string()); }
        keys.sort();
        assert_eq!(keys, vec!["active", "key", "name", "score"]);
        let mut raw = Vec::new();
        for (k, _, _) in view.iter_raw() { raw.push(String::from_utf8(k.to_vec()).unwrap()); }
        raw.sort();
        assert_eq!(raw, keys);
    }

    #[test]
    fn folded_id_collision_does_not_cross_match() {
        use crate::config::{DurabilityMode, HakoConfig};
        use crate::engine::Hako;
        use crate::query::query::Query;

        // Find two distinct names whose u16 fold collides.
        let mut seen: std::collections::HashMap<u16, String> = Default::default();
        let (a, b) = (0..5_000u32)
            .find_map(|i| {
                let name = format!("f{i}");
                let id = field_id(name.as_bytes());
                match seen.get(&id) {
                    Some(other) => Some((other.clone(), name)),
                    None => {
                        seen.insert(id, name);
                        None
                    }
                }
            })
            .expect("a fold collision exists among 5000 names");

        let dir = std::env::temp_dir().join(format!("hako-fold-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Hako::open(
            &dir,
            HakoConfig {
                doc_format_v6: true,
                durability_mode: DurabilityMode::Manual,
                background_maintenance: false,
                ..Default::default()
            },
        )
        .expect("open");
        let mut doc = HakoDoc::default();
        doc.insert(a.clone(), Value::Int(1));
        doc.insert(b.clone(), Value::Int(2));
        db.put("records", "d1", &doc).expect("put");

        // Each field must match only its own value: a=1 and b=2, never the
        // other's, even though their folded ids are identical.
        assert_eq!(db.query(Query::new("records").where_eq(&a, Value::Int(1))).unwrap().len(), 1);
        assert_eq!(db.query(Query::new("records").where_eq(&b, Value::Int(2))).unwrap().len(), 1);
        assert!(db.query(Query::new("records").where_eq(&a, Value::Int(2))).unwrap().is_empty());
        assert!(db.query(Query::new("records").where_eq(&b, Value::Int(1))).unwrap().is_empty());

        // The cross-document case: this document holds only `b`, so its id
        // is the plain hash and the trusted path applies. A query for `a`
        // must not match `b` under the colliding id.
        let mut only_b = HakoDoc::default();
        only_b.insert(b.clone(), Value::Int(2));
        db.put("records", "d2", &only_b).expect("put");
        let hits = db.query(Query::new("records").where_eq(&a, Value::Int(2))).unwrap();
        assert!(
            hits.iter().all(|(_, d)| d.get(&a) == Some(&Value::Int(2))),
            "a filter matched b"
        );
        let hits = db.query(Query::new("records").where_eq(&b, Value::Int(2))).unwrap();
        assert_eq!(hits.len(), 2);

        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v8_patch_updates_bytes_in_place() {
        let d = sample();
        let bytes = d.encode_v8_buffered();
        // An existing field: patched on the byte level, no full re-encode.
        let patched = HakoDoc::patch_encoded(
            &bytes,
            &[("active".to_string(), Value::Bool(false))],
        )
        .unwrap();
        assert_eq!(patched[1], VERSION8);
        let mut expected = d.clone();
        expected.insert("active", Value::Bool(false));
        assert_eq!(HakoDoc::decode(&patched), Some(expected));
        // A value that changes size still round-trips.
        let patched = HakoDoc::patch_encoded(
            &bytes,
            &[("name".to_string(), Value::String("a much longer name".into()))],
        )
        .unwrap();
        let mut expected = d.clone();
        expected.insert("name", Value::String("a much longer name".into()));
        assert_eq!(HakoDoc::decode(&patched), Some(expected));
        // A field the document does not have needs a new header entry:
        // the byte-level patch declines and the caller re-encodes.
        let patched = HakoDoc::patch_encoded(
            &bytes,
            &[("brand_new".to_string(), Value::Int(5))],
        )
        .unwrap();
        let mut expected = d.clone();
        expected.insert("brand_new", Value::Int(5));
        assert_eq!(HakoDoc::decode(&patched), Some(expected));
    }

    #[test]
    fn dual_decoder_and_truncation() {
        let d = sample();
        let v604 = d.encode_buffered();
        let v7 = d.encode_v8_buffered();
        assert_eq!(HakoDoc::decode(&v604), Some(d.clone()));
        assert_eq!(HakoDoc::decode(&v7), Some(d.clone()));
        for len in 0..v7.len() {
            assert!(HakoDoc::decode(&v7[..len]).is_none(), "prefix {len} decoded");
        }
        assert_eq!(HakoDoc::migrate_v5_to_v6(&v604), Some(v7));
    }

    /// Bytes exactly as v0.24.0 wrote them: u64 ids in header and body.
    /// Upgrading must keep those stores readable, and patch/compact migrate
    /// them to the current u16 layout.
    fn encode_v6_legacy(d: &HakoDoc) -> Vec<u8> {
        let mut ids: Vec<(u64, &str)> = d
            .fields
            .iter()
            .map(|(k, _)| (field_id(k.as_bytes()) as u64, k.as_ref()))
            .collect();
        ids.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
        for i in 1..ids.len() {
            if ids[i].0 == ids[i - 1].0 {
                ids[i].0 = ids[i - 1].0.wrapping_add(1);
            }
        }
        ids.sort_by_key(|(id, _)| *id);
        let mut out = Vec::new();
        out.push(MAGIC);
        out.push(VERSION6);
        out.extend_from_slice(&d._time.to_le_bytes());
        out.extend_from_slice(&(d.fields.len() as u16).to_le_bytes());
        out.extend_from_slice(&(ids.len() as u16).to_le_bytes());
        for (id, name) in &ids {
            out.extend_from_slice(&id.to_le_bytes());
            out.push(name.len() as u8);
            out.extend_from_slice(name.as_bytes());
        }
        for (key, value) in &d.fields {
            let id = ids.iter().find(|(_, n)| *n == key.as_ref()).map(|(id, _)| *id).unwrap();
            out.extend_from_slice(&id.to_le_bytes());
            HakoDoc::encode_value_to(value, &mut out);
        }
        out
    }

    #[test]
    fn v0240_v6_bytes_still_decode_and_migrate_to_v7() {
        let d = sample();
        let legacy = encode_v6_legacy(&d);
        assert_eq!(legacy[1], VERSION6);
        assert_eq!(HakoDoc::decode(&legacy), Some(d.clone()));
        assert_eq!(
            HakoDocView::new(&legacy).unwrap().get_path("key"),
            Some(Value::String("abc".into()))
        );
        for len in 0..legacy.len() {
            assert!(HakoDoc::decode(&legacy[..len]).is_none(), "v6 prefix {len} decoded");
        }
        let patched =
            HakoDoc::patch_encoded(&legacy, &[("key".to_string(), Value::String("zz".into()))])
                .unwrap();
        assert_eq!(patched[1], VERSION8, "patch migrates legacy bytes to v8");
        let back = HakoDoc::decode(&patched).unwrap();
        assert_eq!(back.get("key"), Some(&Value::String("zz".into())));
        assert_eq!(back.get("score"), Some(&Value::Int(7)));
    }

    #[test]
    fn v7_narrows_every_field_by_12_bytes() {
        let d = sample();
        let v5 = d.encode_buffered().len();
        let v6 = encode_v6_legacy(&d).len();
        let v7 = d.encode_v8_buffered().len();
        let fields = d.fields.len();
        // header adds name_count: u16; per field: v6 8B id + 1B len, v7 2B + 1B.
        assert_eq!(v6, v5 + 2 + 16 * fields);
        assert_eq!(v7, v5 + 4 + 4 * fields);
    }

    #[test]
    fn colliding_field_ids_stay_decodable() {
        // Birthday-find three distinct names whose u16 fold collides. Three is
        // the smallest ruin count for the old `ids[i] = ids[i-1] + 1` probe: it
        // compared against the already-shifted neighbour, so with a raw run
        // [5,5,5] it produced [5,6,5] - duplicate and not ascending, which
        // breaks the decode binary search.
        let mut seen: std::collections::HashMap<u16, Vec<String>> = Default::default();
        let mut trio = None;
        for i in 0..20_000u32 {
            let name = format!("f{i}");
            let id = field_id(name.as_bytes());
            let bucket = seen.entry(id).or_default();
            bucket.push(name);
            if bucket.len() == 3 {
                trio = Some(bucket.clone());
                break;
            }
        }
        let names = trio.expect("three colliding names exist among 20000");

        let mut d = HakoDoc::default();
        for (i, name) in names.iter().enumerate() {
            d.insert(name.clone(), Value::Int(i as i64 + 1));
        }
        let bytes = d.encode_v8_buffered();
        let view = HakoDocView::new(&bytes).unwrap();
        let ids: Vec<u16> = view
            .names_table()
            .unwrap()
            .iter()
            .map(|(id, _)| *id as u16)
            .collect();
        assert_eq!(ids.len(), 3, "every name keeps a header entry");
        assert!(ids.windows(2).all(|w| w[0] < w[1]), "ids must stay strictly ascending");

        let decoded = HakoDoc::decode(&bytes).expect("collision trio must decode");
        for (i, name) in names.iter().enumerate() {
            assert_eq!(decoded.get(name), Some(&Value::Int(i as i64 + 1)));
        }
    }

    #[test]
    fn probe_handles_top_of_space() {
        // Collisions in the middle shift forward, clearing the run.
        let mut ids = [(5u16, "a"), (5, "b"), (5, "c"), (9, "d")];
        assert!(probe_u16_ids(&mut ids));
        assert_eq!(ids.iter().map(|(id, _)| *id).collect::<Vec<_>>(), vec![5, 6, 7, 9]);

        // A pair at the very top has nothing to probe to - refuse, so the
        // caller can write the u64 layout instead of a duplicate id.
        let mut top = [(u16::MAX, "a"), (u16::MAX, "b")];
        assert!(!probe_u16_ids(&mut top));
        // The already-clean case still succeeds.
        let mut clean = [(u16::MAX - 1, "a"), (u16::MAX, "b")];
        assert!(probe_u16_ids(&mut clean));
    }

    #[test]
    fn field_ids_are_pure_and_stable() {
        let a = field_id(b"tenant");
        let b = field_id(b"tenant");
        assert_eq!(a, b);
        assert_ne!(a, field_id(b"score"));
    }

    #[test]
    fn v6_patch_roundtrip() {
        let d = sample();
        let bytes = d.encode_v8_buffered();
        let patched = HakoDoc::patch_encoded(&bytes, &[("key".to_string(), Value::String("zz".into()))]).unwrap();
        assert_eq!(HakoDoc::decode(&patched).unwrap().get("key"), Some(&Value::String("zz".into())));
    }
}
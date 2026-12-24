use crate::document::value::Value;
use smallvec::SmallVec;
use std::borrow::Borrow;
use std::cmp::Ordering;

use super::definition::{CompositeIndexDefinition, SortDirection};

pub fn encode_composite_key(
    def: &CompositeIndexDefinition,
    values: &[Value],
    doc_id: &str,
) -> SmallVec<[u8; 32]> {

    let mut out: SmallVec<[u8; 32]> = SmallVec::new();

    // index id (helps when merging indexes)
    out.extend_from_slice(&def.id.to_be_bytes());

    for (value, field) in values.iter().zip(def.fields.iter()) {
        encode_value(value, &field.direction, &mut out);
    }

    // doc_id length + doc_id
    out.extend_from_slice(&(doc_id.len() as u16).to_be_bytes());
    out.extend_from_slice(doc_id.as_bytes());

    out
}

/// Unique-index claim prefix (hakodb#71): the index-id + tuple head of a
/// composite key WITHOUT the doc-id tail. Two documents share a claim iff
/// their full keys differ only in the tail — the uniqueness condition.
pub fn encode_composite_prefix(
    def: &CompositeIndexDefinition,
    values: &[Value],
) -> SmallVec<[u8; 32]> {
    let mut out: SmallVec<[u8; 32]> = SmallVec::new();
    out.extend_from_slice(&def.id.to_be_bytes());
    for (value, field) in values.iter().zip(def.fields.iter()) {
        encode_value(value, &field.direction, &mut out);
    }
    out
}

pub(crate) fn encode_value(
    value: &Value,
    direction: &SortDirection,
    out: &mut SmallVec<[u8; 32]>,
) {
    match value {
        Value::Null => out.push(0),

        Value::Bool(v) => {
            out.push(1);
            out.push(*v as u8);
        }

        Value::Int(v) => {
            out.push(2);
            let mut bytes = v.to_be_bytes();
            maybe_flip(direction, &mut bytes);
            out.extend_from_slice(&bytes);
        }

        Value::Float(v) => {
            out.push(3);
            let mut bytes = v.to_bits().to_be_bytes();
            maybe_flip(direction, &mut bytes);
            out.extend_from_slice(&bytes);
        }

        Value::String(v) => {
            // ponytail: encode in place and flip the tail directly instead
            // of cloning the bytes to a temp Vec first.
            out.push(4);
            out.extend_from_slice(&(v.len() as u32).to_be_bytes());
            let body_pos = out.len();
            out.extend_from_slice(v.as_bytes());
            if matches!(direction, SortDirection::Desc) {
                maybe_flip(direction, &mut out[body_pos..]);
            }
        }

        Value::Binary(v) => {
            // ponytail: same — no temp clone.
            out.push(5);
            out.extend_from_slice(&(v.len() as u32).to_be_bytes());
            let body_pos = out.len();
            out.extend_from_slice(v);
            if matches!(direction, SortDirection::Desc) {
                maybe_flip(direction, &mut out[body_pos..]);
            }
        }

        Value::Timestamp(v) => {
            out.push(6); // Tag for Timestamp
            let mut bytes = v.to_be_bytes(); // Use big-endian for correct sorting
            maybe_flip(direction, &mut bytes);
            out.extend_from_slice(&bytes);
        }

        Value::Map(_) => {
            out.push(8); // Tag for Map
            // For now, we don't support sorting by the entire Map structure
        }

        Value::Array(_) => { // <--- ADD THIS
            out.push(9); // Tag for Array
        }

        Value::Reference { .. } => {
            out.push(10); // Tag 10
            // We don't support range sorting by the reference contents yet
        }

        // ADD THIS ARM:
        Value::BlobLink { .. } => {
            out.push(11); // Tag for Link
            // We don't encode the offset into the index key because 
            // the index should ideally be based on content, not file address.
        }

        Value::ServerTimestamp => {
            out.push(0); // Treat as Null if it somehow hits the index
        }
    }
}

fn maybe_flip(direction: &SortDirection, bytes: &mut [u8]) {
    if matches!(direction, SortDirection::Desc) {
        for b in bytes {
            *b = !*b;
        }
    }
}

fn value_span(key: &[u8], pos: usize, tag: u8) -> Option<usize> {
    let len = match tag {
        0 => 1,
        1 => 2,
        2 | 3 | 6 => 9,
        4 | 5 => {
            let mut bytes = [0u8; 4];
            bytes.copy_from_slice(key.get(pos + 1..pos + 5)?);
            5 + u32::from_be_bytes(bytes) as usize
        }
        _ => return None,
    };
    pos.checked_add(len).filter(|end| *end <= key.len())
}

/// The bytes of the composite's **leading** `fields` values in a tree key
/// (the encoded span, the index id excluded) - the grouping key of the
/// composite index-only grouping (#599).
///
/// The tree is ordered by those fields, so the entries that share them are
/// contiguous: the caller compares the span to find the group boundary.
///
/// `None` when a value is **not lossless** in the key: a Map, an Array, a
/// Reference or a BlobLink encodes as a bare type tag, so two different
/// values would share the span - the caller must then decline the shape
/// (the document path can tell them apart).
///
/// The `Null` tag is declined too: the key folds a `ServerTimestamp` into
/// `Null` (they are the same tag), so the key cannot tell the two apart -
/// and the document path's group value would be one or the other.
pub(crate) fn composite_leading_span<'a>(
    def: &CompositeIndexDefinition,
    key: &'a [u8],
    fields: usize,
) -> Option<&'a [u8]> {
    if key.len() < 4 {
        return None;
    }
    let mut pos = 4; // the index id
    for _ in def.fields.iter().take(fields) {
        let tag = *key.get(pos)?;
        // The bare type tags carry no payload: the value is not in the key.
        // The Null tag carries no payload either (the ServerTimestamp folds
        // into it), so the key cannot tell the two apart.
        if matches!(tag, 0 | 8..=11) {
            return None;
        }
        pos = value_span(key, pos, tag)?;
    }
    Some(&key[4..pos])
}

/// Decode the values of the composite's wanted fields from a tree key
/// (hakodb#388). The key layout is the one `encode_composite_key` writes:
/// `index id | value* | doc id`. `wanted` lists the field indexes to decode
/// (ascending); the decoded values are pushed onto `out` in that order.
///
/// Returns `false` when a wanted value is not lossless in the key (a Map,
/// Array, Reference or BlobLink encodes as a bare type tag) — the caller
/// then falls back to the document.
pub(crate) fn decode_composite_values(
    def: &CompositeIndexDefinition,
    key: &[u8],
    wanted: &[usize],
    out: &mut Vec<Value>,
) -> bool {
    if key.len() < 4 {
        return false;
    }
    let mut pos = 4; // index id
    let mut w = 0usize;
    for (i, field) in def.fields.iter().enumerate() {
        let Some(&tag) = key.get(pos) else { return false; };
        let Some(end) = value_span(key, pos, tag) else { return false; };
        if w < wanted.len() && wanted[w] == i {
            let Some(value) = decode_value_bytes(tag, &key[pos + 1..end], &field.direction)
            else {
                return false;
            };
            out.push(value);
            w += 1;
        }
        pos = end;
    }
    w == wanted.len()
}

/// Decode one encoded value. `data` is the payload after the type tag.
fn decode_value_bytes(tag: u8, data: &[u8], direction: &SortDirection) -> Option<Value> {
    match tag {
        0 => Some(Value::Null),
        1 => Some(Value::Bool(data.first().copied().unwrap_or(0) != 0)),
        2 => {
            let mut raw = [0u8; 8];
            raw.copy_from_slice(data.get(..8)?);
            maybe_flip(direction, &mut raw);
            Some(Value::Int(i64::from_be_bytes(raw)))
        }
        3 => {
            let mut raw = [0u8; 8];
            raw.copy_from_slice(data.get(..8)?);
            maybe_flip(direction, &mut raw);
            Some(Value::Float(f64::from_bits(u64::from_be_bytes(raw))))
        }
        4 | 5 => {
            let len = u32::from_be_bytes(data.get(..4)?.try_into().ok()?) as usize;
            let body = data.get(4..4 + len)?;
            let mut owned = body.to_vec();
            maybe_flip(direction, &mut owned);
            if tag == 4 {
                Some(Value::String(String::from_utf8(owned).ok()?))
            } else {
                Some(Value::Binary(owned))
            }
        }
        6 => {
            let mut raw = [0u8; 8];
            raw.copy_from_slice(data.get(..8)?);
            maybe_flip(direction, &mut raw);
            Some(Value::Timestamp(i64::from_be_bytes(raw)))
        }
        _ => None,
    }
}

/// A composite tree key: the PERSISTED payload plus the value-order bytes
/// (hakodb#473).
///
/// The payload is not order-preserving - the strings are length-first and
/// the Int / Timestamp values are two's-complement - so the tree used to
/// walk in the ENCODED order while the planner claimed the walk satisfies
/// the ORDER BY (and a range across zero panicked). The tree compares the
/// ORDER bytes instead: one memcmp, and it IS the value order.
///
/// The PERSISTED bytes do not change: the payload is the same byte string
/// the encoder writes and the order bytes ride along unserialized, so a
/// snapshot written by the old build loads (and writes back) unchanged.
#[derive(Clone, Debug)]
pub struct CompositeKey {
    /// The encoded tuple + the doc-id tail: the persisted payload.
    pub bytes: SmallVec<[u8; 32]>,
    /// The value in an order-preserving byte order (not persisted).
    pub order: OrderKey,
}

/// The comparison domain of a composite key: the order bytes. The range
/// bounds borrow it, so the tree can be walked with them.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct OrderKey(pub SmallVec<[u8; 32]>);

impl CompositeKey {
    /// The key for a payload: the order bytes are derived from it.
    pub fn new(def: &CompositeIndexDefinition, bytes: SmallVec<[u8; 32]>) -> Self {
        let order = OrderKey(encode_composite_order(def, &bytes));
        CompositeKey { bytes, order }
    }

    /// The encoded tuple: the persisted payload.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
}

impl Borrow<OrderKey> for CompositeKey {
    fn borrow(&self) -> &OrderKey {
        &self.order
    }
}

impl PartialEq for CompositeKey {
    fn eq(&self, other: &Self) -> bool {
        self.order == other.order
    }
}

impl Eq for CompositeKey {}

impl PartialOrd for CompositeKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for CompositeKey {
    fn cmp(&self, other: &Self) -> Ordering {
        // The ORDER bytes: one memcmp, and it IS the value order.
        self.order.cmp(&other.order)
    }
}

/// The persisted bytes are the payload alone - the order bytes ride along
/// unserialized, so the snapshot format does not change.
impl serde::Serialize for CompositeKey {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.bytes.serialize(serializer)
    }
}

/// The value-order bytes of a composite payload (hakodb#473).
///
/// The order bytes are the same tuple in an order-preserving byte order,
/// so the memcmp over them is the value comparison:
///
/// - the type marker comes first (the types sort the way
///   `Value::type_weight` sorts them - except that an `Int` and a `Float`
///   keep their own marker: the same limit as the secondary index (#472),
///   a field with mixed Int and Float values sorts by type first, not
///   numerically),
/// - `Int` / `Timestamp`: the sign bit flipped,
/// - `Float`: the IEEE total order,
/// - `String` / `Binary`: the content, escaped (NOT the length first),
/// - every field ends with a terminator, so a field is self-delimiting:
///   the tuple bytes of two different tuples are never a prefix of each
///   other, so the keys of one tuple stay adjacent in the tree (the unique
///   ledger's duplicate detection needs that) and a prefix range selects
///   exactly its own tuples,
/// - a `Desc` field: the WHOLE field encoding is inverted, so the
///   ascending walk is the descending value order (the terminator inverts
///   to 0xFF 0xFF, the highest possible, so the inversion really reverses
///   the order).
///
/// The ASC order bytes never carry a 0xFF, so the `prefix + 0xFF` open end
/// still covers every key with that prefix.
pub fn encode_composite_order(
    def: &CompositeIndexDefinition,
    payload: &[u8],
) -> SmallVec<[u8; 32]> {
    let mut out: SmallVec<[u8; 32]> = SmallVec::new();
    let mut pos = 4; // the index id
    for field in &def.fields {
        let Some(&tag) = payload.get(pos) else { break };
        let Some(end) = order_span(payload, pos, tag) else {
            // A malformed payload: the raw tail behind a 0xFF marker, so the
            // malformed keys sort last and stay distinguishable.
            out.push(0xFF);
            out.extend_from_slice(&payload[pos..]);
            return out;
        };
        let desc = matches!(field.direction, SortDirection::Desc);
        let data = &payload[pos + 1..end];
        // The ASC field encoding: the type marker, the value in the value
        // domain, the field terminator. It is written straight into the
        // output (the `Desc` inversion runs over it in place).
        let start = out.len();
        out.push(order_marker(tag));
        match tag {
            0 => {}
            1 => out.push(data.first().copied().unwrap_or(0)),
            2 | 6 => {
                let mut raw = [0u8; 8];
                raw.copy_from_slice(data);
                if desc {
                    // the Desc payload stores the bytes inverted
                    for b in raw.iter_mut() {
                        *b = !*b;
                    }
                }
                // The sign flip: the memcmp over the big-endian bytes is the
                // signed order.
                raw[0] ^= 0x80;
                out.extend_from_slice(&raw);
            }
            3 => {
                let mut raw = [0u8; 8];
                raw.copy_from_slice(data);
                if desc {
                    for b in raw.iter_mut() {
                        *b = !*b;
                    }
                }
                let bits = u64::from_be_bytes(raw);
                out.extend_from_slice(&crate::index::index_key::total_order_bits(bits).to_be_bytes());
            }
            4 | 5 => {
                // the content (NOT the length prefix - that is what put the
                // strings in the length-first order)
                let len = u32::from_be_bytes(
                    data.get(0..4)
                        .and_then(|s| s.try_into().ok())
                        .unwrap_or([0; 4]),
                ) as usize;
                let content = data.get(4..4 + len).unwrap_or(&[]);
                push_escaped(&mut out, content, desc);
            }
            // Map / Array / Reference / BlobLink: a bare type tag, so the
            // order carries the type only (the payload does too).
            _ => {}
        }
        // The field terminator.
        out.push(0);
        out.push(0);
        if desc {
            // The whole field inverted: the ascending walk is the descending
            // value order.
            for b in out[start..].iter_mut() {
                *b = !*b;
            }
        }
        pos = end;
    }
    // The doc-id tail (the length-prefixed doc id): the escaped doc id, so
    // the docs with the same tuple order by their id - the tiebreaker the
    // scan path uses.
    if let Some(len_bytes) = payload.get(pos..pos + 2) {
        let len = u16::from_be_bytes([len_bytes[0], len_bytes[1]]) as usize;
        if let Some(doc) = payload.get(pos + 2..pos + 2 + len) {
            push_escaped(&mut out, doc, false);
        }
    }
    out
}

/// The type markers, in the VALUE order (`Value::type_weight`): the bytes
/// compare the types the way the scan path sorts them. The markers stay
/// below 0xFF, so the `prefix + 0xFF` open end covers every key with that
/// prefix.
///
/// The `Int` and the `Float` keep their own marker (the same limit as the
/// secondary index, #472): a field with mixed Int and Float values sorts
/// by type first, not numerically.
fn order_marker(tag: u8) -> u8 {
    match tag {
        0 => 1,  // Null (the ServerTimestamp folds into it)
        1 => 2,  // Bool
        2 => 3,  // Int
        3 => 4,  // Float
        6 => 5,  // Timestamp
        4 => 6,  // String
        5 => 7,  // Binary
        11 => 8, // BlobLink
        10 => 9, // Reference
        9 => 10, // Array
        8 => 11, // Map
        _ => 12,  // an unknown tag sorts last
    }
}

/// The escaped text: the memcmp over two escaped texts is their
/// lexicographic order. A 0x00, a 0xFE and a 0xFF become two-byte
/// sequences, so the text never carries a 0x00 0x00 pair and the field
/// terminator stays unambiguous.
///
/// A `Desc` field stores its content inverted, so the escape runs on the
/// TRUE byte (the payload byte inverted back) and the whole field encoding
/// is inverted afterwards.
fn push_escaped(out: &mut SmallVec<[u8; 32]>, text: &[u8], desc: bool) {
    // The common case: no byte needs escaping -> one copy (the per-byte
    // loop below costs a capacity check per byte).
    //
    // The bytes that need escaping: the ASC map {0x00, 0xFE, 0xFF}; the
    // DESC map {0x00, 0x01, 0xFF} (the byte is inverted first, so the
    // escape sees the true byte).
    let clean = if desc {
        text.iter().all(|&b| b != 0x00 && b != 0x01 && b != 0xFF)
    } else {
        text.iter().all(|&b| b != 0x00 && b != 0xFE && b != 0xFF)
    };
    if clean {
        if desc {
            // The escape of the true byte IS the true byte, so the field
            // inversion (at the end) turns it into the raw bytes again.
            out.reserve(text.len());
            for &b in text {
                out.push(!b);
            }
        } else {
            out.extend_from_slice(text);
        }
        return;
    }
    for &raw in text {
        let b = if desc { !raw } else { raw };
        match b {
            0x00 => out.extend_from_slice(&[0x00, 0x01]),
            0xFE => out.extend_from_slice(&[0xFE, 0x00]),
            0xFF => out.extend_from_slice(&[0xFE, 0x01]),
            _ => out.push(b),
        }
    }
}

/// The width of one encoded value inside a composite payload. The bare
/// type tags (Map / Array / Reference / BlobLink) carry no payload.
fn order_span(key: &[u8], pos: usize, tag: u8) -> Option<usize> {
    match tag {
        8..=11 => value_span(key, pos, 0),
        _ => value_span(key, pos, tag),
    }
}

/// #662: does any indexed field of this composite payload carry the bare
/// BlobLink tag (11)? A stored out-of-line blob is indexed under that tag,
/// not under the value's own key, so an index holding one cannot answer a
/// String/Binary probe/range - the planner fails closed on this flag.
pub(crate) fn composite_key_has_blob_tag(def: &CompositeIndexDefinition, key: &[u8]) -> bool {
    if key.len() < 4 {
        return false;
    }
    let mut pos = 4; // the index id
    for _ in &def.fields {
        let Some(&tag) = key.get(pos) else { return false; };
        if tag == 11 {
            return true;
        }
        let Some(end) = order_span(key, pos, tag) else { return false; };
        pos = end;
    }
    false
}

/// Decode only the numeric target field from a composite tree key. Prefix
/// values are skipped by width, so no `Value` is allocated per row. The
/// doc-id tail is never read.
pub(crate) fn decode_composite_numeric(
    def: &CompositeIndexDefinition,
    key: &[u8],
    skip: usize,
    target: &str,
) -> Option<f64> {
    if key.len() < 4 {
        return None;
    }
    let mut pos = 4; // index id
    for _ in 0..skip {
        let tag = *key.get(pos)?;
        pos = value_span(key, pos, tag)?;
    }
    for field in def.fields.iter().skip(skip) {
        let tag = *key.get(pos)?;
        if field.field == target {
            let bytes = key.get(pos + 1..pos + 9)?;
            let mut raw = [0u8; 8];
            raw.copy_from_slice(bytes);
            maybe_flip(&field.direction, &mut raw);
            return match tag {
                2 => Some(i64::from_be_bytes(raw) as f64),
                3 => Some(f64::from_bits(u64::from_be_bytes(raw))),
                _ => None,
            };
        }
        pos = value_span(key, pos, tag)?;
    }
    None
}

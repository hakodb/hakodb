use crate::document::value::Value;
use smallvec::SmallVec;
use std::cell::RefCell;
use std::cmp::Ordering;

thread_local! {
    /// Reused encode buffer for index maintenance (`index_document` encodes
    /// every indexed field per write). Borrowed per field, never escapes.
    pub static ENC_SCRATCH: RefCell<Vec<u8>> = RefCell::new(Vec::with_capacity(128));
}

/// A secondary-index key: the encoded value plus the ORDER bytes.
///
/// The map that holds the postings compares the keys with a memcmp over
/// the ORDER bytes - the same cost as the old raw-byte comparison - and
/// the order is the VALUE order (#472). The raw encoding is not
/// order-preserving (the two's-complement Ints put the negatives after
/// the positives, the Strings are length-first), so a range pushdown and
/// an ORDER BY that rode the index answered with the wrong rows - and a
/// range across zero panicked.
///
/// The PERSISTED bytes are unchanged: the payload is the same byte string
/// the encoder writes, and the order bytes ride along unserialized.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(transparent)]
pub struct IndexKey {
    /// The encoded value: the persisted payload.
    bytes: SmallVec<[u8; 32]>,
    /// The value in an order-preserving byte order (not persisted).
    #[serde(skip)]
    order: SmallVec<[u8; 32]>,
}

impl IndexKey {
    pub fn from_bytes(bytes: &[u8]) -> Self {
        IndexKey {
            bytes: SmallVec::from_slice(bytes),
            order: order_bytes(bytes),
        }
    }

    /// The encoded value: the persisted payload.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
}

impl From<Vec<u8>> for IndexKey {
    fn from(v: Vec<u8>) -> Self {
        let order = order_bytes(&v);
        IndexKey {
            bytes: SmallVec::from_vec(v),
            order,
        }
    }
}

impl From<&[u8]> for IndexKey {
    fn from(v: &[u8]) -> Self {
        IndexKey::from_bytes(v)
    }
}

/// The load path rebuilds the order bytes: they are not persisted.
impl<'de> serde::Deserialize<'de> for IndexKey {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let bytes = SmallVec::<[u8; 32]>::deserialize(deserializer)?;
        Ok(IndexKey::from_bytes(&bytes))
    }
}

impl PartialEq for IndexKey {
    fn eq(&self, other: &Self) -> bool {
        self.bytes == other.bytes
    }
}

impl Eq for IndexKey {}

impl PartialOrd for IndexKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for IndexKey {
    fn cmp(&self, other: &Self) -> Ordering {
        // The ORDER bytes: one memcmp, and it IS the value order.
        self.order.cmp(&other.order)
    }
}

/// The order bytes of an encoded value: the value in an order-preserving
/// byte order, so a memcmp over them is the value comparison.
///
/// - `Int` / `Timestamp`: the sign bit flipped (the memcmp is the signed
///   order),
/// - `Float`: the IEEE total order,
/// - `String` / `Binary`: the content (not the length first),
/// - `Reference`: (collection, doc id), escaped so the memcmp is the
///   tuple order,
/// - the rest: the raw payload (already in the value order).
///
/// A malformed key (a truncated payload) or an unknown tag gets the raw
/// bytes behind a 0xFF marker, so the order stays a strict total order:
/// the marker sorts the malformed keys after the well-formed ones, and
/// among themselves by their raw bytes.
fn order_bytes(raw: &[u8]) -> SmallVec<[u8; 32]> {
    let mut out = SmallVec::new();
    let Some(&tag) = raw.first() else {
        // No tag at all: the raw bytes (an empty key sorts first).
        out.extend_from_slice(raw);
        return out;
    };
    match tag {
        // Null / Bool / Map / Array / BlobLink: the payload is already in
        // the value order.
        0 | 1 | 8 | 9 | 11 => {
            out.push(tag);
            out.extend_from_slice(&raw[1..]);
        }
        // Int / Timestamp: the sign bit flipped.
        2 | 6 => match raw.get(1..9) {
            Some(p) => {
                out.push(tag);
                out.push(p[0] ^ 0x80);
                out.extend_from_slice(&p[1..]);
            }
            None => malformed_order(raw, &mut out),
        },
        // Float: the IEEE total order.
        3 => match raw.get(1..9) {
            Some(p) => {
                let bits = u64::from_be_bytes(p.try_into().expect("8 bytes"));
                out.push(tag);
                out.extend_from_slice(&total_order_bits(bits).to_be_bytes());
            }
            None => malformed_order(raw, &mut out),
        },
        // String / Binary: the content, not the length first.
        4 | 5 => {
            let len = u32::from_be_bytes(
                raw.get(1..5)
                    .and_then(|s| s.try_into().ok())
                    .unwrap_or([0; 4]),
            ) as usize;
            match raw.get(5..5 + len) {
                Some(content) => {
                    out.push(tag);
                    out.extend_from_slice(content);
                }
                None => malformed_order(raw, &mut out),
            }
        }
        // Reference: (collection, doc id).
        10 => match ref_parts(&raw[1..]) {
            Some((col, doc)) => {
                out.push(tag);
                push_escaped(&mut out, col);
                push_escaped(&mut out, doc);
            }
            None => malformed_order(raw, &mut out),
        },
        // Unknown tag: the raw bytes behind the marker.
        _ => malformed_order(raw, &mut out),
    }
    out
}

/// The raw bytes behind the 0xFF marker: the malformed keys sort after
/// the well-formed ones, and among themselves by their raw bytes.
fn malformed_order(raw: &[u8], out: &mut SmallVec<[u8; 32]>) {
    out.push(0xFF);
    out.extend_from_slice(raw);
}

/// The IEEE total order as a byte string: the `f64::total_cmp` transform
/// (the negative values are mirrored) with the sign bit flipped, so the
/// unsigned (byte) comparison is the signed one.
pub(crate) fn total_order_bits(bits: u64) -> u64 {
    let mut v = bits as i64;
    v ^= (((v >> 63) as u64) >> 1) as i64;
    (v as u64) ^ (1 << 63)
}

/// The (collection, doc id) of a Reference payload.
fn ref_parts(payload: &[u8]) -> Option<(&[u8], &[u8])> {
    let mut pos = 0;
    let col_len = *payload.get(pos)? as usize;
    pos += 1;
    let col = payload.get(pos..pos + col_len)?;
    pos += col_len;
    let doc_len = *payload.get(pos)? as usize;
    pos += 1;
    let doc = payload.get(pos..pos + doc_len)?;
    Some((col, doc))
}

/// The escaped text: a 0x00 becomes 0x00 0xFF, the end is 0x00 0x00. The
/// memcmp over two escaped texts is their lexicographic order.
fn push_escaped(out: &mut SmallVec<[u8; 32]>, text: &[u8]) {
    for &b in text {
        if b == 0 {
            out.push(0);
            out.push(0xFF);
        } else {
            out.push(b);
        }
    }
    out.push(0);
    out.push(0);
}

pub fn encode_scalar(value: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    encode_scalar_into(value, &mut out);
    out
}

/// ponytail: borrow-friendly form — encode into a caller-provided buffer
/// (e.g. a reused thread-local scratch) instead of allocating per call.
/// Byte-identical output to `encode_scalar`.
pub fn encode_scalar_into(value: &Value, out: &mut Vec<u8>) {
    match value {
        Value::Null => out.push(0),
        Value::Bool(v) => { out.push(1); out.push(*v as u8); }
        Value::Int(v) => {
            out.push(2);
            out.extend(v.to_be_bytes());
        }
        Value::Float(v) => {
            out.push(3);
            out.extend(v.to_bits().to_be_bytes());
        }
        Value::String(v) => encode_str_scalar_into(v, out),
        Value::Binary(v) => {
            out.push(5);
            out.extend((v.len() as u32).to_be_bytes());
            out.extend(v);
        }
        Value::Timestamp(v) => {
            out.push(6);
            out.extend(v.to_be_bytes());
        }
        Value::ServerTimestamp => out.push(0), // Fallback to Null
        Value::Map(_) => out.push(8),
        Value::Array(_) => out.push(9),
        Value::Reference { collection, doc_id } => {
            out.reserve(1 + 1 + collection.len() + 1 + doc_id.len());
            out.push(10); // Tag 10
            out.push(collection.len() as u8);
            out.extend_from_slice(collection.as_bytes());
            out.push(doc_id.len() as u8);
            out.extend_from_slice(doc_id.as_bytes());
        }
        Value::BlobLink { offset, len } => {
            out.push(11); // Tag 11
            out.extend_from_slice(&offset.to_be_bytes());
            out.extend_from_slice(&len.to_be_bytes());
        }
    }
}

/// String scalar encoding shared by `encode_scalar_into` and the id fast
/// path in index maintenance (avoids building a temp `Value::String`).
pub fn encode_str_scalar_into(s: &str, out: &mut Vec<u8>) {
    out.push(4);
    out.extend((s.len() as u32).to_be_bytes());
    out.extend(s.as_bytes());
}

/// Borrowed fast path: encode a stored (tag, value-bytes) pair straight
/// into a secondary-index key, byte-identical to decoding then calling
/// `encode_scalar_into`. Returns false on truncated/exotic input — the
/// caller falls back to the owned path (same outcome, never a wrong key).
pub fn encode_raw_scalar(tag: u8, data: &[u8], out: &mut Vec<u8>) -> bool {
    match tag {
        0xC0 => out.push(0),
        0xC1 => out.push(0), // ServerTimestamp falls back to Null, like owned
        0xC2 => out.extend_from_slice(&[1, 1]),
        0xC3 => out.extend_from_slice(&[1, 0]),
        _ if (tag & 0xF0) == 0x10 => {
            out.push(2);
            out.extend(((tag & 0x0F) as i64).to_be_bytes());
        }
        _ if (tag & 0xF8) == 0x40 => {
            let len = (tag & 0x07) as usize;
            let s = match data.get(..len) {
                Some(s) => s,
                None => return false,
            };
            // Same strictness as owned decode: invalid UTF-8 rejects.
            if std::str::from_utf8(s).is_err() {
                return false;
            }
            out.push(4);
            out.extend((s.len() as u32).to_be_bytes());
            out.extend_from_slice(s);
        }
        3 | 7 => {
            let mut p = 4;
            let raw = match crate::util::varint::decode_varint(data, &mut p) {
                Some(v) => v,
                None => return false,
            };
            let v = crate::util::varint::zigzag_decode(raw);
            out.push(if tag == 3 { 2 } else { 6 });
            out.extend(v.to_be_bytes());
        }
        4 => {
            let b: [u8; 8] = match data.get(4..12).and_then(|s| <[u8; 8]>::try_from(s).ok()) {
                Some(b) => b,
                None => return false,
            };
            // from_le storage then to_be key matches the owned roundtrip.
            out.push(3);
            out.extend(f64::from_le_bytes(b).to_bits().to_be_bytes());
        }
        5 | 6 => {
            let v_len = match data.get(..4) {
                Some(h) => u32::from_le_bytes([h[0], h[1], h[2], h[3]]) as usize,
                None => return false,
            };
            let body = match data.get(4..4 + v_len) {
                Some(s) => s,
                None => return false,
            };
            if tag == 5 && std::str::from_utf8(body).is_err() {
                return false;
            }
            out.push(if tag == 5 { 4 } else { 5 });
            out.extend((body.len() as u32).to_be_bytes());
            out.extend_from_slice(body);
        }
        8 | 9 => {
            // Compound values decode recursively; mirroring that walk
            // here would reimplement decode_value, so fall back to owned
            // (same outcome, rare in secondary indexes).
            return false;
        }
        10 => {
            let mut p = 4;
            let c_len = match data.get(p).copied() {
                Some(v) => v as usize,
                None => return false,
            };
            p += 1;
            let col = match data.get(p..p + c_len) {
                Some(s) => s,
                None => return false,
            };
            p += c_len;
            let d_len = match data.get(p).copied() {
                Some(v) => v as usize,
                None => return false,
            };
            p += 1;
            let doc = match data.get(p..p + d_len) {
                Some(s) => s,
                None => return false,
            };
            if std::str::from_utf8(col).is_err() || std::str::from_utf8(doc).is_err() {
                return false;
            }
            if col.len() > 255 || doc.len() > 255 {
                return false;
            }
            out.push(10);
            out.push(col.len() as u8);
            out.extend_from_slice(col);
            out.push(doc.len() as u8);
            out.extend_from_slice(doc);
        }
        11 => {
            let (off, len) = match (data.get(4..12), data.get(12..16)) {
                (Some(o), Some(l)) => (o, l),
                _ => return false,
            };
            out.push(11);
            out.extend_from_slice(&u64::from_le_bytes(off.try_into().unwrap()).to_be_bytes());
            out.extend_from_slice(&u32::from_le_bytes(len.try_into().unwrap()).to_be_bytes());
        }
        _ => {
            // Unknown tag decodes to Null in owned (catch-all arm).
            out.push(0);
        }
    }
    true
}

pub fn decode_scalar_as_f64(bytes: &[u8]) -> Option<f64> {
    let tag = *bytes.first()?;
    match tag {
        2 => { // Int
            let b: [u8; 8] = bytes.get(1..9)?.try_into().ok()?;
            Some(i64::from_be_bytes(b) as f64)
        }
        3 => { // Float
            let b: [u8; 8] = bytes.get(1..9)?.try_into().ok()?;
            Some(f64::from_bits(u64::from_be_bytes(b)))
        }
        _ => None
    }
}

/// Decode a secondary-index key back into its value - the mirror of
/// `encode_scalar_into`.
///
/// The Map/Array keys are a bare type tag (the index does not carry their
/// contents), and a truncated or unknown key decodes to `None`: the caller
/// falls back instead of guessing a value.
pub fn decode_scalar(bytes: &[u8]) -> Option<Value> {
    let (&tag, rest) = bytes.split_first()?;
    match tag {
        0 => Some(Value::Null),
        1 => match rest.first()? {
            0 => Some(Value::Bool(false)),
            1 => Some(Value::Bool(true)),
            _ => None,
        },
        2 => Some(Value::Int(i64::from_be_bytes(rest.get(..8)?.try_into().ok()?))),
        3 => Some(Value::Float(f64::from_bits(u64::from_be_bytes(
            rest.get(..8)?.try_into().ok()?,
        )))),
        4 => {
            let len = u32::from_be_bytes(rest.get(..4)?.try_into().ok()?) as usize;
            let s = rest.get(4..4 + len)?;
            Some(Value::String(std::str::from_utf8(s).ok()?.to_string()))
        }
        5 => {
            let len = u32::from_be_bytes(rest.get(..4)?.try_into().ok()?) as usize;
            Some(Value::Binary(rest.get(4..4 + len)?.to_vec()))
        }
        6 => Some(Value::Timestamp(i64::from_be_bytes(rest.get(..8)?.try_into().ok()?))),
        10 => {
            let coll_len = *rest.first()? as usize;
            let coll = rest.get(1..1 + coll_len)?;
            let rest = rest.get(1 + coll_len..)?;
            let id_len = *rest.first()? as usize;
            let doc_id = rest.get(1..1 + id_len)?;
            Some(Value::Reference {
                collection: std::str::from_utf8(coll).ok()?.to_string(),
                doc_id: std::str::from_utf8(doc_id).ok()?.to_string(),
            })
        }
        11 => {
            let offset = u64::from_be_bytes(rest.get(..8)?.try_into().ok()?);
            let len = u32::from_be_bytes(rest.get(8..12)?.try_into().ok()?);
            Some(Value::BlobLink { offset, len })
        }
        // 8 (Map) and 9 (Array) carry a bare tag - their contents are not
        // in the key. 7 is unused.
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::hako_doc::decode_value;

    /// Borrowed encoding must equal owned decode-then-encode for every
    /// scalar shape, and both must fail together on truncations.
    fn assert_equiv(tag: u8, data: &[u8]) {
        let mut raw_out = Vec::new();
        let raw_ok = encode_raw_scalar(tag, data, &mut raw_out);
        let owned = decode_value(tag, data);
        match owned {
            Some(v) => {
                assert!(raw_ok, "raw must succeed where owned does (tag {tag})");
                let mut owned_out = Vec::new();
                encode_scalar_into(&v, &mut owned_out);
                assert_eq!(raw_out, owned_out, "byte-identical keys (tag {tag})");
            }
            None => assert!(!raw_ok, "raw must fail where owned does (tag {tag})"),
        }
    }

    #[test]
    fn raw_scalar_matches_owned_across_shapes() {
        // Null / bool / small ints / short strings.
        assert_equiv(0xC0, &[]);
        assert_equiv(0xC2, &[]);
        assert_equiv(0xC3, &[]);
        assert_equiv(0x10, &[]);
        assert_equiv(0x1F, &[]);
        assert_equiv(0x40, &[]);
        assert_equiv(0x47, b"1234567");
        // Varint int / timestamp (zigzag of 7 / -3).
        assert_equiv(3, &[14, 0, 0, 0]);
        assert_equiv(7, &[5, 0, 0, 0]);
        // Float 1.5le, strings, binary.
        let mut f = vec![0u8, 0, 0, 0];
        f.extend_from_slice(&1.5f64.to_le_bytes());
        assert_equiv(4, &f);
        let mut s = vec![3u8, 0, 0, 0];
        s.extend_from_slice(b"abc");
        assert_equiv(5, &s);
        let mut b = vec![2u8, 0, 0, 0];
        b.extend_from_slice(b"hi");
        assert_equiv(6, &b);
        // Map / array fall back (see encoder).
        assert_equiv(8, &[]);
        assert_equiv(9, &[]);
        // Reference col/id, bloblink.
        let mut r = vec![0u8, 0, 0, 0, 2u8];
        r.extend_from_slice(b"co");
        r.push(3u8);
        r.extend_from_slice(b"doc");
        assert_equiv(10, &r);
        let mut bl = vec![0u8, 0, 0, 0];
        bl.extend_from_slice(&9u64.to_le_bytes());
        bl.extend_from_slice(&4u32.to_le_bytes());
        assert_equiv(11, &bl);
        // Truncation sweep: both sides fail together at every length.
        let full = s.clone();
        for n in 0..full.len() {
            assert_equiv(5, &full[..n]);
        }
        for n in 0..bl.len() {
            assert_equiv(11, &bl[..n]);
        }
        for n in 0..r.len() {
            assert_equiv(10, &r[..n]);
        }
        assert_equiv(0x47, b"12");
        // Unknown tag falls back.
        assert_equiv(0xFF, b"zzz");
    }

    /// The order bytes are the VALUE order (#472): the memcmp over them
    /// is the comparison a caller expects, whatever the encoding did.
    #[test]
    fn the_order_bytes_are_the_value_order() {
        let key = |v: Value| IndexKey::from_bytes(&encode_scalar(&v));

        // The Int: signed (the raw bytes put the negatives last).
        assert!(key(Value::Int(-10)) < key(Value::Int(-1)));
        assert!(key(Value::Int(-1)) < key(Value::Int(0)));
        assert!(key(Value::Int(0)) < key(Value::Int(1)));
        // The Timestamp: signed, like the Int.
        assert!(key(Value::Timestamp(-1)) < key(Value::Timestamp(1)));
        // The Float: the IEEE total order (the NaNs included).
        assert!(key(Value::Float(-1.5)) < key(Value::Float(-0.0)));
        assert!(key(Value::Float(-0.0)) < key(Value::Float(0.0)));
        assert!(key(Value::Float(0.0)) < key(Value::Float(1.5)));
        assert!(key(Value::Float(f64::from_bits(0xfff8000000000000)))
            < key(Value::Float(f64::NAN)));
        assert!(key(Value::Float(f64::NAN))
            < key(Value::Float(f64::from_bits(0x7ff8000000000001))));
        // The String: by content, not by length first.
        assert!(key(Value::String("a".into())) < key(Value::String("aa".into())));
        assert!(key(Value::String("aa".into())) < key(Value::String("b".into())));
        assert!(key(Value::String("b".into())) < key(Value::String("z".into())));
        assert!(key(Value::String("aa".into())) < key(Value::String("z".into())));
        // The Binary: by content, too.
        assert!(key(Value::Binary(vec![1])) < key(Value::Binary(vec![1, 0])));
        assert!(key(Value::Binary(vec![1, 0])) < key(Value::Binary(vec![2])));
        // The Reference: (collection, doc id).
        let r = |c: &str, d: &str| {
            key(Value::Reference {
                collection: c.into(),
                doc_id: d.into(),
            })
        };
        assert!(r("a", "z") < r("aa", "a"));
        assert!(r("aa", "a") < r("b", "a"));
        assert!(r("c", "a") < r("c", "b"));
        // The type tag still groups the types.
        assert!(key(Value::Null) < key(Value::Bool(false)));
        assert!(key(Value::Bool(true)) < key(Value::Int(0)));
        assert!(key(Value::Int(0)) < key(Value::Float(0.0)));
        assert!(key(Value::Float(0.0)) < key(Value::String(String::new())));
        // The BlobLink: (offset, len).
        assert!(key(Value::BlobLink { offset: 1, len: 0 })
            < key(Value::BlobLink { offset: 2, len: 0 }));
    }

    /// The persisted bytes are the OLD ones: the payload is the same byte
    /// string the encoder writes, so a snapshot written by the old build
    /// loads (and writes back) unchanged.
    #[test]
    fn the_persisted_bytes_are_unchanged() {
        let raw = encode_scalar(&Value::String("mango".into()));
        let key = IndexKey::from_bytes(&raw);
        // The serialized key is the raw payload (serde writes the newtype
        // field as its inner value).
        let bytes = bincode::serialize(&key).expect("serialize");
        let old: Vec<u8> = bincode::serialize(&raw).expect("serialize the raw");
        assert_eq!(bytes, old, "the persisted key bytes must not change");
        // And the load path rebuilds the order bytes.
        let back: IndexKey = bincode::deserialize(&bytes).expect("deserialize");
        assert_eq!(back, key);
        assert_eq!(back.as_bytes(), raw.as_slice());
    }

    /// A malformed key (a truncated payload) must not break the order:
    /// it sorts after the well-formed keys, and the map still holds it.
    #[test]
    fn a_malformed_key_sorts_last() {
        let good = IndexKey::from_bytes(&encode_scalar(&Value::Int(1)));
        let bad = IndexKey::from_bytes(&[2u8, 0, 0]);
        assert!(good < bad, "a malformed key sorts after the well-formed ones");
    }

    /// The key decoder is the mirror of the key encoder: every scalar shape
    /// survives the round trip, and a truncated key never decodes to a
    /// value (the caller falls back).
    #[test]
    fn decode_scalar_round_trips() {
        let shapes = vec![
            Value::Null,
            Value::Bool(false),
            Value::Bool(true),
            Value::Int(-42),
            Value::Float(1.5),
            Value::String("t01".into()),
            Value::Binary(vec![1, 2, 3]),
            Value::Timestamp(1234),
            Value::Reference {
                collection: "c".into(),
                doc_id: "d".into(),
            },
            Value::BlobLink { offset: 9, len: 4 },
        ];
        for v in shapes {
            let key = encode_scalar(&v);
            assert_eq!(decode_scalar(&key), Some(v.clone()), "round trip: {v:?}");
            for n in 0..key.len() {
                assert!(
                    decode_scalar(&key[..n]).is_none(),
                    "a truncated key must not decode: {v:?} at {n}"
                );
            }
        }
        // The Map/Array keys carry only a type tag: no value, no decode.
        assert_eq!(decode_scalar(&encode_scalar(&Value::Map(vec![]))), None);
        assert_eq!(decode_scalar(&encode_scalar(&Value::Array(vec![]))), None);
    }
}

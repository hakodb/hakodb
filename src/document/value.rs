use std::cmp::Ordering;
use std::sync::Arc;

/// A value stored in a document field.
///
/// Most fields are scalars, arrays, or maps. `Reference` is the link type:
/// it points at `collection/doc_id` in the same database and is followed by
/// the graph traversals and resolved by [`crate::engine::Hako::get_by_reference`].
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
pub enum Value {
    /// Explicit null.
    Null,
    /// Boolean.
    Bool(bool),
    /// Signed 64-bit integer.
    Int(i64),
    /// IEEE-754 double.
    Float(f64),
    /// UTF-8 string.
    String(String),
    /// Raw bytes. Embeddings are stored as little-endian `f32` in this variant.
    Binary(Vec<u8>),
    /// Pointer into the blob store, produced when a large binary is offloaded.
    BlobLink { offset: u64, len: u32 },
    /// Link to another document: `collection` + its `doc_id`.
    ///
    /// ```
    /// use hakodb::document::value::Value;
    ///
    /// let reference = Value::Reference {
    ///     collection: "authors".into(),
    ///     doc_id: "a1".into(),
    /// };
    /// assert_eq!(reference.to_json()["__ref__"], "authors/a1");
    /// ```
    Reference { collection: String, doc_id: String },
    /// Timestamp in microseconds since the Unix epoch.
    Timestamp(i64),
    /// Server-assigned timestamp, filled in at write time.
    ServerTimestamp,
    // Map(Vec<(String, Value)>),
    /// Nested object with insertion-ordered keys.
    Map(#[serde(with = "serde_arc_str_map")] Vec<(Arc<str>, Value)>),
    /// Ordered list of values.
    Array(Vec<Value>),
}

impl Value {
    /// Internal weight to allow sorting different types against each other.
    pub(crate) fn type_weight(&self) -> u8 {
        match self {
            Value::Null => 0,
            Value::Bool(_) => 1,
            Value::Int(_) | Value::Float(_) => 2, // Numbers sort together
            Value::Timestamp(_) => 3,
            Value::String(_) => 4,
            Value::Binary(_) | Value::BlobLink { .. } => 5,
            Value::Reference { .. } => 6,
            Value::Array(_) => 7,
            Value::Map(_) => 8,
            Value::ServerTimestamp => 9,
        }
    }

    /// Convert to JSON for FFI and SDK boundaries.
    ///
    /// `Reference` becomes `{"__ref__":"collection/id"}`, `Binary` becomes an
    /// array of numbers, and `BlobLink` becomes `{"__blob__":{...}}`. JSON
    /// results therefore do not carry a separate document id.
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            Value::Null | Value::ServerTimestamp => serde_json::Value::Null,
            Value::Bool(b) => serde_json::Value::Bool(*b),
            Value::Int(i) => serde_json::Value::Number((*i).into()),
            Value::Float(f) => serde_json::Number::from_f64(*f)
                .map(serde_json::Value::Number)
                .unwrap_or(serde_json::Value::Null),
            Value::String(s) => serde_json::Value::String(s.clone()),
            Value::Binary(bytes) => serde_json::Value::Array(
                bytes.iter().map(|b| serde_json::Value::Number((*b as u64).into())).collect()
            ),
            Value::Timestamp(micros) => serde_json::Value::Number((*micros).into()),
            Value::Reference { collection, doc_id } => {
                let mut map = serde_json::Map::new();
                map.insert("__ref__".to_string(), serde_json::Value::String(format!("{collection}/{doc_id}")));
                serde_json::Value::Object(map)
            }
            Value::BlobLink { offset, len } => {
                let mut map = serde_json::Map::new();
                let mut meta = serde_json::Map::new();
                meta.insert("offset".to_string(), (*offset).into());
                meta.insert("len".to_string(), (*len).into());
                map.insert("__blob__".to_string(), serde_json::Value::Object(meta));
                serde_json::Value::Object(map)
            }
            Value::Map(fields) => {
                let mut map = serde_json::Map::new();
                for (k, v) in fields {
                    map.insert(k.to_string(), v.to_json());
                }
                serde_json::Value::Object(map)
            }
            Value::Array(values) => {
                serde_json::Value::Array(values.iter().map(|v| v.to_json()).collect())
            }
        }
    }

    /// Parse JSON into a value, recognising `__ref__` and `__blob__` markers.
    ///
    /// The reference path is split at the first `/`, so ids containing `/` are
    /// not supported through this route; use `Value::Reference` directly.
    ///
    /// ```
    /// use hakodb::document::value::Value;
    ///
    /// let value = Value::from_json(serde_json::json!({"__ref__": "users/u1"})).unwrap();
    /// assert!(matches!(value, Value::Reference { .. }));
    /// ```
    pub fn from_json(json: serde_json::Value) -> std::result::Result<Self, String> {
        match json {
            serde_json::Value::Null => Ok(Value::Null),
            serde_json::Value::Bool(b) => Ok(Value::Bool(b)),
            serde_json::Value::Number(n) => {
                if let Some(i) = n.as_i64() { Ok(Value::Int(i)) }
                else { Ok(Value::Float(n.as_f64().unwrap_or(0.0))) }
            }
            serde_json::Value::String(s) => Ok(Value::String(s)),
            serde_json::Value::Array(arr) => {
                let mut values = Vec::with_capacity(arr.len());
                for val in arr { values.push(Value::from_json(val)?); }
                Ok(Value::Array(values))
            }
            serde_json::Value::Object(obj) => {
                // Handle References
                if let Some(serde_json::Value::String(path)) = obj.get("__ref__") {
                    if let Some((col, id)) = path.split_once('/') {
                        return Ok(Value::Reference {
                            collection: col.to_string(),
                            doc_id: id.to_string(),
                        });
                    }
                }
                // Handle Blobs
                if let Some(serde_json::Value::Object(meta)) = obj.get("__blob__") {
                    let offset = meta.get("offset").and_then(|o| o.as_u64()).unwrap_or(0);
                    let len = meta.get("len").and_then(|l| l.as_u64()).unwrap_or(0) as u32;
                    return Ok(Value::BlobLink { offset, len });
                }
                // Handle Maps
                let mut map = Vec::with_capacity(obj.len());
                for (k, v) in obj {
                    map.push((Arc::from(k.as_str()), Value::from_json(v)?));
                }
                Ok(Value::Map(map))
            }
        }
    }

    pub fn len_bytes(&self) -> usize {
        match self {
            Value::String(s) => s.len(),
            Value::Binary(b) => b.len(),
            _ => 0,
        }
    }
}

// Ensure PartialEq matches the logic in Ord
impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Value::Null, Value::Null) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Int(a), Value::Int(b)) => a == b,
            (Value::Float(a), Value::Float(b)) => a.to_bits() == b.to_bits(),
            (Value::Int(a), Value::Float(b)) => (*a as f64) == *b,
            (Value::Float(a), Value::Int(b)) => *a == (*b as f64),
            (Value::String(a), Value::String(b)) => a == b,
            (Value::Binary(a), Value::Binary(b)) => a == b,
            (Value::Array(a), Value::Array(b)) => a == b,
            (Value::Reference { collection: a, doc_id: ad }, Value::Reference { collection: b, doc_id: bd }) => {
                a == b && ad == bd
            }
            (Value::BlobLink { offset: a, len: al }, Value::BlobLink { offset: b, len: bl }) => a == b && al == bl,
            (Value::Binary(_a), Value::BlobLink { .. }) => false,
            (Value::Timestamp(a), Value::Timestamp(b)) => a == b,
            (Value::Map(a), Value::Map(b)) => a == b,
            (Value::ServerTimestamp, Value::ServerTimestamp) => true,
            _ => false,
        }
    }
}

impl Eq for Value {}

// Add this module at the bottom of src/document/value.rs
mod serde_arc_str_map {
    use super::*;
    use serde::{Serializer, Deserializer, Deserialize}; // <--- ADD THIS

    pub fn serialize<S>(vec: &[(Arc<str>, Value)], s: S) -> Result<S::Ok, S::Error> where S: Serializer {
        use serde::ser::SerializeSeq;
        let mut seq = s.serialize_seq(Some(vec.len()))?;
        for (k, v) in vec { seq.serialize_element(&(k.to_string(), v))? }
        seq.end()
    }
    pub fn deserialize<'de, D>(d: D) -> Result<Vec<(Arc<str>, Value)>, D::Error> where D: Deserializer<'de> {
        let raw: Vec<(String, Value)> = Deserialize::deserialize(d)?;
        Ok(raw.into_iter().map(|(k, v)| (Arc::from(k), v)).collect())
    }
}

impl PartialOrd for Value {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Value {
    fn cmp(&self, other: &Self) -> Ordering {
        let w1 = self.type_weight();
        let w2 = other.type_weight();

        if w1 != w2 {
            return w1.cmp(&w2);
        }

        match (self, other) {
            (Value::Null, Value::Null) => Ordering::Equal,
            (Value::Bool(a), Value::Bool(b)) => a.cmp(b),
            
            // Numeric comparison (cross-type support)
            (Value::Int(a), Value::Int(b)) => a.cmp(b),
            (Value::Float(a), Value::Float(b)) => a.total_cmp(b),
            (Value::Int(a), Value::Float(b)) => (*a as f64).total_cmp(b),
            (Value::Float(a), Value::Int(b)) => a.total_cmp(&(*b as f64)),

            (Value::String(a), Value::String(b)) => a.cmp(b),
            (Value::Binary(a), Value::Binary(b)) => a.cmp(b),
            (Value::Timestamp(a), Value::Timestamp(b)) => a.cmp(b),
            
            (Value::Reference { collection: c1, doc_id: i1 }, Value::Reference { collection: c2, doc_id: i2 }) => {
                c1.cmp(c2).then(i1.cmp(i2))
            }
            
            (Value::Map(a), Value::Map(b)) => {
                // Compare Map lengths, then lexicographically by fields
                let res = a.len().cmp(&b.len());
                if res != Ordering::Equal { return res; }
                for ((k1, v1), (k2, v2)) in a.iter().zip(b.iter()) {
                    // HELP THE COMPILER WITH TYPES
                    let k_cmp = k1.as_ref().cmp(k2.as_ref());
                    if k_cmp != Ordering::Equal { return k_cmp; }
                    let v_cmp = v1.cmp(v2);
                    if v_cmp != Ordering::Equal { return v_cmp; }
                }
                Ordering::Equal
            }

            (Value::Array(a), Value::Array(b)) => {
                let res = a.len().cmp(&b.len());
                if res != Ordering::Equal { return res; }
                a.cmp(b) // Lexicographical comparison of elements
            }
            
            (Value::ServerTimestamp, Value::ServerTimestamp) => Ordering::Equal,
            _ => Ordering::Equal,
        }
    }
}
// --- hakodb#71 F6: prefix-path projection -------------------------------
// A projection path may descend with dots (profile.city). Pruning keeps
// only the selected subtrees and is leaf-preserving: when a path cannot
// descend (the value is not a Map), the value is kept as-is rather than
// dropped — returning nothing would hide data. Fields absent under a
// selected prefix are simply omitted (an empty Map is left behind), and
// arrays prune every element with the same relative path.

/// Prune alue down to the subtrees named by paths, where every path is
/// a *relative* non-empty segment list.
pub fn prune_value(value: &Value, paths: &[Vec<&str>]) -> Value {
    if paths.is_empty() {
        return value.clone();
    }
    match value {
        Value::Map(entries) => {
            let mut out: Vec<(std::sync::Arc<str>, Value)> = Vec::new();
            for (k, v) in entries {
                let mut subs: Vec<Vec<&str>> = Vec::new();
                let mut whole = false;
                for p in paths {
                    match p.first() {
                        Some(seg) if *seg == k.as_ref() => {
                            if p.len() == 1 {
                                whole = true;
                                break;
                            }
                            subs.push(p[1..].to_vec());
                        }
                        _ => {}
                    }
                }
                if whole {
                    out.push((k.clone(), v.clone()));
                } else if !subs.is_empty() {
                    out.push((k.clone(), prune_value(v, &subs)));
                }
            }
            Value::Map(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(|i| prune_value(i, paths)).collect()),
        other => other.clone(),
    }
}

/// The value a dotted path names inside a Map value (Map-only descent,
/// fail-closed on a miss) - the same shape as
/// [`crate::document::hako_doc::HakoDoc::get_path`], for a value that is
/// already decoded.
pub(crate) fn value_at_path<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cur = value;
    for seg in path.split('.') {
        if seg.is_empty() {
            return None;
        }
        cur = match cur {
            Value::Map(m) => m.iter().find(|(k, _)| k.as_ref() == seg).map(|(_, v)| v)?,
            _ => return None,
        };
    }
    Some(cur)
}

/// How a projection selects one top-level field.
enum Projection<'a> {
    /// The projection names the field outright: the value is kept as-is.
    Whole,
    /// The projection does not select the field.
    Absent,
    /// The projection selects nested paths inside the field.
    Nested(Vec<Vec<&'a str>>),
}

/// Resolve a top-level field against the projection.
///
/// ponytail: a projection without dotted paths is the common case; it is
/// decided by plain name compares, so the per-field `split('.')` walk (and
/// its char searcher) is skipped.
fn projection_shape<'a>(projection: &'a [String], key: &str) -> Projection<'a> {
    if plain_projection(projection) {
        // Every entry is a plain field name, so a literal match is a
        // whole-field selection.
        return if projection.iter().any(|p| p == key) {
            Projection::Whole
        } else {
            Projection::Absent
        };
    }
    let mut subs: Vec<Vec<&str>> = Vec::new();
    for p in projection {
        let mut segs = p.split('.');
        if segs.next() != Some(key) {
            continue;
        }
        let rest: Vec<&str> = segs.collect();
        if rest.is_empty() {
            return Projection::Whole;
        }
        if rest.iter().any(|s| s.is_empty()) {
            continue; // malformed path selects nothing
        }
        subs.push(rest);
    }
    if subs.is_empty() {
        Projection::Absent
    } else {
        Projection::Nested(subs)
    }
}

/// Prune the value of top-level key for a full dotted projection.
/// None means the key is not selected at all.
pub fn prune_field_value(value: &Value, projection: &[String], key: &str) -> Option<Value> {
    match projection_shape(projection, key) {
        Projection::Whole => Some(value.clone()),
        Projection::Absent => None,
        Projection::Nested(subs) => Some(prune_value(value, &subs)),
    }
}

/// Owned sibling of [`prune_field_value`]: a whole-field selection moves the
/// value instead of cloning it (one copy + one free per field per row).
pub(crate) fn prune_field_value_owned(
    value: Value,
    projection: &[String],
    key: &str,
) -> Option<Value> {
    match projection_shape(projection, key) {
        Projection::Whole => Some(value),
        Projection::Absent => None,
        Projection::Nested(subs) => Some(prune_value(&value, &subs)),
    }
}

/// True when the projection names plain fields only (no dotted paths).
///
/// ponytail: the shape does not change from row to row, so it is decided
/// once per query. The byte scan beats `str::contains` (a memchr call per
/// entry).
pub(crate) fn plain_projection(projection: &[String]) -> bool {
    projection
        .iter()
        .all(|p| !p.as_bytes().contains(&b'.'))
}

/// Prune a document's fields to the projection, in place.
///
/// ponytail: a plain projection only DROPS fields, so the selected ones stay
/// where they are — no rebuild, no second vector (one alloc + one free per
/// row). A dotted projection rebuilds, because the nested value changes.
pub(crate) fn prune_fields_owned(
    fields: &mut Vec<(Arc<str>, Value)>,
    projection: &[String],
) {
    if projection.is_empty() {
        // Same contract as `prune_field_value`: an empty projection selects
        // nothing, so every field goes.
        fields.clear();
        return;
    }
    if plain_projection(projection) {
        fields.retain(|(field, _)| projection.iter().any(|p| p.as_str() == field.as_ref()));
        return;
    }
    let kept: Vec<(Arc<str>, Value)> = fields
        .drain(..)
        .filter_map(|(field, value)| {
            prune_field_value_owned(value, projection, &field).map(|v| (field, v))
        })
        .collect();
    *fields = kept;
}

/// Top-level field names a projection needs decoded (prefix segments).
pub fn projection_prefixes(projection: &[String]) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::with_capacity(projection.len());
    for p in projection {
        if let Some(first) = p.split('.').next() {
            if !first.is_empty() && !out.contains(&first) {
                out.push(first);
            }
        }
    }
    out
}

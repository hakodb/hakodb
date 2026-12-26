//! The distinct de-dup (issue #675).
//!
//! The engine's DISTINCT capability: a query keeps **one** row per
//! distinct key - the first occurrence's values, in the engine's own row
//! order (the de-dup never reorders what survives).
//!
//! The de-dup runs over the whole matching set and the page is cut after
//! it (the SQL rule: `LIMIT` counts distinct rows), so the plan carries
//! no page (see `QueryPlanner::make_plan`).
//!
//! shortcut: the de-dup materializes the matching rows before it (no
//! index fast path - a distinct over an indexed field reads the rows and
//! de-dups them in the engine); upgrade when a measurement says the
//! index-side de-dup matters.

use crate::document::hako_doc::HakoDoc;
use crate::document::value::Value;
use crate::error::HakoError;
use std::collections::HashSet;
use std::sync::Arc;

/// The de-dup's key-set cap (#675): the key set grows with the number of
/// distinct values and the engine has no query-memory budget - past the
/// cap the query **fails loudly** (never a wrong answer). The same shape
/// as the group cap (#600).
pub(crate) const MAX_DISTINCT_COUNT: usize = 1_000_000;

/// The error the cap raises: a loud failure with the way out.
fn too_many_distincts(max: usize) -> HakoError {
    HakoError::QueryError(format!(
        "distinct query: too many distinct values (> {max}); narrow the query \
         or de-duplicate on a lower-cardinality field"
    ))
}

/// The canonical key of one value.
///
/// Every shape is covered, and the **type** is part of the key: `Int(1)`
/// and `Float(1.0)` are different keys (the engine says so instead of
/// guessing), and a binary never collides with an array of numbers.
pub(crate) fn encode_value(value: &Value, out: &mut Vec<u8>) {
    match value {
        Value::Null => out.push(0),
        Value::Bool(b) => {
            out.push(1);
            out.push(*b as u8);
        }
        Value::Int(i) => {
            out.push(2);
            out.extend_from_slice(&i.to_be_bytes());
        }
        Value::Float(f) => {
            out.push(3);
            out.extend_from_slice(&f.to_bits().to_be_bytes());
        }
        Value::String(s) => {
            out.push(4);
            out.extend_from_slice(&(s.len() as u32).to_be_bytes());
            out.extend_from_slice(s.as_bytes());
        }
        Value::Binary(b) => {
            out.push(5);
            out.extend_from_slice(&(b.len() as u32).to_be_bytes());
            out.extend_from_slice(b);
        }
        Value::Timestamp(t) => {
            out.push(6);
            out.extend_from_slice(&t.to_be_bytes());
        }
        Value::ServerTimestamp => out.push(7),
        Value::Map(fields) => {
            out.push(8);
            out.extend_from_slice(&(fields.len() as u32).to_be_bytes());
            // The map's entries are sorted by name: two documents that hold
            // the same entries in a different order are the same value.
            let mut entries: Vec<&(Arc<str>, Value)> = fields.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            for (name, value) in entries {
                out.extend_from_slice(&(name.len() as u32).to_be_bytes());
                out.extend_from_slice(name.as_bytes());
                encode_value(value, out);
            }
        }
        Value::Array(items) => {
            out.push(9);
            out.extend_from_slice(&(items.len() as u32).to_be_bytes());
            for item in items {
                encode_value(item, out);
            }
        }
        Value::Reference { collection, doc_id } => {
            out.push(10);
            out.extend_from_slice(&(collection.len() as u32).to_be_bytes());
            out.extend_from_slice(collection.as_bytes());
            out.extend_from_slice(&(doc_id.len() as u32).to_be_bytes());
            out.extend_from_slice(doc_id.as_bytes());
        }
        Value::BlobLink { offset, len } => {
            out.push(11);
            out.extend_from_slice(&offset.to_be_bytes());
            out.extend_from_slice(&len.to_be_bytes());
        }
    }
}

/// The key of one row: the distinct fields' values, in the fields' order.
///
/// `id` is the row's own id (the engine's pseudo-field, like the
/// `ORDER BY`'s); every other field is the row's own (a dotted path
/// descends into the maps). A field the row does not carry is **absent**
/// - the SQL rule: the missing value is one group of its own.
fn field_key(
    id: &str,
    value_of: impl Fn(&str) -> Option<Value>,
    fields: &[String],
) -> Vec<u8> {
    let mut out = Vec::new();
    for field in fields {
        let value = if field == "id" {
            Some(Value::String(id.to_string()))
        } else {
            value_of(field)
        };
        let mut encoded = Vec::new();
        encode_value(&value.unwrap_or(Value::Null), &mut encoded);
        // The length prefix: two fields' keys must not run into each other.
        out.extend_from_slice(&(encoded.len() as u32).to_be_bytes());
        out.extend_from_slice(&encoded);
    }
    out
}

/// The row key of a decoded document.
pub(crate) fn doc_key(id: &str, doc: &HakoDoc, fields: &[String]) -> Vec<u8> {
    field_key(id, |field| doc.get_path(field).cloned(), fields)
}

/// The row key of a projected row (the pairs the projected lane returns).
pub(crate) fn projected_key(id: &str, row: &[(String, Value)], fields: &[String]) -> Vec<u8> {
    field_key(id, |field| projected_value_of(row, field), fields)
}

/// The value of a field in a projected row.
///
/// The projected row carries the **top-level** fields - a nested value is
/// pruned, not split (the projection names `profile.score`, the row holds
/// `profile`) - so a dotted path descends into the row's map, the same
/// rule the document path's `get_path` uses.
fn projected_value_of(row: &[(String, Value)], field: &str) -> Option<Value> {
    if let Some((_, value)) = row.iter().find(|(name, _)| name == field) {
        return Some(value.clone());
    }
    let (head, rest) = field.split_once('.')?;
    let (_, value) = row.iter().find(|(name, _)| name == head)?;
    let mut current = value.clone();
    for segment in rest.split('.') {
        current = match current {
            Value::Map(fields) => {
                let (_, value) = fields
                    .iter()
                    .find(|(name, _)| name.as_ref() == segment)?;
                value.clone()
            }
            _ => return None,
        };
    }
    Some(current)
}

/// #724: the index-side distinct over ONE secondary-indexed field.
///
/// The index's posting map already holds one key per distinct value in the
/// value order, so when every key is lossless (Bool/Int/Float/String/
/// Binary/Timestamp) the answer is a walk over the keys: the first posting
/// id that passes `candidates` is that value's survivor, in the index's key
/// order (the engine's row order for this path).
///
/// `None` when the shape cannot be answered from the index (a coarse or
/// aliased key tag, or a mixed-type key set with an ORDER BY the tagged key
/// order cannot satisfy) - the caller keeps the #675 hash de-dup path.
pub(crate) fn index_distinct_rows(
    index: &crate::index::secondary_index::SecondaryIndex,
    candidates: Option<&std::collections::HashSet<String>>,
    ordered: bool,
    ascending: bool,
    limit: Option<usize>,
    offset: Option<usize>,
    max_distinct: usize,
) -> Option<Result<Vec<(String, Value)>, HakoError>> {
    let map = index.get_map();
    let mut tag_seen: Option<u8> = None;
    for key in map.keys() {
        let tag = *key.as_bytes().first()?;
        if !(1..=6).contains(&tag) {
            return None;
        }
        match tag_seen {
            Some(t) if t != tag && ordered => return None,
            Some(_) => {}
            None => tag_seen = Some(tag),
        }
    }
    let mut kept: Vec<(String, Value)> = Vec::new();
    let mut overflow = false;
    let mut visit = |key: &crate::index::index_key::IndexKey,
                     ids: &crate::index::secondary_index::PostingList|
     -> Option<()> {
        // Lossless keys: the decode cannot fail for tags 1..=6.
        let value = crate::index::index_key::decode_scalar(key.as_bytes())?;
        if let Some(id) = ids
            .iter()
            .find(|id| candidates.is_none_or(|c| c.contains(id.as_ref())))
        {
            kept.push((id.to_string(), value));
            if kept.len() > max_distinct {
                overflow = true;
            }
        }
        Some(())
    };
    if !ordered || ascending {
        for (key, ids) in map.iter() {
            visit(key, ids)?;
        }
    } else {
        for (key, ids) in map.iter().rev() {
            visit(key, ids)?;
        }
    }
    if overflow {
        return Some(Err(too_many_distincts(max_distinct)));
    }
    let skip = offset.unwrap_or(0).min(kept.len());
    let mut page = Vec::new();
    for row in kept.into_iter().skip(skip) {
        if let Some(limit) = limit {
            if page.len() >= limit {
                break;
            }
        }
        page.push(row);
    }
    Some(Ok(page))
}

/// The de-dup: keep the first row of every distinct key, then cut the
/// page (the offset skips, the limit cuts - over the DISTINCT rows).
pub(crate) fn distinct_rows<T, F>(
    rows: Vec<(String, T)>,
    mut key_of: F,
    limit: Option<usize>,
    offset: Option<usize>,
    max_distinct: usize,
) -> Result<Vec<(String, T)>, HakoError>
where
    F: FnMut(&str, &T) -> Vec<u8>,
{
    let capacity = rows.len().min(1024);
    let mut seen: HashSet<Vec<u8>> = HashSet::with_capacity(capacity);
    let mut kept: Vec<(String, T)> = Vec::with_capacity(capacity);
    for (id, row) in rows {
        let key = key_of(&id, &row);
        if !seen.insert(key) {
            // A duplicate: the first occurrence stays (the engine's row
            // order decides which one that is).
            continue;
        }
        if seen.len() > max_distinct {
            return Err(too_many_distincts(max_distinct));
        }
        kept.push((id, row));
    }
    let skip = offset.unwrap_or(0).min(kept.len());
    let iter = kept.into_iter().skip(skip);
    let mut page: Vec<(String, T)> = Vec::new();
    for row in iter {
        if let Some(limit) = limit {
            if page.len() >= limit {
                break;
            }
        }
        page.push(row);
    }
    Ok(page)
}

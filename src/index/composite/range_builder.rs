use crate::document::value::Value;
use smallvec::SmallVec;

use super::definition::CompositeIndexDefinition;
use super::key_encoder::{encode_composite_key, encode_composite_order, OrderKey};

/// A composite range: the bounds in the ORDER domain (the value order), so
/// the walk selects the rows the filter selects.
#[derive(Debug, Clone)]
pub struct ScanRange {
    // pub start: Vec<u8>,
    // pub end: Vec<u8>,
    pub start: OrderKey,
    pub end: OrderKey,
}

pub fn build_prefix_range(def: &CompositeIndexDefinition, values: &[Value]) -> ScanRange {
    let start = build_prefix_key(def, values);
    let end = build_prefix_open_end(&start);

    ScanRange { start, end }
}

/// The ORDER bytes of the prefix (the value order - not the payload).
pub fn build_prefix_key(def: &CompositeIndexDefinition, values: &[Value]) -> OrderKey {
    OrderKey(encode_composite_order(def, &build_prefix_payload(def, values)))
}

/// The persisted payload of the prefix (the index id + the encoded values).
fn build_prefix_payload(
    def: &CompositeIndexDefinition,
    values: &[Value],
) -> SmallVec<[u8; 32]> {
    let mut key: SmallVec<[u8; 32]> = SmallVec::new();
    key.extend_from_slice(&def.id.to_be_bytes());
    for (value, field) in values.iter().zip(def.fields.iter()) {
        crate::index::composite::key_encoder::encode_value(value, &field.direction, &mut key);
    }
    key
}

/// The open end of a prefix: the prefix plus a 0xFF. The order bytes never
/// carry a 0xFF at a field boundary, so the sentinel is above every key
/// with that prefix.
pub fn build_prefix_open_end(prefix: &OrderKey) -> OrderKey {
    let mut end = prefix.0.clone();
    end.push(0xFF);
    OrderKey(end)
}

pub fn build_value_key(
    def: &CompositeIndexDefinition,
    eq_prefix_values: &[Value],
    range_value: &Value,
) -> Option<OrderKey> {
    let range_pos = eq_prefix_values.len();
    let field = def.fields.get(range_pos)?;
    let mut payload = build_prefix_payload(def, eq_prefix_values);
    crate::index::composite::key_encoder::encode_value(range_value, &field.direction, &mut payload);
    Some(OrderKey(encode_composite_order(def, &payload)))
}

pub fn key_with_upper_sentinel(key: &OrderKey) -> OrderKey {
    let mut out = key.0.clone();
    out.push(0xFF);
    OrderKey(out)
}

pub fn build_cursor_range(
    def: &CompositeIndexDefinition,
    cursor_values: &[Value],
    is_after: bool,
) -> OrderKey {
    let payload = encode_composite_key(def, cursor_values, "");
    let mut order = encode_composite_order(def, &payload);
    if is_after {
        order.push(0xFF);
    }
    OrderKey(order)
}

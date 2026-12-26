//! #790: stable row-addressed dense per-field columns (derived state).
//!
//! Columns are populated lazily from current document bytes and every slotted
//! row carries a `Pointer` proof. Any pointer replacement (write, patch,
//! delete, compaction relocation, blob swap) makes the proof mismatch, clears
//! the row's column tags and re-extracts O(1) on the next access - so a stale
//! value is never served (#393) and write paths need no column hooks.
//! Recovery starts with empty columns: no new file/format, no O(N) rebuild at
//! open. Only scalar top-level values are claimed; everything else fails
//! closed (`None`) to the caller's document path.

#![allow(dead_code)] // consumed by #785/#786; tested in-module meanwhile

use std::sync::{Arc, Weak};

use hashbrown::HashMap;

use crate::document::hako_doc::{BorrowedValue, HakoDocView};
use crate::document::value::Value;
use crate::storage::engine::Pointer;

/// Bounds keep memory finite on wide schemas / long-lived id churn.
/// shortcut: deleted ids keep their slot until reused; these caps bound
/// memory, add a delete-side sweep if churn ever matters.
const MAX_FIELDS: usize = 32;
const MAX_ROWS: usize = 65_536;
const MAX_STRING_BYTES: usize = 16 * 1024 * 1024;

const TAG_UNSET: u8 = 0;
const TAG_PRESENT: u8 = 1;
const TAG_UNSUPPORTED: u8 = 2;

/// Identity of the document bytes a row's entries were extracted from.
/// `Inlined` uses a Weak so an overwritten row's old bytes are freed right
/// away while the proof still fails closed (upgrade -> None / different Arc).
pub(crate) enum Proof {
    Inlined(Weak<Vec<u8>>),
    Segment {
        segment_id: u64,
        offset: u64,
        len: u32,
    },
}

impl Proof {
    pub(crate) fn from_pointer(ptr: &Pointer) -> Option<Self> {
        match ptr {
            Pointer::Inlined(bytes) => Some(Self::Inlined(Arc::downgrade(bytes))),
            Pointer::Segment {
                segment_id,
                offset,
                len,
            } => Some(Self::Segment {
                segment_id: *segment_id,
                offset: *offset,
                len: *len,
            }),
            _ => None,
        }
    }

    fn matches(&self, ptr: &Pointer) -> bool {
        match (self, ptr) {
            (Self::Inlined(weak), Pointer::Inlined(cur)) => weak
                .upgrade()
                .is_some_and(|old| Arc::ptr_eq(&old, cur)),
            (
                Self::Segment {
                    segment_id,
                    offset,
                    len,
                },
                Pointer::Segment {
                    segment_id: s,
                    offset: o,
                    len: l,
                },
            ) => segment_id == s && offset == o && len == l,
            _ => false,
        }
    }
}

/// Result of extracting one field from document bytes.
pub(crate) enum ExtractOutcome {
    Value(Value),
    /// Field absent or a value kind the columns do not claim; cacheable as
    /// fail-closed until the row's pointer changes.
    Unsupported,
    /// Corrupt/truncated bytes or a failed read; not cached.
    Unreadable,
}

/// Extract exactly one top-level scalar field without decoding the rest.
/// Validates the full framing so a corrupt buffer never produces a value.
/// The raw framing walk skips the UTF-8 validation of unrelated field names
/// (the same rule as the projected decoder); the selected value is decoded
/// strictly and trailing bytes fail closed.
pub(crate) fn extract_field(bytes: &[u8], field: &str) -> ExtractOutcome {
    let Some(view) = HakoDocView::new(bytes) else {
        return ExtractOutcome::Unreadable;
    };
    let mut iter = view.iter_raw();
    let mut found: Option<Value> = None;
    let needle = field.as_bytes();
    for (key, tag, data) in iter.by_ref() {
        if key == needle && found.is_none() {
            let borrow = BorrowedValue { tag, data };
            let Some(value) = borrow.to_owned_value() else {
                return ExtractOutcome::Unreadable;
            };
            found = Some(value);
        }
    }
    if iter.remaining() != 0 || iter.position() != bytes.len() {
        return ExtractOutcome::Unreadable;
    }
    match found {
        Some(value @ (Value::Int(_) | Value::Float(_) | Value::Bool(_) | Value::String(_))) => {
            ExtractOutcome::Value(value)
        }
        _ => ExtractOutcome::Unsupported,
    }
}

enum SetOutcome {
    Stored(usize),
    TypeMismatch,
    Overflow,
}

enum Column {
    Int {
        vals: Vec<i64>,
        tags: Vec<u8>,
    },
    Float {
        vals: Vec<f64>,
        tags: Vec<u8>,
    },
    Bool {
        vals: Vec<u8>,
        tags: Vec<u8>,
    },
    Str {
        arena: Vec<u8>,
        spans: Vec<(u32, u32)>,
        tags: Vec<u8>,
    },
}

impl Column {
    fn new_for(value: &Value, len: usize) -> Option<Self> {
        match value {
            Value::Int(_) => Some(Self::Int {
                vals: vec![0; len],
                tags: vec![TAG_UNSET; len],
            }),
            Value::Float(_) => Some(Self::Float {
                vals: vec![0.0; len],
                tags: vec![TAG_UNSET; len],
            }),
            Value::Bool(_) => Some(Self::Bool {
                vals: vec![0; len],
                tags: vec![TAG_UNSET; len],
            }),
            Value::String(_) => Some(Self::Str {
                arena: Vec::new(),
                spans: vec![(0, 0); len],
                tags: vec![TAG_UNSET; len],
            }),
            _ => None,
        }
    }

    fn push_unset(&mut self) {
        match self {
            Self::Int { vals, tags } => {
                vals.push(0);
                tags.push(TAG_UNSET);
            }
            Self::Float { vals, tags } => {
                vals.push(0.0);
                tags.push(TAG_UNSET);
            }
            Self::Bool { vals, tags } => {
                vals.push(0);
                tags.push(TAG_UNSET);
            }
            Self::Str { spans, tags, .. } => {
                spans.push((0, 0));
                tags.push(TAG_UNSET);
            }
        }
    }

    fn tag(&self, slot: usize) -> u8 {
        match self {
            Self::Int { tags, .. }
            | Self::Float { tags, .. }
            | Self::Bool { tags, .. }
            | Self::Str { tags, .. } => tags.get(slot).copied().unwrap_or(TAG_UNSET),
        }
    }

    fn clear(&mut self, slot: usize) {
        match self {
            Self::Int { tags, .. }
            | Self::Float { tags, .. }
            | Self::Bool { tags, .. }
            | Self::Str { tags, .. } => {
                if let Some(tag) = tags.get_mut(slot) {
                    *tag = TAG_UNSET;
                }
            }
        }
    }

    fn mark_unsupported(&mut self, slot: usize) {
        match self {
            Self::Int { tags, .. }
            | Self::Float { tags, .. }
            | Self::Bool { tags, .. }
            | Self::Str { tags, .. } => {
                if let Some(tag) = tags.get_mut(slot) {
                    *tag = TAG_UNSUPPORTED;
                }
            }
        }
    }

    fn set_value(&mut self, slot: usize, value: &Value, budget: usize) -> SetOutcome {
        match (self, value) {
            (Self::Int { vals, tags }, Value::Int(v)) => {
                vals[slot] = *v;
                tags[slot] = TAG_PRESENT;
                SetOutcome::Stored(0)
            }
            (Self::Float { vals, tags }, Value::Float(v)) => {
                vals[slot] = *v;
                tags[slot] = TAG_PRESENT;
                SetOutcome::Stored(0)
            }
            (Self::Bool { vals, tags }, Value::Bool(v)) => {
                vals[slot] = *v as u8;
                tags[slot] = TAG_PRESENT;
                SetOutcome::Stored(0)
            }
            (Self::Str { arena, spans, tags }, Value::String(s)) => {
                let bytes = s.as_bytes();
                let (off, cap) = spans[slot];
                let off_usize = off as usize;
                let reusable = (cap as usize) >= bytes.len()
                    && off_usize
                        .checked_add(cap as usize)
                        .is_some_and(|end| end <= arena.len());
                if reusable {
                    arena[off_usize..off_usize + bytes.len()].copy_from_slice(bytes);
                    spans[slot] = (off, bytes.len() as u32);
                    tags[slot] = TAG_PRESENT;
                    return SetOutcome::Stored(0);
                }
                if bytes.len() > budget
                    || bytes.len() > u32::MAX as usize
                    || arena.len().checked_add(bytes.len()).is_none_or(|n| n > u32::MAX as usize)
                {
                    return SetOutcome::Overflow;
                }
                let new_off = arena.len() as u32;
                arena.extend_from_slice(bytes);
                spans[slot] = (new_off, bytes.len() as u32);
                tags[slot] = TAG_PRESENT;
                SetOutcome::Stored(bytes.len())
            }
            _ => SetOutcome::TypeMismatch,
        }
    }

    fn get(&self, slot: usize) -> Option<Value> {
        match self {
            Self::Int { vals, tags } => {
                (tags.get(slot) == Some(&TAG_PRESENT)).then(|| Value::Int(vals[slot]))
            }
            Self::Float { vals, tags } => {
                (tags.get(slot) == Some(&TAG_PRESENT)).then(|| Value::Float(vals[slot]))
            }
            Self::Bool { vals, tags } => {
                (tags.get(slot) == Some(&TAG_PRESENT)).then(|| Value::Bool(vals[slot] != 0))
            }
            Self::Str {
                arena,
                spans,
                tags,
            } => {
                if tags.get(slot) != Some(&TAG_PRESENT) {
                    return None;
                }
                let (off, len) = *spans.get(slot)?;
                let start = off as usize;
                let end = start.checked_add(len as usize)?;
                std::str::from_utf8(arena.get(start..end)?)
                    .ok()
                    .map(|s| Value::String(s.to_string()))
            }
        }
    }

    #[cfg(test)]
    fn memory_bytes(&self) -> usize {
        match self {
            Self::Int { vals, tags } => {
                vals.capacity() * std::mem::size_of::<i64>() + tags.capacity()
            }
            Self::Float { vals, tags } => {
                vals.capacity() * std::mem::size_of::<f64>() + tags.capacity()
            }
            Self::Bool { vals, tags } => vals.capacity() + tags.capacity(),
            Self::Str { arena, spans, tags } => {
                arena.capacity()
                    + spans.capacity() * std::mem::size_of::<(u32, u32)>()
                    + tags.capacity()
            }
        }
    }
}

pub(crate) struct RowColumns {
    slots: HashMap<Arc<str>, u32, fxhash::FxBuildHasher>,
    proofs: Vec<Proof>,
    /// Few columns (bounded by `MAX_FIELDS`) - a linear field-name scan is
    /// cheaper than hashing the field name per row on hot paths.
    columns: Vec<(String, Column)>,
    string_bytes: usize,
    /// Two-touch admission filter over pointer identity: a cold single-pass
    /// scan touches each row once, so caching it would pay slot/column
    /// bookkeeping for nothing. A row is admitted on its second touch.
    /// 16 KiB fixed bitset, bounded.
    seen: Option<Box<[u64; 2048]>>,
}

impl RowColumns {
    pub(crate) fn new() -> Self {
        Self {
            slots: HashMap::with_hasher(fxhash::FxBuildHasher::default()),
            proofs: Vec::new(),
            columns: Vec::new(),
            string_bytes: 0,
            seen: None,
        }
    }

    /// Returns true when this pointer identity was already seen (the row may
    /// then be admitted to the dense cache).
    fn seen_before(&mut self, ptr: &Pointer) -> bool {
        let bits = self.seen.get_or_insert_with(|| Box::new([0u64; 2048]));
        let key: u64 = match ptr {
            Pointer::Inlined(bytes) => Arc::as_ptr(bytes) as usize as u64,
            Pointer::Segment {
                segment_id,
                offset,
                len,
            } => {
                let mut h = *segment_id;
                h = h.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ offset;
                h.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (*len as u64)
            }
            _ => return true,
        };
        let h1 = key.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let h1 = h1 ^ (h1 >> 29);
        let h2 = h1.rotate_left(31).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let i1 = (h1 as usize) & (2048 * 64 - 1);
        let i2 = (h2 as usize) & (2048 * 64 - 1);
        let (w1, b1) = (i1 / 64, 1u64 << (i1 % 64));
        let (w2, b2) = (i2 / 64, 1u64 << (i2 % 64));
        let was = bits[w1] & b1 != 0 && bits[w2] & b2 != 0;
        bits[w1] |= b1;
        bits[w2] |= b2;
        was
    }

    fn invalidate_slot(&mut self, slot: usize) {
        for (_, column) in self.columns.iter_mut() {
            column.clear(slot);
        }
    }

    fn slot_for(
        &mut self,
        doc_id: &str,
        shared_id: Option<&Arc<str>>,
        ptr: &Pointer,
    ) -> Option<usize> {
        if let Some(&slot) = self.slots.get(doc_id) {
            let slot = slot as usize;
            if !self.proofs[slot].matches(ptr) {
                let proof = Proof::from_pointer(ptr)?;
                self.invalidate_slot(slot);
                self.proofs[slot] = proof;
            }
            return Some(slot);
        }
        let proof = Proof::from_pointer(ptr)?;
        if self.proofs.len() >= MAX_ROWS {
            return None;
        }
        let slot = self.proofs.len();
        self.proofs.push(proof);
        for (_, column) in self.columns.iter_mut() {
            column.push_unset();
        }
        let key: Arc<str> = shared_id.cloned().unwrap_or_else(|| Arc::from(doc_id));
        self.slots.insert(key, slot as u32);
        Some(slot)
    }

    /// Resolve one field for a live row, lazily extracting from document
    /// bytes only when the row/field is not current. `extract` is called at
    /// most once and only on a column miss.
    pub(crate) fn value<F>(
        &mut self,
        doc_id: &str,
        field: &str,
        ptr: &Pointer,
        extract: F,
    ) -> Option<Value>
    where
        F: FnOnce() -> ExtractOutcome,
    {
        self.value_impl(doc_id, None, field, ptr, extract)
    }

    /// Same as [`Self::value`] for an id already owned by a posting list:
    /// the slot key reuses the `Arc<str>` (no per-row String allocation).
    pub(crate) fn value_shared<F>(
        &mut self,
        doc_id: &Arc<str>,
        field: &str,
        ptr: &Pointer,
        extract: F,
    ) -> Option<Value>
    where
        F: FnOnce() -> ExtractOutcome,
    {
        self.value_impl(doc_id.as_ref(), Some(doc_id), field, ptr, extract)
    }

    fn value_impl<F>(
        &mut self,
        doc_id: &str,
        shared_id: Option<&Arc<str>>,
        field: &str,
        ptr: &Pointer,
        extract: F,
    ) -> Option<Value>
    where
        F: FnOnce() -> ExtractOutcome,
    {
        if !self.seen_before(ptr) {
            return match extract() {
                ExtractOutcome::Value(value) => Some(value),
                _ => None,
            };
        }
        let slot = self.slot_for(doc_id, shared_id, ptr)?;
        let col_idx = self.columns.iter().position(|(n, _)| n == field);
        if let Some(idx) = col_idx {
            match self.columns[idx].1.tag(slot) {
                TAG_PRESENT => return self.columns[idx].1.get(slot),
                TAG_UNSUPPORTED => return None,
                _ => {}
            }
        }
        match extract() {
            ExtractOutcome::Unreadable => None,
            ExtractOutcome::Unsupported => {
                if let Some(idx) = col_idx {
                    self.columns[idx].1.mark_unsupported(slot);
                }
                None
            }
            ExtractOutcome::Value(value) => {
                let budget = MAX_STRING_BYTES.saturating_sub(self.string_bytes);
                if let Some(idx) = col_idx {
                    match self.columns[idx].1.set_value(slot, &value, budget) {
                        SetOutcome::Stored(appended) => {
                            self.string_bytes += appended;
                            Some(value)
                        }
                        SetOutcome::TypeMismatch | SetOutcome::Overflow => {
                            self.columns[idx].1.mark_unsupported(slot);
                            None
                        }
                    }
                } else if self.columns.len() >= MAX_FIELDS {
                    None
                } else {
                    let mut column = Column::new_for(&value, self.proofs.len())?;
                    match column.set_value(slot, &value, budget) {
                        SetOutcome::Stored(appended) => {
                            self.string_bytes += appended;
                            self.columns.push((field.to_string(), column));
                            Some(value)
                        }
                        _ => None,
                    }
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn slotted_rows(&self) -> usize {
        self.proofs.len()
    }

    #[cfg(test)]
    pub(crate) fn string_bytes(&self) -> usize {
        self.string_bytes
    }

    #[cfg(test)]
    pub(crate) fn memory_bytes(&self) -> usize {
        self.proofs.capacity() * std::mem::size_of::<Proof>()
            + self
                .columns
                .iter()
                .map(|(_, c)| c.memory_bytes())
                .sum::<usize>()
            + self.slots.capacity() * (std::mem::size_of::<Arc<str>>() + 8)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::hako_doc::HakoDoc;
    use std::cell::Cell;

    fn encoded(fields: &[(&str, Value)]) -> Arc<Vec<u8>> {
        let mut doc = HakoDoc::default();
        for (k, v) in fields {
            doc.insert(*k, v.clone());
        }
        Arc::new(doc.encode())
    }

    fn lookup(cols: &mut RowColumns, id: &str, field: &str, ptr: &Pointer) -> Option<Value> {
        cols.value(id, field, ptr, || match ptr {
            Pointer::Inlined(bytes) => extract_field(bytes, field),
            _ => ExtractOutcome::Unreadable,
        })
    }

    #[test]
    fn caches_scalar_and_fails_closed_on_missing_or_unsupported() {
        let mut cols = RowColumns::new();
        let p = Pointer::Inlined(encoded(&[
            ("score", Value::Int(7)),
            ("name", Value::String("alice".into())),
            ("active", Value::Bool(true)),
            ("ratio", Value::Float(1.5)),
            ("bin", Value::Binary(vec![1, 2, 3])),
        ]));
        // First touch admits the row; the cached pass runs from here.
        assert_eq!(lookup(&mut cols, "a", "score", &p), Some(Value::Int(7)));
        assert_eq!(lookup(&mut cols, "a", "score", &p), Some(Value::Int(7)));
        assert_eq!(
            lookup(&mut cols, "a", "name", &p),
            Some(Value::String("alice".into()))
        );
        assert_eq!(
            lookup(&mut cols, "a", "active", &p),
            Some(Value::Bool(true))
        );
        assert_eq!(lookup(&mut cols, "a", "ratio", &p), Some(Value::Float(1.5)));
        // Missing / unclaimed value kinds fail closed.
        assert_eq!(lookup(&mut cols, "a", "missing", &p), None);
        assert_eq!(lookup(&mut cols, "a", "bin", &p), None);
        // Cache hit does not call the extractor again.
        let calls = Cell::new(0);
        let hit = cols.value("a", "score", &p, || {
            calls.set(calls.get() + 1);
            ExtractOutcome::Value(Value::Int(-1))
        });
        assert_eq!(hit, Some(Value::Int(7)));
        assert_eq!(calls.get(), 0);
    }

    #[test]
    fn pointer_change_invalidates_row_and_reuses_slot() {
        let mut cols = RowColumns::new();
        let p1 = Pointer::Inlined(encoded(&[
            ("score", Value::Int(7)),
            ("name", Value::String("alice".into())),
        ]));
        assert_eq!(lookup(&mut cols, "a", "score", &p1), Some(Value::Int(7)));
        assert_eq!(lookup(&mut cols, "a", "score", &p1), Some(Value::Int(7)));
        assert_eq!(cols.slotted_rows(), 1);

        let p2 = Pointer::Inlined(encoded(&[
            ("score", Value::Int(9)),
            ("name", Value::String("bob".into())),
        ]));
        assert_eq!(lookup(&mut cols, "a", "score", &p2), Some(Value::Int(9)));
        assert_eq!(lookup(&mut cols, "a", "score", &p2), Some(Value::Int(9)));
        assert_eq!(
            lookup(&mut cols, "a", "name", &p2),
            Some(Value::String("bob".into()))
        );
        assert_eq!(cols.slotted_rows(), 1, "update keeps the row address");

        // Dropping p1's strong ref makes the old Weak proof fail closed,
        // never matching p2 even if allocator reuses the address.
        let p3 = Pointer::Inlined(encoded(&[("name", Value::String("cy".into()))]));
        assert_eq!(lookup(&mut cols, "a", "score", &p3), None);
        assert_eq!(lookup(&mut cols, "a", "score", &p3), None);
        assert_eq!(
            lookup(&mut cols, "a", "name", &p3),
            Some(Value::String("cy".into()))
        );
    }

    #[test]
    fn string_update_reuses_span_within_budget() {
        let mut cols = RowColumns::new();
        let p1 = Pointer::Inlined(encoded(&[("name", Value::String("longer-value".into()))]));
        assert_eq!(
            lookup(&mut cols, "a", "name", &p1),
            Some(Value::String("longer-value".into()))
        );
        assert_eq!(
            lookup(&mut cols, "a", "name", &p1),
            Some(Value::String("longer-value".into()))
        );
        let before = cols.string_bytes();
        let p2 = Pointer::Inlined(encoded(&[("name", Value::String("short".into()))]));
        assert_eq!(
            lookup(&mut cols, "a", "name", &p2),
            Some(Value::String("short".into()))
        );
        assert_eq!(
            lookup(&mut cols, "a", "name", &p2),
            Some(Value::String("short".into()))
        );
        assert_eq!(cols.string_bytes(), before, "shorter update reuses the span");
        assert!(cols.memory_bytes() > 0);
    }

    #[test]
    fn first_touch_extracts_without_sloting_second_touch_caches() {
        let mut cols = RowColumns::new();
        let p = Pointer::Inlined(encoded(&[("score", Value::Int(7))]));
        assert_eq!(lookup(&mut cols, "a", "score", &p), Some(Value::Int(7)));
        assert_eq!(cols.slotted_rows(), 0, "cold first touch does not allocate a slot");
        assert_eq!(lookup(&mut cols, "a", "score", &p), Some(Value::Int(7)));
        assert_eq!(cols.slotted_rows(), 1, "second touch admits the row to the cache");
    }

    #[test]
    fn extract_field_rejects_truncated_and_trailing_bytes() {
        let bytes = encoded(&[("score", Value::Int(7)), ("name", Value::String("x".into()))]);
        assert!(matches!(
            extract_field(&bytes[..bytes.len() - 1], "score"),
            ExtractOutcome::Unreadable
        ));
        let mut trailing = (*bytes).clone();
        trailing.push(0);
        assert!(matches!(
            extract_field(&trailing, "score"),
            ExtractOutcome::Unreadable
        ));
    }

    #[test]
    fn segment_proof_checks_all_three_fields() {
        let mut cols = RowColumns::new();
        let p = Pointer::Segment {
            segment_id: 3,
            offset: 100,
            len: 40,
        };
        let calls = Cell::new(0);
        let _ = cols.value("s", "score", &p, || {
            calls.set(calls.get() + 1);
            ExtractOutcome::Value(Value::Int(1))
        });
        assert_eq!(calls.get(), 1);
        let moved = Pointer::Segment {
            segment_id: 3,
            offset: 140,
            len: 40,
        };
        let _ = cols.value("s", "score", &moved, || {
            calls.set(calls.get() + 1);
            ExtractOutcome::Value(Value::Int(2))
        });
        assert_eq!(calls.get(), 2, "relocated segment pointer invalidates");
    }
}

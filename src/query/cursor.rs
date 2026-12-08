//! #482: the cursor window over the ORDER BY key space.
//!
//! The index paths bake the cursor bounds into their walk (`SortedKeys`,
//! `SecondaryIndexRange`, `CompositeIndexRange`). A scan that cannot bake
//! them - the ORDER BY is not served by an index - must apply the window
//! itself; without it the answer is the FIRST page again (every page
//! repeats the anchor's rows).
//!
//! The rule is the one the index paths implement: the cursor names a POINT
//! in the order and the documents that share it (the tie group) follow it.
//! An exclusive bound (`start_after` / `end_before`) skips that whole group,
//! an inclusive one (`start_at` / `end_at`) keeps it.

use crate::document::value::Value;
use crate::query::order::OrderBy;
use std::cmp::Ordering;

/// The cursor window a scan does not carry natively.
#[derive(Debug, Clone, Default)]
pub struct CursorWindow {
    /// `start_at`: the inclusive lower bound.
    pub start_at: Option<Vec<Value>>,
    /// `start_after`: the exclusive lower bound (skips the tie group).
    pub start_after: Option<Vec<Value>>,
    /// `end_at`: the inclusive upper bound.
    pub end_at: Option<Vec<Value>>,
    /// `end_before`: the exclusive upper bound (skips the tie group).
    pub end_before: Option<Vec<Value>>,
}

impl CursorWindow {
    /// True when the row is inside the window. `value` yields the row's
    /// value for an ORDER BY field - the same values the sort compares.
    pub fn keeps(&self, order_by: &[OrderBy], value: impl Fn(&str) -> Value) -> bool {
        if let Some(anchor) = &self.start_at {
            if Self::cmp(order_by, anchor, &value) == Ordering::Less {
                return false;
            }
        }
        if let Some(anchor) = &self.start_after {
            // The exclusive bound skips the anchor's whole tie group.
            if Self::cmp(order_by, anchor, &value) != Ordering::Greater {
                return false;
            }
        }
        if let Some(anchor) = &self.end_at {
            if Self::cmp(order_by, anchor, &value) == Ordering::Greater {
                return false;
            }
        }
        if let Some(anchor) = &self.end_before {
            // The exclusive bound skips the anchor's whole tie group.
            if Self::cmp(order_by, anchor, &value) != Ordering::Less {
                return false;
            }
        }
        true
    }

    /// The row's ORDER BY key against the anchor's, in the ORDER BY's
    /// direction. Only the anchor's PREFIX of the ORDER BY fields counts: a
    /// cursor that names fewer fields than the ORDER BY has groups by that
    /// prefix (the rule the index paths implement).
    fn cmp(
        order_by: &[OrderBy],
        anchor: &[Value],
        value: &impl Fn(&str) -> Value,
    ) -> Ordering {
        for (i, order) in order_by.iter().enumerate().take(anchor.len()) {
            let cmp = value(&order.field).cmp(&anchor[i]);
            let cmp = if order.ascending { cmp } else { cmp.reverse() };
            if cmp != Ordering::Equal {
                return cmp;
            }
        }
        Ordering::Equal
    }

    /// Drop the rows outside the window. `value` yields the row's value for
    /// an ORDER BY field.
    pub fn apply<R>(
        &self,
        order_by: &[OrderBy],
        rows: &mut Vec<(String, R)>,
        value: impl Fn(&str, &String, &R) -> Value,
    ) {
        rows.retain(|(id, row)| self.keeps(order_by, |field| value(field, id, row)));
    }
}

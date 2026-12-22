use crate::document::value::Value;
use std::cmp::Ordering;
use std::collections::HashSet; // Added for cleaner FTS logic

/// Predicate used by [`Filter`] and the query planner.
///
/// `Near` and `Traverse` are scan markers: outside their dedicated scans they
/// fail closed (return no rows) rather than silently matching everything.
///
/// **The order between the types** (issue #613): a comparison between two
/// values of **different** types falls through to the **type weight** -
/// `Null` < `Bool` < `Int`/`Float` < `Timestamp` < `String` < `Binary` <
/// `Reference` < `Array` < `Map` < `ServerTimestamp`. The ordering
/// operators decide a `null` bound by that weight, not by a special case -
/// see the four variants' docs.
///
/// A **missing** field rejects every value-comparing operator (the
/// unified-match rule): on an absent field there is nothing to compare.
/// Only the presence predicates (`Exists`, `IsNull`, `IsNotNull`) decide
/// on the absence itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Operator {
    /// Equal.
    Eq,
    /// Not equal.
    Ne,
    /// Greater than.
    ///
    /// The right-hand side is compared with the field's value; a value of
    /// another type is compared by its **type weight** (`Null` is the
    /// lowest), so `gt: null` matches every present, **non-`Null`** value
    /// (issue #613). A **missing** field rejects (the unified-match rule).
    Gt,
    /// Greater than or equal.
    ///
    /// The type-weight rule again: `gte: null` matches every present
    /// value, the `Null` values **included** (issue #613). A **missing**
    /// field rejects (the unified-match rule).
    Gte,
    /// Less than.
    ///
    /// The type-weight rule again: no type is below `Null`, so
    /// `lt: null` matches **nothing** (issue #613). A **missing** field
    /// rejects (the unified-match rule).
    Lt,
    /// Less than or equal.
    ///
    /// The type-weight rule again: only the `Null` values are at (not
    /// below) the lowest weight, so `lte: null` matches **only** them
    /// (issue #613). A **missing** field rejects (the unified-match rule).
    Lte,
    /// Whole-word full-text match.
    Match,      // Full word matching
    /// Prefix of a full-text word (autocomplete).
    MatchPrefix, // Word-prefix matching (autocomplete; works on the FTS index)
    /// Substring match on strings.
    Contains,   // Substring matching
    /// String prefix match.
    StartsWith, // Prefix matching
    /// Field value is one of the array in `Filter.value`.
    In,
    /// Array field contains the given value.
    ArrayContains,
    /// Array field contains any of the given values.
    ArrayContainsAny,
    /// All array elements compare equal to the value (whole-value
    /// membership semantics, hakodb#71 F3 `all_eq`). Empty array fails
    /// closed (the elemMatch empty-array rule); cross-type numerics
    /// compare equal per `Value::PartialEq`.
    ArrayAllEq,
    /// Field value is not one of the array in `Filter.value`.
    NotIn,
    /// KNN marker (appended last: `as u8` discriminants of older variants
    /// must stay stable for the plan-cache key). The query vector rides
    /// `Filter.value` as `Value::Binary` (LE f32s); k rides the query
    /// limit. Never a boolean predicate — only the VectorKnn scan
    /// evaluates it; every other path treats it as unsatisfiable
    /// (fail-closed: KNN without its scan returns nothing, not everything).
    Near,
    /// Graph-traversal marker (appended last: same discriminant rule).
    /// `Filter.field` is the anchor collection; `Filter.value` is a
    /// `Value::Map` (`id` anchor id, `dir` 0/1/2, `edge` optional field,
    /// `depth` bound). Same contract as Near: only the Traverse scan
    /// evaluates it, every other path answers false (fail-closed).
    Traverse,
    /// Two-sided range: `lo <= value <= hi`, inclusive on both ends (issue
    /// #420). The bounds ride in `Filter.value` as `Value::Array([lo, hi])`
    /// (`Value` has no tuple variant, and the operator tells this carrier
    /// apart from `In`'s). Appended last: same discriminant rule as
    /// `Near`/`Traverse`.
    Between,
    /// The field is present and its value is `Null` (issue #502). The
    /// right-hand side is ignored. An absent field does **not** match: the
    /// unified-match rule stays ("a missing field rejects"). Appended last:
    /// same discriminant rule as `Near`/`Traverse`.
    IsNull,
    /// The field is present and its value is **not** `Null` (issue #502).
    /// The right-hand side is ignored; an absent field does not match.
    /// Appended last: same discriminant rule.
    IsNotNull,
    /// The field is present, whatever its value (`Null` included) (issue
    /// #502). The right-hand side is ignored; an absent field does not
    /// match. Appended last: same discriminant rule.
    Exists,
    /// SQL `LIKE` pattern match (issue #507): the **whole** value must match
    /// the pattern. `%` matches any sequence of characters (including none),
    /// `_` matches exactly one character, `\` escapes the next character
    /// (`\%` is a literal `%`; a trailing `\` is a literal `\`). The match is
    /// case-sensitive (like `Contains` / `StartsWith`), and a non-string
    /// value or pattern never matches. Appended last: same discriminant
    /// rule as `Near`/`Traverse`.
    Like,
    /// The string value **ends with** the pattern (issue #507) - the mirror
    /// of `StartsWith`. Case-sensitive; a non-string value or pattern never
    /// matches. Appended last: same discriminant rule.
    EndsWith,
    /// **Every element** of the array satisfies the predicate (issue #612).
    /// The element predicate rides in `Filter.value` as a `Value::Map`
    /// (`{"op": "<op name>", "value": <value>}`) - see
    /// [`array_all_predicate`]. The field must carry an **array**; a
    /// missing field, a non-array value and an **empty** array fail
    /// closed. Appended last: same discriminant rule.
    ArrayAll,
    /// The array contains **every** value of the list (issue #612) - the
    /// mirror of `ArrayContainsAny`. The list rides in `Filter.value` as
    /// `Value::Array`; the membership test is `ArrayContainsAny`'s (the
    /// values compare equal), and an **empty** list fails closed. Appended
    /// last: same discriminant rule.
    ArrayContainsAll,
}

/// The canonical **name** of an operator - the FFI's op strings and the
/// key the [`Operator::ArrayAll`] element predicate rides under (issue
/// #612).
///
/// The scan markers (`Near`, `Traverse`) have no filter-op name:
/// [`op_from_name`] refuses them, so an element predicate built with one
/// fails closed.
pub fn op_name(op: Operator) -> &'static str {
    match op {
        Operator::Eq => "eq",
        Operator::Ne => "ne",
        Operator::Gt => "gt",
        Operator::Gte => "gte",
        Operator::Lt => "lt",
        Operator::Lte => "lte",
        Operator::Match => "match",
        Operator::MatchPrefix => "match_prefix",
        Operator::Contains => "contains",
        Operator::StartsWith => "starts_with",
        Operator::In => "in",
        Operator::ArrayContains => "array_contains",
        Operator::ArrayContainsAny => "array_contains_any",
        Operator::ArrayAllEq => "array_all_eq",
        Operator::NotIn => "not_in",
        Operator::Between => "between",
        Operator::IsNull => "is_null",
        Operator::IsNotNull => "is_not_null",
        Operator::Exists => "exists",
        Operator::Like => "like",
        Operator::EndsWith => "ends_with",
        Operator::Near => "near",
        Operator::Traverse => "traverse",
        Operator::ArrayAll => "array_all",
        Operator::ArrayContainsAll => "array_contains_all",
    }
}

/// The **shared** op-name lookup (issue #612): the FFI's filter grammar
/// and the [`Operator::ArrayAll`] element predicate resolve their
/// operator through this one function, so the two can never disagree.
///
/// The scan markers (`Near`, `Traverse`) are not filter ops: they have no
/// name here, so an element predicate naming one fails closed.
pub fn op_from_name(name: &str) -> Option<Operator> {
    Some(match name {
        "eq" => Operator::Eq,
        "ne" => Operator::Ne,
        "gt" => Operator::Gt,
        "gte" => Operator::Gte,
        "lt" => Operator::Lt,
        "lte" => Operator::Lte,
        "match" => Operator::Match,
        "match_prefix" => Operator::MatchPrefix,
        "contains" => Operator::Contains,
        "starts_with" => Operator::StartsWith,
        "in" => Operator::In,
        "array_contains" => Operator::ArrayContains,
        "array_contains_any" => Operator::ArrayContainsAny,
        "array_all_eq" => Operator::ArrayAllEq,
        "not_in" => Operator::NotIn,
        "between" => Operator::Between,
        "is_null" => Operator::IsNull,
        "is_not_null" => Operator::IsNotNull,
        "exists" => Operator::Exists,
        "like" => Operator::Like,
        "ends_with" => Operator::EndsWith,
        "array_all" => Operator::ArrayAll,
        "array_contains_all" => Operator::ArrayContainsAll,
        _ => return None,
    })
}

/// The [`Operator::ArrayAll`] element predicate (issue #612): the map the
/// operator reads - `{"op": "<op name>", "value": <value>}`.
///
/// The predicate is a **full** operator applied to each element with the
/// same comparator the inline path uses, so the map rides the operator's
/// canonical name (the FFI's op strings) and the right-hand side.
pub fn array_all_predicate(op: Operator, value: Value) -> Value {
    Value::Map(vec![
        (std::sync::Arc::from("op"), Value::String(op_name(op).into())),
        (std::sync::Arc::from("value"), value),
    ])
}

/// The element predicate of an [`Operator::ArrayAll`] filter: the
/// operator and its right-hand side, read out of the filter's value.
///
/// An unknown op name or a malformed value fails closed (`None`): the
/// row does not match.
fn array_all_parts(v: &Value) -> Option<(Operator, &Value)> {
    let Value::Map(pairs) = v else { return None };
    let op = pairs
        .iter()
        .find(|(k, _)| k.as_ref() == "op")
        .and_then(|(_, v)| match v {
            Value::String(s) => op_from_name(s),
            _ => None,
        })?;
    let value = pairs.iter().find(|(k, _)| k.as_ref() == "value").map(|(_, v)| v)?;
    Some((op, value))
}

/// How the filters in a group are combined.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum FilterLogic {
    /// Every filter must hold.
    And,
    /// At least one filter must hold.
    Or,
}

/// A named group of filters combined by [`FilterLogic`].
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FilterGroup {
    pub logic: FilterLogic,
    pub filters: Vec<Filter>,
}

/// One predicate: `field <op> value`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Filter {
    /// Field name, dotted for nested Map fields.
    pub field: String,
    /// Predicate to apply.
    pub op: Operator,
    /// Right-hand side value.
    pub value: Value,
}

/// Shared `extra`-filter admission check (#192/#217 P0-A): every filter
/// must pass on the decoded doc; a missing field rejects (unified-match
/// rule). One matcher for every consumer of `Filter` lists — the Query
/// executor's filtered-ANN path and the engine's filtered hybrid search.
pub(crate) fn extras_match(
    doc: &crate::document::hako_doc::HakoDoc,
    extra: &[Filter],
) -> bool {
    extra.iter().all(|f| {
        doc.get(&f.field).is_some_and(|v| compare_values(v, &f.op, &f.value))
    })
}

/// True for the **presence predicates** (`Exists`, `IsNull`, `IsNotNull`):
/// they decide on the field's own presence/value, so an absent field is a
/// decided FALSE, not an UNKNOWN (issue #503).
///
/// Every other operator compares a **value**: on an absent field there is
/// nothing to compare, and the unified-match rule rejects the row.
#[inline]
pub fn is_presence_op(op: &Operator) -> bool {
    matches!(op, Operator::Exists | Operator::IsNull | Operator::IsNotNull)
}

/// The `id` path's numeric comparison: the same answer as
/// `compare_values(&Value::String(doc_id), op, v)` - the cross-type numeric
/// rule - **without** the per-row `Value::String` allocation.
///
/// #521: the id path used to compare the **stringified** pattern, so the
/// numeric rule never applied to the id field (`id Gt Int(9)` missed the
/// id `"10"`, `id Eq Int(5)` missed the id `"05"`). The id is already a
/// `&str`, so the numeric value is parsed here: the answer is numeric
/// **and** the scan stays allocation-free.
///
/// Only the value-comparing operators take the shortcut; every other
/// operator (`Exists`, `IsNull`, `In`, ...) is decided by `compare_values`.
pub(crate) fn compare_str_numeric(doc_id: &str, op: &Operator, v: &Value) -> bool {
    if !matches!(
        op,
        Operator::Eq | Operator::Ne | Operator::Gt | Operator::Gte | Operator::Lt | Operator::Lte
    ) {
        return compare_values(&Value::String(doc_id.to_string()), op, v);
    }
    match v {
        Value::Int(i) => match doc_id.parse::<i64>() {
            Ok(parsed) => eval_ordering(parsed.cmp(i), op),
            // A non-numeric id: `compare_values` decides (Eq -> false,
            // Ne -> true, the ordering -> the type-weight order).
            Err(_) => compare_values(&Value::String(doc_id.to_string()), op, v),
        },
        Value::Float(f) => match doc_id.parse::<f64>() {
            Ok(parsed) => eval_ordering(parsed.total_cmp(f), op),
            Err(_) => compare_values(&Value::String(doc_id.to_string()), op, v),
        },
        _ => compare_values(&Value::String(doc_id.to_string()), op, v),
    }
}

/// Evaluate a predicate against one field value. Numeric `Int`/`Float` values
/// compare together; other types compare within their own kind.
pub fn compare_values(a: &Value, op: &Operator, b: &Value) -> bool {
    // Handle the 'In' operator first because it breaks the standard (a, b) pairing logic
    // (a is the field value, b is the array of allowed values)
    match op {
        Operator::In => {
            return if let Value::Array(allowed) = b {
                // allowed.contains(a)
                allowed.iter().any(|item| compare_values(a, &Operator::Eq, item))
            } else {
                false
            };
        }
        Operator::NotIn => {
            return if let Value::Array(allowed) = b {
                // !allowed.contains(a)
                !allowed.iter().any(|item| compare_values(a, &Operator::Eq, item))
            } else {
                true
            };
        }
        Operator::ArrayContains => {
            return if let Value::Array(items) = a {
                items.contains(b)
            } else {
                false
            };
        }
        Operator::ArrayContainsAny => {
            return if let (Value::Array(items), Value::Array(query_items)) = (a, b) {
                query_items.iter().any(|qi| items.contains(qi))
            } else {
                false
            };
        }
        // hakodb#71 F3 `all_eq`: every element must compare equal. Empty
        // arrays fail closed (elemMatch empty-array rule), non-array left
        // side never matches.
        Operator::ArrayAllEq => {
            return if let Value::Array(items) = a {
                !items.is_empty() && items.iter().all(|item| item == b)
            } else {
                false
            };
        }
        // #420: the bounds pair - `lo <= value <= hi`, with the same
        // comparator the two range filters use (so the cross-type numeric
        // rule and the Null type-weight rule are the existing ones). A
        // malformed bounds value fails closed.
        Operator::Between => {
            let Value::Array(bounds) = b else { return false };
            let [lo, hi] = bounds.as_slice() else { return false };
            return compare_values(a, &Operator::Gte, lo) && compare_values(a, &Operator::Lte, hi);
        }
        // #612: "every element satisfies the predicate". The predicate
        // rides in the value as {"op": "<name>", "value": <value>}; the
        // field must carry an array, and an empty array fails closed (the
        // `ArrayAllEq` / elemMatch empty-array rule). An unknown op name
        // fails closed too.
        Operator::ArrayAll => {
            let Value::Array(items) = a else { return false };
            if items.is_empty() { return false; }
            let Some((op, value)) = array_all_parts(b) else { return false };
            return items.iter().all(|item| compare_values(item, &op, value));
        }
        // #612: "the array contains every value of this list" - the
        // mirror of `ArrayContainsAny`, with its membership test (the
        // values compare equal). An empty list fails closed.
        Operator::ArrayContainsAll => {
            let (Value::Array(items), Value::Array(wanted)) = (a, b) else { return false };
            if wanted.is_empty() { return false; }
            return wanted.iter().all(|w| items.contains(w));
        }
        // #502: the null/exists operators. They decide on the field's own
        // value, not on the right-hand side (which is ignored). A missing
        // field never reaches here: the matcher only calls the comparator
        // for a field the document carries, so "absent" fails closed.
        // `ServerTimestamp` is its own value (0xC1), not `Null`.
        Operator::IsNull => return matches!(a, Value::Null),
        Operator::IsNotNull => return !matches!(a, Value::Null),
        Operator::Exists => return true,
        _ => {} // Fall through to standard comparisons
    }


    // 2. Strict type equality (Fast Path). #702: Float uses the total order
    // (derived PartialEq says -0.0 == 0.0 and NaN != NaN, the old partial
    // rule), so the Float/Float pair skips the fast path and takes the
    // total_cmp arm below.
    if matches!(op, Operator::Eq)
        && a == b
        && !matches!((a, b), (Value::Float(_), Value::Float(_)))
    {
        return true;
    }

    match (a, b) {
        // String-specific logic for FTS and standard comparisons
        // (Value::String(s), Value::Int(i)) => {
        //     if let Ok(parsed) = s.parse::<i64>() {
        //         return eval_ordering(parsed.cmp(i), op);
        //     }
        //     eval_ordering(a.cmp(b), op)
        // },
        // (Value::Int(i), Value::String(s)) => {
        //     if let Ok(parsed) = s.parse::<i64>() {
        //         return eval_ordering(i.cmp(&parsed), op);
        //     }
        //     eval_ordering(a.cmp(b), op)
        // },
        // (Value::String(s), Value::Float(f)) => {
        //     if let Ok(parsed) = s.parse::<f64>() {
        //         return eval_ordering(parsed.total_cmp(f), op);
        //     }
        //     eval_ordering(a.cmp(b), op)
        // },
        // The cross-type numeric arms keep the STORED value's direction
        // (#422): the comparison is "the stored value against the bound",
        // so the two directions are separate arms. Merging them into one
        // symmetric arm swapped the operands and inverted every ordering
        // (a stored Int(7) against the bound "8" answered 7 >= 8).
        (Value::String(s), Value::Int(i)) => {
            if let Ok(parsed) = s.parse::<i64>() {
                return eval_ordering(parsed.cmp(i), op);
            }
            // If not a valid number string, return false for Eq, true for Ne
            if matches!(op, Operator::Eq) { return false; }
            if matches!(op, Operator::Ne) { return true; }
            eval_ordering(a.cmp(b), op)
        },
        (Value::Int(i), Value::String(s)) => {
            if let Ok(parsed) = s.parse::<i64>() {
                return eval_ordering(i.cmp(&parsed), op);
            }
            if matches!(op, Operator::Eq) { return false; }
            if matches!(op, Operator::Ne) { return true; }
            eval_ordering(a.cmp(b), op)
        },
        (Value::String(s), Value::Float(f)) => {
            if let Ok(parsed) = s.parse::<f64>() {
                return eval_ordering(parsed.total_cmp(f), op);
            }
            if matches!(op, Operator::Eq) { return false; }
            if matches!(op, Operator::Ne) { return true; }
            eval_ordering(a.cmp(b), op)
        },
        (Value::Float(f), Value::String(s)) => {
            if let Ok(parsed) = s.parse::<f64>() {
                return eval_ordering(f.total_cmp(&parsed), op);
            }
            if matches!(op, Operator::Eq) { return false; }
            if matches!(op, Operator::Ne) { return true; }
            eval_ordering(a.cmp(b), op)
        },
        (Value::String(d), Value::String(f)) => match op {
            Operator::StartsWith => d.starts_with(f),
            Operator::EndsWith => d.ends_with(f),
            Operator::Contains => d.contains(f),
            // #507: the SQL `LIKE` dialect - anchored, case-sensitive,
            // `%` = any sequence, `_` = one character, `\` escapes.
            Operator::Like => like_match(d, f),
            Operator::Match => {
                // We create owned lowercase strings to ensure references created
                // by split_whitespace() remain valid while checking the HashSet.
                let d_lower = d.to_lowercase();
                let f_lower = f.to_lowercase();
                let doc_words: HashSet<&str> = d_lower.split_whitespace().collect();

                // Return true if every word in the filter exists in the document
                f_lower.split_whitespace().all(|w| doc_words.contains(w))
            }
            Operator::MatchPrefix => {
                // Word-prefix matching: every query word must be a prefix of some
                // word in the document (mirrors the FTS-index prefix scan).
                let d_lower = d.to_lowercase();
                let f_lower = f.to_lowercase();
                let doc_words: HashSet<&str> = d_lower.split_whitespace().collect();

                f_lower
                    .split_whitespace()
                    .all(|w| doc_words.iter().any(|doc_word| doc_word.starts_with(w)))
            }
            // Fallback for standard string sorting (Eq, Gt, etc.)
            _ => eval_ordering(d.cmp(f), op),
        },

        // Standard Order-based comparisons
        (Value::Int(a), Value::Int(b)) => eval_ordering(a.cmp(b), op),
        (Value::Timestamp(a), Value::Timestamp(b)) => eval_ordering(a.cmp(b), op),
        (Value::Binary(a), Value::Binary(b)) => eval_ordering(a.cmp(b), op),
        // #532/#540: a BlobLink against a Binary or a String has no
        // verdict here — the bytes live in the blob store, not in the
        // value. The matcher lanes resolve the link to its bytes before
        // comparing (per filter type); this arm is defense for callers
        // without a blob manager, so the mixed pair can never fabricate
        // equality through the Ord fallback's `Equal` (the bug: every
        // Binary Eq matched every blob field). Every operator fails closed
        // here: an unresolved comparison is not a verdict in either
        // direction — "not proven equal" must never become "proven
        // unequal" for Ne (the review's HIGH 3: read failures and
        // the manager-less watch path matched every blob on Ne).
        // Decided Ne verdicts come from the resolution in the matcher
        // lanes, never from this arm. The String arm belongs here too:
        // the link does not record whether the field was a String or a
        // Binary, so a BlobLink against a String is undecided as well —
        // the weight fallback below would make Ne TRUE ("proven
        // unequal" for a value nobody compared), and the manager-less
        // watch path hits exactly that.
        (Value::BlobLink { .. }, Value::Binary(_))
        | (Value::Binary(_), Value::BlobLink { .. })
        | (Value::BlobLink { .. }, Value::String(_))
        | (Value::String(_), Value::BlobLink { .. }) => false,
        (Value::Bool(a), Value::Bool(b)) => eval_ordering(a.cmp(b), op),
        // Compatibility bridge: some older gateway payloads encoded booleans as 0/1 integers.
        // Keep equality/ordering behavior stable across mixed bool/int datasets.
        (Value::Bool(a), Value::Int(b)) => eval_ordering((*a as i64).cmp(b), op),
        (Value::Int(a), Value::Bool(b)) => eval_ordering(a.cmp(&(*b as i64)), op),
        // Compatibility bridge: bool string literals ("true"/"false") from legacy payloads.
        (Value::Bool(a), Value::String(s)) => parse_bool_like(s)
            .map(|b| eval_ordering(a.cmp(&b), op))
            .unwrap_or(false),
        (Value::String(s), Value::Bool(b)) => parse_bool_like(s)
            .map(|a| eval_ordering(a.cmp(b), op))
            .unwrap_or(false),

        // #702: the IEEE total order - the same rule the `Int`/`Float` arms
        // and the index's key order use: `-0.0 != 0.0`, equal-bit NaNs compare
        // equal, and the ordering operators see a strict total order.
        (Value::Float(a), Value::Float(b)) => eval_ordering(a.total_cmp(b), op),

        (Value::Null, Value::Null) => eval_ordering(Ordering::Equal, op),
        (Value::Int(a_val), Value::Float(b_val)) => {
            eval_ordering((*a_val as f64).total_cmp(b_val), op)
        }
        (Value::Float(a_val), Value::Int(b_val)) => {
            eval_ordering(a_val.total_cmp(&(*b_val as f64)), op)
        }

        // Reference comparison
        (
            Value::Reference {
                collection: c1,
                doc_id: i1,
            },
            Value::Reference {
                collection: c2,
                doc_id: i2,
            },
        ) => eval_ordering(c1.cmp(c2).then(i1.cmp(i2)), op),

        // Cross-type comparisons or comparisons involving ServerTimestamp placeholders
        // In Firestore-style engines, comparing different types usually returns false.
        // _ => eval_ordering(a.cmp(b), op),
        _ => {
            if a.type_weight() != b.type_weight() {
                // Special case: Allow cross-comparison of Int and Float as "Numbers"
                let is_numeric = (matches!(a, Value::Int(_)) || matches!(a, Value::Float(_))) &&
                                 (matches!(b, Value::Int(_)) || matches!(b, Value::Float(_)));
                if !is_numeric { return eval_ordering(a.type_weight().cmp(&b.type_weight()), op); }
            }
            eval_ordering(a.cmp(b), op)
        }
    }
}

/// #703: the equality-class hash of a value - the bucket the compare's
/// cross-type equality rules put it in.
///
/// Two values that compare equal (`compare_values(..., Operator::Eq, ...)`)
/// always produce the same hash; the hash is a **superset** (distinct
/// values may collide), so the compare still decides the match. Used by the
/// per-query `In`/`NotIn` buckets and by the batch-upsert conflict mapping
/// (#690) - one function next to the compare so the two cannot drift.
pub(crate) fn equality_class_hash(value: &Value) -> u64 {
    match value {
        Value::Int(i) => numeric_class_hash(*i as f64),
        Value::Float(f) => numeric_class_hash(*f),
        Value::Bool(b) => numeric_class_hash(if *b { 1.0 } else { 0.0 }),
        Value::String(s) => string_class_hash(s),
        Value::Binary(bytes) => binary_class_hash(bytes),
        other => {
            let mut encoded = Vec::new();
            crate::index::index_key::encode_scalar_into(other, &mut encoded);
            class_mix(class_mix(CLASS_FNV_OFFSET, &[2]), &encoded)
        }
    }
}

/// The class of raw bytes as `Value::Binary`: the storage scalar encoding's
/// `Binary` tag, length and bytes (same bytes `encode_scalar_into` writes),
/// hashed without copying the payload.
#[inline]
fn binary_class_hash(bytes: &[u8]) -> u64 {
    let h = class_mix(CLASS_FNV_OFFSET, &[2]);
    let h = class_mix(h, &[5]);
    let h = class_mix(h, &(bytes.len() as u32).to_be_bytes());
    class_mix(h, bytes)
}

const CLASS_FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const CLASS_FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

#[inline]
fn class_mix(mut hash: u64, bytes: &[u8]) -> u64 {
    for byte in bytes {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(CLASS_FNV_PRIME);
    }
    hash
}

/// The numeric class: the compare joins `Int`/`Float`/numeric strings/bools
/// by value; `-0.0` and `0.0` share one class and every NaN shares one class
/// (a superset of the total-order equality - #702 compares equal-bit NaNs
/// equal and the signed zeros apart). The stored class is a superset;
/// compare decides.
#[inline]
fn numeric_class_hash(value: f64) -> u64 {
    let bits = if value == 0.0 {
        0.0f64.to_bits()
    } else if value.is_nan() {
        f64::NAN.to_bits()
    } else {
        value.to_bits()
    };
    class_mix(class_mix(CLASS_FNV_OFFSET, &[0]), &bits.to_le_bytes())
}

/// The class of a string: numeric-looking strings join the number class,
/// `"true"`/`"false"` (trimmed, case-insensitive - the compare's own
/// `parse_bool_like`) join the boolean class, everything else hashes its
/// bytes.
#[inline]
fn string_class_hash(s: &str) -> u64 {
    if let Ok(i) = s.parse::<i64>() {
        return numeric_class_hash(i as f64);
    }
    if let Ok(f) = s.parse::<f64>() {
        return numeric_class_hash(f);
    }
    let trimmed = s.trim();
    if trimmed.eq_ignore_ascii_case("true") {
        return numeric_class_hash(1.0);
    }
    if trimmed.eq_ignore_ascii_case("false") {
        return numeric_class_hash(0.0);
    }
    class_mix(class_mix(CLASS_FNV_OFFSET, &[1]), s.as_bytes())
}

/// #703: the minimum `In`/`NotIn` list length worth bucketing. Shorter lists
/// keep the linear walk (the hash probe would cost more than it saves).
const IN_BUCKET_MIN: usize = 8;

/// #703: one `In`/`NotIn` value list bucketed by equality class. Probes one
/// bucket per row (O(1) average) instead of walking the whole list; the
/// compare still confirms each bucket candidate.
#[derive(Debug)]
pub(crate) struct InSet {
    /// equality-class hash -> indices into the filter's allowed array
    buckets: hashbrown::HashMap<u64, smallvec::SmallVec<[u32; 2]>>,
}

impl InSet {
    /// Build the buckets for one allowed list, or `None` when the list is
    /// short enough that the linear walk is cheaper.
    pub(crate) fn new(allowed: &[Value]) -> Option<Self> {
        if allowed.len() < IN_BUCKET_MIN {
            return None;
        }
        let mut buckets: hashbrown::HashMap<u64, smallvec::SmallVec<[u32; 2]>> =
            hashbrown::HashMap::with_capacity(allowed.len());
        for (index, item) in allowed.iter().enumerate() {
            buckets
                .entry(equality_class_hash(item))
                .or_default()
                .push(index as u32);
        }
        Some(Self { buckets })
    }

    /// True when some item of `allowed` compares Eq-equal to `value`.
    #[inline]
    pub(crate) fn contains(&self, value: &Value, allowed: &[Value]) -> bool {
        let Some(candidates) = self.buckets.get(&equality_class_hash(value)) else {
            return false;
        };
        candidates
            .iter()
            .any(|&i| compare_values(value, &Operator::Eq, &allowed[i as usize]))
    }

    /// `In` membership for a stored string without building a `Value` on a
    /// miss (the short-string raw tag path). `None` when `filter` is not an
    /// array (the caller keeps the semantic compare).
    #[inline]
    pub(crate) fn contains_str(&self, s: &str, filter: &Value) -> Option<bool> {
        let Value::Array(allowed) = filter else {
            return None;
        };
        let Some(candidates) = self.buckets.get(&string_class_hash(s)) else {
            return Some(false);
        };
        Some(candidates.iter().any(|&i| match &allowed[i as usize] {
            Value::String(item) => item == s,
            // The compare can still match a non-string item through the
            // numeric/bool bridge; confirm with the compare.
            item => compare_values(&Value::String(s.to_string()), &Operator::Eq, item),
        }))
    }

    /// The id lane's `In`: only `Value::String` items match, by exact string
    /// equality (not the numeric bridge the field compare uses).
    #[inline]
    pub(crate) fn contains_id(&self, doc_id: &str, allowed: &[Value]) -> bool {
        let Some(candidates) = self.buckets.get(&string_class_hash(doc_id)) else {
            return false;
        };
        candidates
            .iter()
            .any(|&i| matches!(&allowed[i as usize], Value::String(s) if s == doc_id))
    }

    /// The operator verdict for a bucketed membership filter. The array
    /// operators test `Value` equality (`items.contains(...)`, the
    /// compare's `PartialEq` arms) - the class hash is a superset of that
    /// equality too, and `==` confirms every candidate.
    #[inline]
    pub(crate) fn verdict(&self, value: &Value, op: &Operator, allowed: &[Value]) -> Option<bool> {
        match op {
            Operator::In => Some(self.contains(value, allowed)),
            Operator::NotIn => Some(!self.contains(value, allowed)),
            Operator::ArrayContainsAny => Some(match value {
                Value::Array(items) => self.array_contains_any(items, allowed),
                _ => false,
            }),
            Operator::ArrayContainsAll => Some(match value {
                Value::Array(items) => self.array_contains_all(items, allowed),
                _ => false,
            }),
            _ => None,
        }
    }

    /// `ArrayContainsAny` over a stored array: some stored item equals a
    /// wanted item (`==`, the original `items.contains(qi)` rule). The
    /// wanted list is bucketed, so each stored item probes one bucket.
    #[inline]
    fn array_contains_any(&self, items: &[Value], wanted: &[Value]) -> bool {
        items.iter().any(|item| {
            self.buckets
                .get(&equality_class_hash(item))
                .is_some_and(|cands| {
                    cands
                        .iter()
                        .any(|&i| item == &wanted[i as usize])
                })
        })
    }

    /// `ArrayContainsAll` over a stored array: every wanted item occurs in
    /// the stored array (duplicates in the wanted list each need an
    /// occurrence of the value - the original `wanted.iter().all(...)`).
    #[inline]
    fn array_contains_all(&self, items: &[Value], wanted: &[Value]) -> bool {
        if wanted.is_empty() {
            return false;
        }
        let mut matched = smallvec::SmallVec::<[bool; 64]>::new();
        matched.resize(wanted.len(), false);
        let mut remaining = wanted.len();
        for item in items {
            let Some(cands) = self.buckets.get(&equality_class_hash(item)) else {
                continue;
            };
            for &i in cands {
                let idx = i as usize;
                if !matched[idx] && item == &wanted[idx] {
                    matched[idx] = true;
                    remaining -= 1;
                }
            }
            if remaining == 0 {
                return true;
            }
        }
        false
    }

    /// The blob arm's `In` membership on resolved bytes: only `Binary`
    /// items (exact bytes) and `String` items (valid UTF-8, exact string)
    /// can match - the same rule as `blob_compare_bytes`. `None` when the
    /// filter value is not an array.
    pub(crate) fn blob_contains(&self, bytes: &[u8], filter: &Value) -> Option<bool> {
        let Value::Array(allowed) = filter else {
            return None;
        };
        if let Some(cands) = self.buckets.get(&binary_class_hash(bytes)) {
            for &i in cands {
                if let Value::Binary(b) = &allowed[i as usize] {
                    if b.as_slice() == bytes {
                        return Some(true);
                    }
                }
            }
        }
        if let Ok(s) = std::str::from_utf8(bytes) {
            if let Some(cands) = self.buckets.get(&string_class_hash(s)) {
                for &i in cands {
                    if let Value::String(t) = &allowed[i as usize] {
                        if t == s {
                            return Some(true);
                        }
                    }
                }
            }
        }
        Some(false)
    }
}

/// True for the membership operators whose RHS value list is bucketed by
/// `InSet` (and the blob arm's `In`/`NotIn` bytes).
#[inline]
pub(crate) fn uses_class_buckets(op: &Operator) -> bool {
    matches!(
        op,
        Operator::In
            | Operator::NotIn
            | Operator::ArrayContainsAny
            | Operator::ArrayContainsAll
    )
}

/// `compare_values` with the prebuilt membership buckets when present.
#[inline]
pub(crate) fn compare_with_in_set(
    value: &Value,
    op: &Operator,
    filter: &Value,
    in_set: Option<&InSet>,
) -> bool {
    if let (Some(set), Value::Array(allowed)) = (in_set, filter) {
        if let Some(verdict) = set.verdict(value, op, allowed) {
            return verdict;
        }
    }
    compare_values(value, op, filter)
}

/// #703: the per-plan equality-class buckets for every `In`/`NotIn` list
/// (AND filters, OR groups, NOT groups, elemMatch clauses). Built once on the
/// first matcher hit; `QueryPlan` is cloned with the plan cache key covering
/// the filter values, so the buckets always correspond to the plan's lists.
#[derive(Debug, Default)]
pub(crate) struct InBuckets {
    and: Vec<Option<InSet>>,
    or_groups: Vec<Vec<Option<InSet>>>,
    not_groups: Vec<Vec<Option<InSet>>>,
    elem: Vec<Vec<Option<InSet>>>,
}

impl InBuckets {
    fn slot(filter: &Filter) -> Option<InSet> {
        if !uses_class_buckets(&filter.op) {
            return None;
        }
        let Value::Array(items) = &filter.value else {
            return None;
        };
        InSet::new(items)
    }

    fn slots(filters: &[Filter]) -> Vec<Option<InSet>> {
        filters.iter().map(Self::slot).collect()
    }

    pub(crate) fn build(plan: &crate::query::plan::QueryPlan) -> Self {
        Self {
            and: Self::slots(&plan.filters),
            or_groups: plan.or_groups.iter().map(|g| Self::slots(g)).collect(),
            not_groups: plan.not_groups.iter().map(|g| Self::slots(&g.filters)).collect(),
            elem: plan.elem_match.iter().map(|c| Self::slots(&c.filters)).collect(),
        }
    }

    #[inline]
    pub(crate) fn and(&self, index: usize) -> Option<&InSet> {
        self.and.get(index).and_then(|slot| slot.as_ref())
    }

    #[inline]
    pub(crate) fn or_group(&self, group: usize, index: usize) -> Option<&InSet> {
        self.or_groups.get(group).and_then(|g| g.get(index)).and_then(|s| s.as_ref())
    }

    #[inline]
    pub(crate) fn not_group(&self, group: usize, index: usize) -> Option<&InSet> {
        self.not_groups.get(group).and_then(|g| g.get(index)).and_then(|s| s.as_ref())
    }

    #[inline]
    pub(crate) fn elem(&self, clause: usize, index: usize) -> Option<&InSet> {
        self.elem.get(clause).and_then(|c| c.get(index)).and_then(|s| s.as_ref())
    }
}

#[inline]
pub(crate) fn parse_bool_like(input: &str) -> Option<bool> {
    match input.trim().to_ascii_lowercase().as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// SQL `LIKE` match (issue #507).
///
/// The dialect:
/// * the pattern is **anchored** - the whole value must match;
/// * `%` matches any sequence of characters, including the empty one;
/// * `_` matches exactly one **character** (a multi-byte UTF-8 character is
///   one `_`, never one byte);
/// * `\` escapes the next character, so `\%` is a literal `%`, `\_` a
///   literal `_` and `\\` a literal `\`; a trailing `\` (nothing to escape)
///   is a literal `\`;
/// * the match is case-sensitive.
///
/// Char-safe and allocation-free: the walk keeps byte positions, but every
/// step that the dialect counts as "one character" advances by one `char`,
/// so a multi-byte character is never split. No `to_lowercase` copy either
/// (the `Match` operator's two copies per row are deliberately not copied
/// here).
fn like_match(value: &str, pattern: &str) -> bool {
    let mut vi = 0usize; // the value's byte position
    let mut pi = 0usize; // the pattern's byte position
    let mut star: Option<usize> = None; // the byte position of the last `%`
    let mut mark = 0usize; // the value's byte position where the `%` began
    loop {
        let pc = pattern[pi..].chars().next();
        let vc = value[vi..].chars().next();
        let matched = match pc {
            Some('%') => {
                // the wildcard: remember it and let it swallow the value
                star = Some(pi);
                mark = vi;
                pi += 1;
                true
            }
            Some('_') => match vc {
                Some(c) => {
                    pi += 1;
                    vi += c.len_utf8();
                    true
                }
                None => false,
            },
            Some('\\') => {
                // the escaped character (a trailing `\` is a literal `\`)
                let escaped = pattern[pi + 1..].chars().next();
                let literal = escaped.unwrap_or('\\');
                match vc {
                    Some(c) if c == literal => {
                        pi += 1 + escaped.map(|c| c.len_utf8()).unwrap_or(0);
                        vi += c.len_utf8();
                        true
                    }
                    _ => false,
                }
            }
            Some(c) => match vc {
                Some(v) if v == c => {
                    pi += c.len_utf8();
                    vi += v.len_utf8();
                    true
                }
                _ => false,
            },
            None => {
                // the pattern is exhausted: the value must be exhausted too
                vi >= value.len()
            }
        };
        if matched {
            if pi >= pattern.len() && vi >= value.len() {
                return true;
            }
            continue;
        }
        // No match here: grow the last `%` by one character and retry.
        let Some(s) = star else { return false };
        let Some(c) = value[mark..].chars().next() else { return false };
        mark += c.len_utf8();
        pi = s + 1;
        vi = mark;
    }
}

/// Internal helper to map a Sort Ordering to an Operator boolean
fn eval_ordering(ord: Ordering, op: &Operator) -> bool {
    match op {
        Operator::Eq => ord == Ordering::Equal,
        Operator::Ne => ord != Ordering::Equal,
        Operator::Gt => ord == Ordering::Greater,
        Operator::Gte => ord == Ordering::Greater || ord == Ordering::Equal,
        Operator::Lt => ord == Ordering::Less,
        Operator::Lte => ord == Ordering::Less || ord == Ordering::Equal,
        // String-only operators return false if used on non-string types
        Operator::Match
        | Operator::MatchPrefix
        | Operator::Contains
        | Operator::StartsWith
        // #507: the pattern and the suffix are string-only too.
        | Operator::Like
        | Operator::EndsWith
        | Operator::In
        | Operator::NotIn
        | Operator::ArrayContains
        | Operator::ArrayContainsAny
        | Operator::ArrayAllEq
        // #612: the element-wise operators are decided by the array walk
        // above, never by an ordering comparison.
        | Operator::ArrayAll
        | Operator::ArrayContainsAll
        // Near is a scan, not a predicate: only the VectorKnn arm (which
        // verifies everything itself and marks the plan satisfied) may
        // produce rows for it. Any re-verification path answers false.
        // Traverse identical: only the Traverse scan evaluates it.
        // Between identical: it is answered by the bounds pair above.
        // IsNull / IsNotNull / Exists identical: they are answered by the
        // field's own value, never by an ordering comparison.
        | Operator::Near
        | Operator::Traverse
        | Operator::Between
        | Operator::IsNull
        | Operator::IsNotNull
        | Operator::Exists => false,
    }
}

#[cfg(test)]
mod in_bucket_tests {
    use super::*;

    /// The stored side's values: one of each cross-type shape the compare
    /// bridges or rejects.
    fn samples() -> Vec<Value> {
        vec![
            Value::Null,
            Value::Bool(true),
            Value::Bool(false),
            Value::Int(0),
            Value::Int(1),
            Value::Int(5),
            Value::Int(9_007_199_254_740_993),
            Value::Int(-3),
            Value::Float(0.0),
            Value::Float(-0.0),
            Value::Float(1.0),
            Value::Float(5.0),
            Value::Float(1.5),
            Value::Float(f64::INFINITY),
            Value::Float(f64::NEG_INFINITY),
            Value::Float(f64::NAN),
            Value::String("5".into()),
            Value::String("05".into()),
            Value::String("5.0".into()),
            Value::String("+5".into()),
            Value::String(" 5 ".into()),
            Value::String("true".into()),
            Value::String(" TRUE ".into()),
            Value::String("false".into()),
            Value::String("FALSE".into()),
            Value::String("1".into()),
            Value::String("0".into()),
            Value::String("alpha".into()),
            Value::String("".into()),
            Value::String("NaN".into()),
            Value::String("inf".into()),
            Value::String("-inf".into()),
            Value::String("1e3".into()),
            Value::Timestamp(5),
            Value::Binary(vec![1, 2, 3]),
            Value::Reference { collection: "c".into(), doc_id: "d".into() },
            Value::BlobLink { offset: 0, len: 3 },
            Value::ServerTimestamp,
            Value::Map(vec![]),
            Value::Array(vec![Value::Int(1)]),
        ]
    }

    /// #703 differential: the bucket probe must return exactly what the
    /// linear `compare_values` `In` arm returns for every (stored, allowed)
    /// pair of cross-type shapes. The bucket only narrows candidates; the
    /// compare decides.
    #[test]
    fn in_set_matches_the_linear_comparator_for_every_shape() {
        let samples = samples();
        for allowed_items in [samples.clone(), samples.iter().rev().cloned().collect()] {
            let allowed = Value::Array(allowed_items.clone());
            let set = InSet::new(&allowed_items);
            for stored in &samples {
                let linear_in = compare_values(stored, &Operator::In, &allowed);
                let fast_in = set
                    .as_ref()
                    .map(|s| s.contains(stored, &allowed_items))
                    .unwrap_or(linear_in);
                assert_eq!(
                    fast_in, linear_in,
                    "In mismatch for stored={stored:?} allowed={allowed_items:?}"
                );
                let linear_not_in = compare_values(stored, &Operator::NotIn, &allowed);
                let fast_not_in = set
                    .as_ref()
                    .and_then(|s| s.verdict(stored, &Operator::NotIn, &allowed_items))
                    .unwrap_or(linear_not_in);
                assert_eq!(fast_not_in, linear_not_in, "NotIn mismatch for stored={stored:?}");
            }
        }
    }

    /// Every pair the compare calls Eq must share a class hash (the bucket
    /// invariant). Collisions the other way are fine - the compare decides.
    #[test]
    fn equal_values_always_share_a_class_hash() {
        let samples = samples();
        for a in &samples {
            for b in &samples {
                if compare_values(a, &Operator::Eq, b) {
                    assert_eq!(
                        equality_class_hash(a),
                        equality_class_hash(b),
                        "equal values in different classes: a={a:?} b={b:?}"
                    );
                }
            }
        }
    }

    /// The id lane's `In` matches only exact `Value::String` items (not the
    /// numeric bridge), with or without the buckets.
    #[test]
    fn the_id_in_set_preserves_the_exact_string_rule() {
        let mut items: Vec<Value> = (0..12)
            .map(|i| Value::String(format!("id-{i:03}")))
            .collect();
        items.push(Value::Int(5));
        items.push(Value::String("5".into()));
        let set = InSet::new(&items).expect("wide enough");
        for doc_id in ["id-000", "id-011", "5", "05", "id-999", "id-001", "id-005", "x"] {
            let linear = items.iter().any(|v| matches!(v, Value::String(s) if s == doc_id));
            assert_eq!(set.contains_id(doc_id, &items), linear, "id={doc_id}");
        }
    }

    #[test]
    fn short_lists_keep_the_linear_path() {
        let items: Vec<Value> = (0..IN_BUCKET_MIN - 1).map(|i| Value::Int(i as i64)).collect();
        assert!(InSet::new(&items).is_none());
        let items: Vec<Value> = (0..IN_BUCKET_MIN).map(|i| Value::Int(i as i64)).collect();
        assert!(InSet::new(&items).is_some());
    }

    /// #727 differential: the bucket probe for `ArrayContainsAny` /
    /// `ArrayContainsAll` must equal the linear compare for every stored
    /// array shape over the cross-type matrix (PartialEq membership).
    #[test]
    fn array_membership_buckets_match_the_linear_comparator() {
        let samples = samples();
        let allowed_items = samples.clone();
        let filter = Value::Array(allowed_items.clone());
        let set = InSet::new(&allowed_items).expect("wide enough");
        let mut arrays: Vec<Value> = samples
            .iter()
            .map(|v| Value::Array(vec![v.clone()]))
            .collect();
        arrays.push(Value::Array(Vec::new()));
        arrays.push(Value::Array(samples[..10].to_vec()));
        arrays.push(Value::Array(vec![
            Value::Int(5),
            Value::String("5".into()),
            Value::Bool(true),
            Value::Float(5.0),
            Value::Int(1),
            Value::Float(-0.0),
            Value::Int(0),
        ]));
        arrays.push(Value::Array(vec![
            Value::Float(f64::NAN),
            Value::Float(f64::from_bits(f64::NAN.to_bits() | 1)),
            Value::String("NaN".into()),
        ]));
        for stored in &arrays {
            for op in [Operator::ArrayContainsAny, Operator::ArrayContainsAll] {
                let linear = compare_values(stored, &op, &filter);
                let fast = set.verdict(stored, &op, &allowed_items).expect("a verdict");
                assert_eq!(fast, linear, "{op:?} mismatch for stored={stored:?}");
            }
            // A non-array stored value never matches either operator.
            for scalar in &samples {
                for op in [Operator::ArrayContainsAny, Operator::ArrayContainsAll] {
                    if matches!(scalar, Value::Array(_)) {
                        continue;
                    }
                    let linear = compare_values(scalar, &op, &filter);
                    let fast = set.verdict(scalar, &op, &allowed_items).expect("a verdict");
                    assert_eq!(fast, linear, "{op:?} mismatch for scalar={scalar:?}");
                }
            }
        }
        // A short wanted list keeps the linear path (`None` set slot).
        let short: Vec<Value> = samples[..4].to_vec();
        assert!(InSet::new(&short).is_none());
    }

    /// #727 differential: the blob arm's bucketed `In` must equal the linear
    /// bytes rule (Binary exact bytes, String exact UTF-8 text; anything
    /// else can never equal the resolved bytes).
    #[test]
    fn blob_contains_matches_the_linear_blob_rule() {
        let allowed = vec![
            Value::Binary(b"abc".to_vec()),
            Value::String("abc".into()),
            Value::String("5".into()),
            Value::Int(5),
            Value::Bool(true),
            Value::String("true".into()),
            Value::Binary(vec![0xff, 0xfe]),
            Value::String("x".into()),
            Value::String("y".into()),
            Value::Binary(b"long-payload".to_vec()),
            Value::Null,
            Value::Map(vec![]),
        ];
        let filter = Value::Array(allowed.clone());
        let set = InSet::new(&allowed).expect("wide enough");
        let linear = |bytes: &[u8]| {
            allowed.iter().any(|it| match it {
                Value::Binary(b) => b.as_slice() == bytes,
                Value::String(t) => std::str::from_utf8(bytes).ok() == Some(t.as_str()),
                _ => false,
            })
        };
        for bytes in [
            &b"abc"[..],
            &b"5"[..],
            &b"true"[..],
            &b"x"[..],
            &b"zz"[..],
            &b""[..],
            &[0xff, 0xfe][..],
            &[0x80][..],
            &b"long-payload"[..],
        ] {
            let expected = linear(bytes);
            assert_eq!(set.blob_contains(bytes, &filter), Some(expected), "bytes={bytes:?}");
        }
        assert_eq!(set.blob_contains(b"abc", &Value::String("abc".into())), None);
    }
}

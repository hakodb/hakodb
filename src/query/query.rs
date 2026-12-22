use crate::document::value::Value; // Fixed typo 'cuse'

use super::filter::{Filter, FilterGroup, FilterLogic, Operator};
use super::order::OrderBy;

/// hakodb#71 F3 — one `elemMatch` clause: the stored field must be an
/// array containing an element where ALL the sub-filters hold. Sub-filter
/// fields are element-relative paths (`"sku"` or `"meta.notes"`; empty
/// `""` means the element value itself). Stored element must be a Map
/// whenever a sub-path is non-empty (fail-closed); absent/non-arrays
/// never match; empty sub-filter lists are refused at plan time (the
/// clause would be vacuously true and match every doc).
#[derive(Debug, Clone, PartialEq)]
pub struct ElemMatch {
    pub field: String,
    pub filters: Vec<Filter>,
}

/// A query over one collection. Build it with the fluent methods, then run it
/// via [`crate::engine::Hako::query`].
///
/// ```
/// use hakodb::document::value::Value;
/// use hakodb::query::filter::Operator;
/// use hakodb::query::query::Query;
///
/// let query = Query::new("users")
///     .where_filter("age", Operator::Gte, Value::Int(18))
///     .order_by("age", true)
///     .limit(10);
///
/// assert_eq!(query.collection, "users");
/// assert_eq!(query.limit, Some(10));
/// ```
#[derive(Debug, Clone)]
pub struct Query {
    pub collection: String,
    pub filters: Vec<Filter>,
    pub or_groups: Vec<Vec<crate::query::filter::Filter>>,
    /// The **negated** groups (issue #503): each group is evaluated with
    /// its own logic and then negated - the row matches iff no group holds
    /// and no group is UNKNOWN (a value predicate over an absent field is
    /// UNKNOWN; a presence predicate is decided).
    pub not_groups: Vec<FilterGroup>,
    /// hakodb#71 F3 — elemMatch clauses, always And-combined with the
    /// rest of the filters. Verified at decode time by the matchers
    /// (scan fallback, no index acceleration initially).
    pub elem_match: Vec<ElemMatch>,
    pub order_by: Vec<OrderBy>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    pub projection: Vec<String>,
    /// The **distinct** fields (issue #675): the de-dup keys. The query
    /// keeps one row per distinct key - the **first** occurrence's values,
    /// in the engine's own row order. Empty = no de-dup (the default; the
    /// existing path is untouched).
    pub distinct: Vec<String>,
    pub aggregations: Vec<AggregateOp>, // Added this field
    /// The GROUP BY fields (issue #426). Stage 1: one field with a
    /// secondary index, counted from the posting lists.
    pub group_by: Vec<String>,

    pub start_at: Option<Vec<Value>>,
    pub start_after: Option<Vec<Value>>,
    pub end_at: Option<Vec<Value>>,
    pub end_before: Option<Vec<Value>>,
    /// ponytail: when true, blob-backed fields come back as `Value::BlobLink`
    /// (offset/len placeholders) instead of being inflated from the blob
    /// file. List views over docs with images skip MBs of reads per query;
    /// resolve on demand via `resolve_doc` / `hk_doc_resolve_blobs`.
    /// Default false — current eager behavior, zero risk to existing apps.
    pub defer_blobs: bool,
    /// ponytail: raw mode — `db.query_raw` returns storage-encoded bytes
    /// instead of decoded docs (opaque, version-scoped: decode with
    /// `HakoDoc::decode`, do not persist). Skips decode, filter
    /// re-verify and rayon dispatch; requires index-satisfied filters and
    /// ordering, else `query_raw` errors. Default false.
    pub raw: bool,
    /// #723: the index hint (diagnostic / escape hatch). `None` = the
    /// planner's own choice, unchanged. A hint names a secondary field or a
    /// composite by its fields joined with `,`; `Require` errors when the
    /// named index cannot legally serve the query, `Prefer` falls back.
    pub index_hint: Option<IndexHint>,
}

/// #723: which index a query asks for, and how hard it asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexHint {
    /// The secondary field name, or the composite's fields joined with `,`.
    pub index: String,
    pub mode: HintMode,
}

/// #723: how strictly an [`IndexHint`] is enforced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HintMode {
    /// Use the index when it can serve the query, else fall back to the
    /// planner's own choice.
    Prefer,
    /// Use the index or fail loudly - never silently ignore the hint.
    Require,
}

/// Aggregate function applied to the query result.
#[derive(Debug, Clone, PartialEq)]
pub enum AggregateOp {
    /// Number of matching rows.
    Count,
    /// Sum of a numeric field.
    Sum(String), 
    /// Average of a numeric field.
    Avg(String),
    /// Smallest numeric value of `field`; absent key when no doc has one.
    Min(String),
    /// Largest numeric value of `field`; absent key when no doc has one.
    Max(String),
    /// #720: number of distinct values of `field` (`COUNT(DISTINCT field)`).
    CountDistinct(String),
}

impl AggregateOp {
    /// The key the aggregate's value carries in the result map - `count`,
    /// `sum_<field>`, `avg_<field>`, `min_<field>`, `max_<field>`.
    ///
    /// The key is the engine's **result contract** (the FFI's JSON carries
    /// it), so every caller that reads the map - the HQL layer, the SDKs -
    /// names it the same way instead of repeating the format.
    pub fn result_key(&self) -> String {
        match self {
            AggregateOp::Count => "count".to_string(),
            AggregateOp::Sum(field) => format!("sum_{field}"),
            AggregateOp::Avg(field) => format!("avg_{field}"),
            AggregateOp::Min(field) => format!("min_{field}"),
            AggregateOp::Max(field) => format!("max_{field}"),
            AggregateOp::CountDistinct(field) => format!("count_distinct_{field}"),
        }
    }

    /// The field the aggregate reads - `None` for the row count.
    pub fn field(&self) -> Option<&str> {
        match self {
            AggregateOp::Count => None,
            AggregateOp::Sum(field)
            | AggregateOp::Avg(field)
            | AggregateOp::Min(field)
            | AggregateOp::Max(field)
            | AggregateOp::CountDistinct(field) => Some(field.as_str()),
        }
    }
}

/// One group of a grouped aggregation: the group key (the field and its
/// value) and the aggregate values of that group (issue #426).
///
/// ```
/// use hakodb::query::query::GroupRow;
/// use hakodb::document::value::Value;
///
/// let row = GroupRow {
///     key: vec![("tenant".to_string(), Value::String("t01".into()))],
///     values: [("count".to_string(), 42.0)].into_iter().collect(),
/// };
/// assert_eq!(row.values["count"], 42.0);
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct GroupRow {
    /// The group key: one `(field, value)` pair per GROUP BY field.
    pub key: Vec<(String, Value)>,
    /// The aggregate values: `"count"` (and, later, `"sum_<field>"` etc.).
    pub values: std::collections::HashMap<String, f64>,
}

impl Query {
    /// Start a query on `collection` with no filters.
    pub fn new(collection: &str) -> Self {
        Self {
            collection: collection.to_string(),
            filters: Vec::new(),
            or_groups: Vec::new(),
            not_groups: Vec::new(),
            elem_match: Vec::new(),
            order_by: Vec::new(),
            limit: None,
            offset: None, 
            projection: Vec::new(),
            distinct: Vec::new(),
            aggregations: Vec::new(), // Initialize
            group_by: Vec::new(),
            
            start_at: None,
            start_after: None,
            end_at: None,
            end_before: None,
            defer_blobs: false,
            raw: false,
            index_hint: None,
        }
    }

    /// Add an AND filter. Multiple calls are combined with AND.
    ///
    /// A [`Operator::Between`] filter (the bounds as
    /// `Value::Array([lo, hi])`) is desugared into the existing two range
    /// filters (`Gte` + `Lte`), so the planner, the plan cache and the
    /// index pushdown see the form they already know (issue #420). A
    /// malformed bounds value stays a `Between` filter and fails closed in
    /// the matcher.
    pub fn where_filter(mut self, field: &str, op: Operator, value: Value) -> Self {
        if op == Operator::Between {
            if let Value::Array(bounds) = &value {
                if let [lo, hi] = bounds.as_slice() {
                    self.filters.push(Filter {
                        field: field.to_string(),
                        op: Operator::Gte,
                        value: lo.clone(),
                    });
                    self.filters.push(Filter {
                        field: field.to_string(),
                        op: Operator::Lte,
                        value: hi.clone(),
                    });
                    return self;
                }
            }
        }
        self.filters.push(Filter {
            field: field.to_string(),
            op,
            value,
        });
        self
    }

    /// Shortcut for `where_filter(field, Operator::Eq, value)`.
    pub fn where_eq(self, field: &str, value: Value) -> Self {
        self.where_filter(field, Operator::Eq, value)
    }

    /// Two-sided range: `lo <= field <= hi`, inclusive on both ends
    /// (issue #420).
    pub fn where_between(self, field: &str, lo: Value, hi: Value) -> Self {
        self.where_filter(field, Operator::Between, Value::Array(vec![lo, hi]))
    }

    /// **Every element** of the array at `field` satisfies the predicate
    /// (issue #612): `op` is applied to each element with the same
    /// comparator the inline path uses (`Contains`, `Gt`, `Eq`, ...).
    ///
    /// The field must carry an **array**; a missing field, a non-array
    /// value and an **empty** array fail closed.
    pub fn where_array_all(self, field: &str, op: Operator, value: Value) -> Self {
        self.where_filter(
            field,
            Operator::ArrayAll,
            crate::query::filter::array_all_predicate(op, value),
        )
    }

    /// The array at `field` contains **every** value of `values` (issue
    /// #612) - the mirror of `ArrayContainsAny`.
    ///
    /// The membership test is `ArrayContainsAny`'s (the values compare
    /// equal); an **empty** list fails closed.
    pub fn where_array_contains_all(self, field: &str, values: Vec<Value>) -> Self {
        self.where_filter(field, Operator::ArrayContainsAll, Value::Array(values))
    }

    /// `NOT (filters...)` - the filters are AND-combined, then negated
    /// (issue #503).
    ///
    /// The negation is **three-valued**: a value predicate over an absent
    /// field is UNKNOWN and rejects the row (the unified-match rule - a
    /// missing field rejects); a **presence** predicate (`Exists`,
    /// `IsNull`, `IsNotNull`) is decided on an absent field, so
    /// `NOT EXISTS` matches the rows without the field.
    ///
    /// An **empty** group is refused (the query fails with an error): it
    /// would be vacuously true and its negation would match every row.
    pub fn where_not(mut self, filters: Vec<Filter>) -> Self {
        self.not_groups.push(FilterGroup {
            logic: FilterLogic::And,
            filters,
        });
        self
    }

    /// `NOT (a OR b)` - the filters are OR-combined, then negated
    /// (issue #503). Same three-valued rule as [`Query::where_not`].
    pub fn where_not_any(mut self, filters: Vec<Filter>) -> Self {
        self.not_groups.push(FilterGroup {
            logic: FilterLogic::Or,
            filters,
        });
        self
    }

    /// Group the aggregation by `field` (issue #426). Stage 1: one field
    /// with a secondary index, counted from the posting lists. Stage 2
    /// (#595): any field, any filter, any aggregate - a hash grouping.
    ///
    /// The grouped result is ordered by the group key (ascending) unless
    /// the query carries an ORDER BY on the same field; `LIMIT`/`OFFSET`
    /// apply to the **groups**.
    pub fn group_by(mut self, field: &str) -> Self {
        self.group_by.push(field.to_string());
        self
    }

    /// Sort by one field. Call repeatedly for multiple keys.
    pub fn order_by(mut self, field: &str, ascending: bool) -> Self {
        self.order_by.push(OrderBy {
            field: field.to_string(),
            ascending,
        });
        self
    }

    /// Return at most `n` rows.
    pub fn limit(mut self, n: usize) -> Self {
        self.limit = Some(n);
        self
    }

    /// Skip the first `offset` rows after filtering and ordering.
    pub fn offset(mut self, offset: usize) -> Self { // <--- Fluent API
        self.offset = Some(offset);
        self
    }

    /// Keep only the named fields in returned documents.
    pub fn select_fields(mut self, fields: Vec<String>) -> Self {
        self.projection = fields;
        self
    }

    /// Append one field to the projection.
    pub fn select(mut self, field: &str) -> Self {
        self.projection.push(field.to_string());
        self
    }

    /// De-duplicate the rows by `field` (issue #675).
    ///
    /// The query keeps the **first** row of every distinct value, in the
    /// engine's own row order (the de-dup never reorders what survives).
    /// The `LIMIT`/`OFFSET` count **distinct** rows.
    ///
    /// The field must be among the projected fields - or the query must
    /// project nothing: a projected query decodes only the projected
    /// fields, so the engine could not read the value it de-duplicates on
    /// (the query is refused instead).
    ///
    /// ```
    /// use hakodb::query::query::Query;
    ///
    /// let query = Query::new("users").select("dept").distinct("dept");
    /// assert_eq!(query.distinct, vec!["dept".to_string()]);
    /// ```
    pub fn distinct(mut self, field: &str) -> Self {
        self.distinct.push(field.to_string());
        self
    }

    /// #723: prefer the named index (secondary field, or composite fields
    /// joined with `,`); falls back when it cannot serve the query.
    pub fn use_index(mut self, index: &str) -> Self {
        self.index_hint = Some(IndexHint {
            index: index.to_string(),
            mode: HintMode::Prefer,
        });
        self
    }

    /// #723: require the named index; the query errors when it cannot
    /// legally serve the shape (never silently ignored).
    pub fn require_index(mut self, index: &str) -> Self {
        self.index_hint = Some(IndexHint {
            index: index.to_string(),
            mode: HintMode::Require,
        });
        self
    }

    pub fn composite_fields(&self) -> Vec<String> {
        self.filters.iter().map(|f| f.field.clone()).collect()
    }

    /// Add an aggregate operation to the query result.
    pub fn aggregate(mut self, op: AggregateOp) -> Self {
        self.aggregations.push(op);
        self
    }

    /// hakodb#71 F3 — element match: an element of the array at `field`
    /// satisfying ALL `filters` (element-relative paths). See `ElemMatch`.
    /// Require an array field to contain an element matching all sub-filters.
    pub fn elem_match(mut self, field: &str, filters: Vec<Filter>) -> Self {
        self.elem_match.push(ElemMatch {
            field: field.to_string(),
            filters,
        });
        self
    }

    /// Keyset cursor: resume strictly after the given order-by values.
    pub fn start_after(mut self, values: Vec<Value>) -> Self {
        self.start_after = Some(values);
        self
    }

    /// Return blob-backed fields as `Value::BlobLink` placeholders instead
    /// of inflating them. See field docs.
    /// Return blob-backed fields as `BlobLink` placeholders instead of bytes.
    pub fn defer_blobs(mut self, defer: bool) -> Self {
        self.defer_blobs = defer;
        self
    }

    /// Raw mode: return storage-encoded bytes via `db.query_raw` instead of
    /// decoded docs. See field docs for the contract.
    /// Request storage-encoded bytes instead of decoded docs. Requires
    /// index-satisfied filters and ordering; see `Hako::query_raw`.
    pub fn raw(mut self, raw: bool) -> Self {
        self.raw = raw;
        self
    }

    /// Add an OR group. Each call starts a new group; groups are ANDed with
    /// the `where_filter` clauses.
    pub fn or_where(mut self, field: &str, op: Operator, value: Value) -> Self {
        // Simple logic: add to the last group or start a new one
        self.or_groups.push(vec![crate::query::filter::Filter {
            field: field.to_string(),
            op,
            value,
        }]);
        self
    }
}
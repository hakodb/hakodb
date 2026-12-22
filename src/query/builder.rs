use crate::document::hako_doc::HakoDoc;
use crate::document::value::Value;
use crate::engine::Hako;
use crate::query::query::{Query, AggregateOp};
use crate::query::filter::Operator;
use crate::error::Result;

/// Entry point for the fluent API: db.collection("users")
pub struct Collection<'a> {
    db: &'a Hako,
    name: String,
}

impl<'a> Collection<'a> {
    pub fn new(db: &'a Hako, name: &str) -> Self {
        Self { db, name: name.to_string() }
    }

    /// Start a query: db.collection("users").where_eq("active", true)
    pub fn where_eq(self, field: &str, value: impl Into<Value>) -> QueryBuilder<'a> {
        QueryBuilder::new(self.db, self.name).where_eq(field, value)
    }

    /// Get all documents in collection
    pub fn all(self) -> QueryBuilder<'a> {
        QueryBuilder::new(self.db, self.name)
    }

    /// Direct access to document by ID
    pub fn doc(self, id: &str) -> Result<Option<HakoDoc>> {
        self.db.get(&self.name, id)
    }
}

/// Marker filter constructor (shared by the builder method and direct
/// `Query::where_filter` users): anchor collection rides the filter
/// field, the walk rides a Map value (`id`, `dir` 0/1/2, `edge`?,
/// `depth`, Phase B `via`?/`weight`?).
pub fn traverse_filter(
    start_col: &str,
    start_id: &str,
    direction: crate::index::traverse::TraverseDir,
    edge_field: Option<&str>,
    max_depth: usize,
) -> crate::query::filter::Filter {
    traverse_marker(start_col, start_id, direction, edge_field, max_depth, None, None)
}

/// Weighted variant: `via_edge` names the edge collection, `weight`
/// names its numeric prop (Dijkstra ordering).
pub fn traverse_filter_weighted(
    start_col: &str,
    start_id: &str,
    direction: crate::index::traverse::TraverseDir,
    edge_field: Option<&str>,
    max_depth: usize,
    via_edge: &str,
    weight_field: Option<&str>,
) -> crate::query::filter::Filter {
    traverse_marker(
        start_col,
        start_id,
        direction,
        edge_field,
        max_depth,
        Some(via_edge),
        weight_field,
    )
}

fn traverse_marker(
    start_col: &str,
    start_id: &str,
    direction: crate::index::traverse::TraverseDir,
    edge_field: Option<&str>,
    max_depth: usize,
    via_edge: Option<&str>,
    weight_field: Option<&str>,
) -> crate::query::filter::Filter {
    let dir_n = match direction {
        crate::index::traverse::TraverseDir::Outgoing => 0,
        crate::index::traverse::TraverseDir::Incoming => 1,
        crate::index::traverse::TraverseDir::Both => 2,
    };
    let mut pairs: Vec<(std::sync::Arc<str>, Value)> = vec![
        (std::sync::Arc::from("id"), Value::String(start_id.into())),
        (std::sync::Arc::from("dir"), Value::Int(dir_n)),
        (
            std::sync::Arc::from("depth"),
            Value::Int(max_depth as i64),
        ),
    ];
    if let Some(f) = edge_field {
        pairs.push((std::sync::Arc::from("edge"), Value::String(f.into())));
    }
    if let Some(v) = via_edge {
        pairs.push((std::sync::Arc::from("via"), Value::String(v.into())));
    }
    if let Some(w) = weight_field {
        pairs.push((std::sync::Arc::from("weight"), Value::String(w.into())));
    }
    crate::query::filter::Filter {
        field: start_col.to_string(),
        op: Operator::Traverse,
        value: Value::Map(pairs),
    }
}

/// The stateful builder that carries the query and the database reference
pub struct QueryBuilder<'a> {
    db: &'a Hako,
    query: Query,
}

impl<'a> QueryBuilder<'a> {
    pub fn new(db: &'a Hako, collection: String) -> Self {
        Self {
            db,
            query: Query::new(&collection),
        }
    }

    // --- Fluent Filter Methods ---

    pub fn where_filter(mut self, field: &str, op: Operator, value: impl Into<Value>) -> Self {
        self.query = self.query.where_filter(field, op, value.into());
        self
    }

    pub fn where_eq(self, field: &str, value: impl Into<Value>) -> Self {
        self.where_filter(field, Operator::Eq, value)
    }

    pub fn where_gt(self, field: &str, value: impl Into<Value>) -> Self {
        self.where_filter(field, Operator::Gt, value)
    }

    /// Two-sided range: `lo <= field <= hi`, inclusive on both ends
    /// (issue #420). The bounds ride as one `Between` filter and are
    /// desugared into the two range filters the planner already knows.
    pub fn where_between(self, field: &str, lo: impl Into<Value>, hi: impl Into<Value>) -> Self {
        self.where_filter(field, Operator::Between, Value::Array(vec![lo.into(), hi.into()]))
    }

    /// The field is present and its value is `Null` (issue #502). An absent
    /// field does not match.
    pub fn where_is_null(self, field: &str) -> Self {
        self.where_filter(field, Operator::IsNull, Value::Null)
    }

    /// The field is present and its value is not `Null` (issue #502). An
    /// absent field does not match.
    pub fn where_is_not_null(self, field: &str) -> Self {
        self.where_filter(field, Operator::IsNotNull, Value::Null)
    }

    /// The field is present, whatever its value (issue #502). An absent
    /// field does not match.
    pub fn where_exists(self, field: &str) -> Self {
        self.where_filter(field, Operator::Exists, Value::Null)
    }

    /// `NOT (a AND b)` - the filters are AND-combined, then negated
    /// (issue #503).
    ///
    /// The negation is three-valued: a value predicate over an absent field
    /// is UNKNOWN and rejects the row; a presence predicate is decided on an
    /// absent field, so `NOT EXISTS` matches the rows without the field.
    pub fn where_not(mut self, filters: Vec<crate::query::filter::Filter>) -> Self {
        self.query = self.query.where_not(filters);
        self
    }

    /// `NOT (a OR b)` - the filters are OR-combined, then negated
    /// (issue #503). Same three-valued rule as [`QueryBuilder::where_not`].
    pub fn where_not_any(mut self, filters: Vec<crate::query::filter::Filter>) -> Self {
        self.query = self.query.where_not_any(filters);
        self
    }

    /// KNN filter: `query` f32s ride the filter as LE Binary (same carrier
    /// as stored embeddings); k rides `.limit(k)`.
    pub fn where_near(self, field: &str, query: &[f32]) -> Self {
        self.where_filter(
            field,
            Operator::Near,
            Value::Binary(crate::index::vector::encode_f32s(query)),
        )
    }

    /// Graph-traversal marker (issue #53): BFS from (`start_col`,
    /// `start_id`) in `direction`, following `edge_field` (None = any ref
    /// field), up to `max_depth` (1..=32, hard error outside). Hits are
    /// filtered to the queried collection; cross-collection paths ride
    /// `find_paths`. Result cap rides `.limit(n)` (default 100 when
    /// unset). Incoming needs `create_traverse_index` on the anchor
    /// collection (fail-closed empty otherwise).
    pub fn where_traverse(
        self,
        start_col: &str,
        start_id: &str,
        direction: crate::index::traverse::TraverseDir,
        edge_field: Option<&str>,
        max_depth: usize,
    ) -> Self {
        let f = traverse_marker(start_col, start_id, direction, edge_field, max_depth, None, None);
        self.where_filter(&f.field.clone(), f.op, f.value)
    }

    /// Weighted variant (Phase B): `via_edge` names the edge collection,
    /// `weight` its numeric prop — Dijkstra ordering instead of BFS.
    #[allow(clippy::too_many_arguments)]
    pub fn where_traverse_weighted(
        self,
        start_col: &str,
        start_id: &str,
        direction: crate::index::traverse::TraverseDir,
        edge_field: Option<&str>,
        max_depth: usize,
        via_edge: &str,
        weight_field: Option<&str>,
    ) -> Self {
        let f = traverse_marker(
            start_col,
            start_id,
            direction,
            edge_field,
            max_depth,
            Some(via_edge),
            weight_field,
        );
        self.where_filter(&f.field.clone(), f.op, f.value)
    }

    pub fn order_by(mut self, field: &str, ascending: bool) -> Self {
        self.query = self.query.order_by(field, ascending);
        self
    }

    pub fn limit(mut self, n: usize) -> Self {
        self.query = self.query.limit(n);
        self
    }

    pub fn offset(mut self, n: usize) -> Self {
        self.query = self.query.offset(n);
        self
    }

    pub fn select(mut self, fields: &[&str]) -> Self {
        for f in fields { self.query = self.query.select(f); }
        self
    }

    // --- Terminal Execution Methods (Querying) ---

    /// Execute the query and return documents
    pub fn get(self) -> Result<Vec<(String, HakoDoc)>> {
        self.db.query(self.query)
    }

    /// Execute and return only the first document
    pub fn first(mut self) -> Result<Option<(String, HakoDoc)>> {
        self.query.limit = Some(1);
        let mut results = self.db.query(self.query)?;
        Ok(results.pop())
    }

    // --- Terminal Execution Methods (Aggregates) ---

    pub fn count(mut self) -> Result<f64> {
        self.query.aggregations = vec![AggregateOp::Count];
        let res = self.db.execute_aggregation(self.query)?;
        Ok(*res.get("count").unwrap_or(&0.0))
    }

    pub fn sum(mut self, field: &str) -> Result<f64> {
        self.query.aggregations = vec![AggregateOp::Sum(field.to_string())];
        let res = self.db.execute_aggregation(self.query)?;
        Ok(*res.get(&format!("sum_{}", field)).unwrap_or(&0.0))
    }

    pub fn avg(mut self, field: &str) -> Result<f64> {
        self.query.aggregations = vec![AggregateOp::Avg(field.to_string())];
        let res = self.db.execute_aggregation(self.query)?;
        Ok(*res.get(&format!("avg_{}", field)).unwrap_or(&0.0))
    }

    /// `None` when no matching document has a numeric `field`.
    pub fn min(mut self, field: &str) -> Result<Option<f64>> {
        self.query.aggregations = vec![AggregateOp::Min(field.to_string())];
        let res = self.db.execute_aggregation(self.query)?;
        Ok(res.get(&format!("min_{}", field)).copied())
    }

    /// `None` when no matching document has a numeric `field`.
    pub fn max(mut self, field: &str) -> Result<Option<f64>> {
        self.query.aggregations = vec![AggregateOp::Max(field.to_string())];
        let res = self.db.execute_aggregation(self.query)?;
        Ok(res.get(&format!("max_{}", field)).copied())
    }

    /// #720: the number of distinct values of `field` (`COUNT(DISTINCT field)`).
    pub fn count_distinct(mut self, field: &str) -> Result<f64> {
        self.query.aggregations = vec![AggregateOp::CountDistinct(field.to_string())];
        let res = self.db.execute_aggregation(self.query)?;
        Ok(res.get(&format!("count_distinct_{}", field)).copied().unwrap_or(0.0))
    }

    /// Group the aggregation by `field` (issue #426). Stage 1: one field
    /// with a secondary index.
    pub fn group_by(mut self, field: &str) -> Self {
        self.query.group_by.push(field.to_string());
        self
    }

    /// The grouped count: one row per group, ordered by the group key.
    pub fn group_count(mut self) -> Result<Vec<crate::query::query::GroupRow>> {
        self.query.aggregations = vec![AggregateOp::Count];
        self.db.execute_grouped_aggregation(self.query)
    }

    /// The keyed join (issue #430): the outer query joined with the inner
    /// collection. The LIMIT/OFFSET count the **joined** rows.
    pub fn join_rows(self, join: crate::query::join::Join) -> Result<Vec<crate::query::join::JoinRow>> {
        self.db.join(self.query, join)
    }

    // --- Terminal Execution Methods (Chained Mutations) ---

    /// Delete all documents matching this query
    pub fn delete(self) -> Result<usize> {
        let results = self.db.query(self.query.clone())?;
        let count = results.len();
        if count == 0 { return Ok(0); }

        let mutations = results.into_iter()
            .map(|(id, _)| crate::engine::BatchMutation::Delete {
                collection: self.query.collection.clone(),
                doc_id: id,
            })
            .collect();

        self.db.write_batch(mutations)?;
        Ok(count)
    }

    /// Update all documents matching this query with the provided fields
    pub fn patch(self, updates: Vec<(String, Value)>) -> Result<usize> {
        let results = self.db.query(self.query.clone())?;
        let count = results.len();
        if count == 0 { return Ok(0); }

        let mutations = results.into_iter()
            .map(|(id, _)| crate::engine::BatchMutation::Patch {
                collection: self.query.collection.clone(),
                doc_id: id,
                updates: updates.clone(),
            })
            .collect();

        self.db.write_batch(mutations)?;
        Ok(count)
    }
}
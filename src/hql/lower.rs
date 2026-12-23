//! The lowering: the HQL AST -> the engine's calls.
//!
//! Every lowering is an existing API call - the planner, the index selection,
//! the residual filters, the cursor window and the ordering are the engine's.
//! A shape the engine cannot answer is **refused** with a plan error, never
//! silently re-associated (the study §7).

use crate::document::value::Value;
use crate::index::traverse::{TraverseDir, TraverseSpec, MAX_TRAVERSE_DEPTH};
use crate::query::builder::{traverse_filter, traverse_filter_weighted};
use crate::query::filter::{array_all_predicate, Filter, FilterGroup, FilterLogic, Operator};
use crate::query::order::OrderBy;
use crate::query::query::{ElemMatch, Query};

use super::ast::*;
use super::eval;
use super::{HqlError, HqlParams};

/// A lowered statement: the engine's query and the output plan.
#[derive(Debug, Clone)]
pub struct Lowered {
    /// The engine's query - the collection path's plan. The query path's
    /// commands (`SELECT`, `TRAVERSE`) carry the plan here; the other
    /// commands carry the collection only.
    pub query: Query,
    /// The point read, when the statement is one (`FROM collection/id`).
    pub point_read: Option<PointRead>,
    /// The output columns of the statement.
    pub projection: ProjectionPlan,
    /// The command the statement lowered to.
    pub command: Command,
}

/// The command a statement lowers to.
#[derive(Debug, Clone)]
pub enum Command {
    /// The query path - a `SELECT` or a `TRAVERSE`.
    Query,
    /// The aggregate commands - an aggregate-only or a grouped `SELECT`.
    Aggregate(AggregatePlan),
    /// The keyed join - a `JOIN`.
    Join(JoinPlan),
    /// The node walk - a `MATCH`.
    Match(MatchPlan),
    /// The vector KNN - a `NEAR`.
    Near(NearPlan),
    /// The text + vector fusion - a `HYBRID`.
    Hybrid(HybridPlan),
    /// An `INSERT` - one document into a collection.
    Insert(InsertPlan),
    /// An `UPDATE` - the fields to set over the matching documents.
    Update(UpdatePlan),
    /// A `DELETE` - the matching documents.
    Delete(DeletePlan),
    /// An `UPSERT` - the documents to write and the conflict target.
    Upsert(UpsertPlan),
    /// A `BATCH` block - the statements' mutations in one engine batch.
    Batch(BatchPlan),
    /// A `BEGIN` - the transaction starts.
    Begin,
    /// A `COMMIT` - the transaction's mutations are applied.
    Commit,
    /// A `ROLLBACK` - the transaction's mutations are dropped.
    Rollback,
    /// #754: a schema DDL statement (`SET` / `CLEAR` / `SHOW SCHEMA`) - a
    /// direct engine call.
    Schema(SchemaPlan),
    /// #755: an index DDL statement (`CREATE` / `DROP` / `SHOW INDEXES`) -
    /// a direct engine call.
    IndexDdl(IndexDdlPlan),
    /// #757: `EXPLAIN <read statement>` - the inner statement's lowered
    /// form, reported rather than executed.
    Explain(Box<Lowered>),
}

/// #755: the plan of an index DDL statement.
#[derive(Debug, Clone)]
pub struct IndexDdlPlan {
    /// The collection the statement addresses.
    pub collection: String,
    /// What the statement does.
    pub op: IndexDdlOp,
}

/// #755: the index DDL operations.
#[derive(Debug, Clone)]
pub enum IndexDdlOp {
    /// `CREATE ... INDEX` - declares the index.
    Create(IndexDecl),
    /// `DROP ... INDEX` - removes the index by its address.
    Drop(IndexDecl),
    /// `SHOW INDEXES <collection>` - lists the collection's indexes.
    Show,
}

/// #754: the plan of a schema DDL statement.
#[derive(Debug, Clone)]
pub struct SchemaPlan {
    /// The collection the statement addresses.
    pub collection: String,
    /// What the statement does.
    pub op: SchemaOp,
}

/// #754: the three schema DDL operations.
#[derive(Debug, Clone)]
pub enum SchemaOp {
    /// `SET SCHEMA` - replaces the schema with this validated declaration.
    Set(crate::schema::CollectionSchema),
    /// `CLEAR SCHEMA` - removes the schema.
    Clear,
    /// `SHOW SCHEMA` - reads the declaration.
    Show,
}

/// The plan of an aggregate command - the aggregate-only or the grouped one.
///
/// The two commands are the engine's two calls: `execute_aggregation` (the
/// group fields are empty) and `execute_grouped_aggregation`.
#[derive(Debug, Clone)]
pub struct AggregatePlan {
    /// The `GROUP BY` fields - empty for the aggregate-only command.
    pub group_fields: Vec<String>,
    /// The output columns of the aggregates, in the `SELECT`'s order.
    pub columns: Vec<AggregateColumn>,
    /// The `HAVING` filter over the groups - `None` when the command has
    /// no `HAVING`.
    pub having: Option<eval::HavingPlan>,
    /// The `LIMIT` - applied **after** the `HAVING` filter, so it stays out
    /// of the engine's query (the engine would cut the groups before the
    /// filter). `None` when the command has no `HAVING` - the engine's own
    /// call applies it then.
    pub limit: Option<usize>,
    /// The `OFFSET` - applied **after** the `HAVING` filter, like the
    /// limit.
    pub offset: Option<usize>,
}

/// One output column of an aggregate command.
///
/// The name is the output name (the alias, or the engine's key); the key
/// is the engine's own - the name the value carries in the result map.
#[derive(Debug, Clone)]
pub struct AggregateColumn {
    /// The output name - the alias, or the engine's key.
    pub name: String,
    /// The engine's key for the value (`count`, `sum_x`, ...).
    pub key: String,
}

/// The plan of a `JOIN` command - the engine's keyed join.
#[derive(Debug, Clone)]
pub struct JoinPlan {
    /// The engine's join clause - the inner side and the two keys.
    pub join: crate::query::join::Join,
}

/// The plan of an `INSERT` - the documents to write.
#[derive(Debug, Clone)]
pub struct InsertPlan {
    /// The collection to write into.
    pub collection: String,
    /// The documents - the id and the fields, per row.
    pub rows: Vec<WriteRowPlan>,
}

/// One row of a write plan - the document's id and its fields.
#[derive(Debug, Clone)]
pub struct WriteRowPlan {
    /// The document's id.
    pub doc_id: String,
    /// The document's fields - the object's members.
    pub fields: Vec<(String, Value)>,
}

/// The plan of an `UPDATE` - the fields to set.
#[derive(Debug, Clone)]
pub struct UpdatePlan {
    /// The collection to patch.
    pub collection: String,
    /// The fields to set - the engine's patch updates.
    pub updates: Vec<(String, Value)>,
}

/// The plan of a `DELETE`.
#[derive(Debug, Clone)]
pub struct DeletePlan {
    /// The collection to delete from.
    pub collection: String,
}

/// The plan of an `UPSERT` - the documents to write and the conflict target.
///
/// The conflict target's value is the field's value in the written
/// document, so the lookup is the engine's own query on that field.
#[derive(Debug, Clone)]
pub struct UpsertPlan {
    /// The collection to write into.
    pub collection: String,
    /// The conflict target - the **top-level** field that decides whether
    /// a document is inserted or updated.
    pub conflict_field: String,
    /// The documents - the id and the fields, per row.
    pub rows: Vec<WriteRowPlan>,
}

/// The plan of a `BATCH` block - the statements' mutations in one engine
/// batch.
///
/// The statements are the **lowered** forms: the query-shaped statements
/// need their query (the resolution is a read, before the batch is
/// applied), so the plan carries the whole lowered statement.
#[derive(Debug, Clone)]
pub struct BatchPlan {
    /// The block's statements - the write statements, in order.
    pub statements: Vec<Lowered>,
}

/// The plan of a `MATCH` - the node walk.
#[derive(Debug, Clone)]
pub struct MatchPlan {
    /// The anchor collection.
    pub collection: String,
    /// The anchor's document id.
    pub doc_id: String,
    /// The walk's spec - the engine's own (boxed: the spec is big, and the
    /// command enum carries the plans).
    pub spec: Box<TraverseSpec>,
}

/// The plan of a `NEAR` - the vector KNN.
#[derive(Debug, Clone)]
pub struct NearPlan {
    /// The collection to search.
    pub collection: String,
    /// The vector field.
    pub field: String,
    /// The query vector.
    pub vector: Vec<f32>,
    /// The most hits - the engine's `k`.
    pub k: usize,
}

/// The plan of a `HYBRID` - the text + vector fusion.
#[derive(Debug, Clone)]
pub struct HybridPlan {
    /// The collection to search.
    pub collection: String,
    /// The text field.
    pub text_field: String,
    /// The text query.
    pub text_query: String,
    /// The vector field.
    pub vector_field: String,
    /// The query vector.
    pub vector: Vec<f32>,
    /// The most hits - the engine's `k`.
    pub k: usize,
}

/// A lowered point read - the document id in a collection.
#[derive(Debug, Clone)]
pub struct PointRead {
    /// The collection.
    pub collection: String,
    /// The document's id.
    pub doc_id: String,
}

/// The output plan of a `SELECT`.
#[derive(Debug, Clone)]
pub struct ProjectionPlan {
    /// True for `SELECT *` - the whole document.
    pub all: bool,
    /// The output columns, in the `SELECT`'s order.
    pub columns: Vec<Column>,
}

/// One output column.
#[derive(Debug, Clone)]
pub struct Column {
    /// The output name - the alias, or the last segment of the path.
    pub name: String,
    /// The value of the column.
    pub expr: Expr,
}

/// Lower one statement into the engine's query and the output plan.
pub fn lower(stmt: &Stmt, params: &HqlParams) -> Result<Lowered, HqlError> {
    match stmt {
        Stmt::Select(select) => lower_select(select, params),
        Stmt::Join(join) => lower_join(join, params),
        Stmt::Traverse(traverse) => lower_traverse(traverse, params),
        Stmt::Match(command) => lower_match(command),
        Stmt::Near(near) => lower_near(near, params),
        Stmt::Hybrid(hybrid) => lower_hybrid(hybrid, params),
        Stmt::Insert(insert) => lower_insert(insert, params),
        Stmt::Update(update) => lower_update(update, params),
        Stmt::Delete(delete) => lower_delete(delete, params),
        Stmt::Upsert(upsert) => lower_upsert(upsert, params),
        Stmt::Batch(batch) => lower_batch(batch, params),
        Stmt::Begin => Ok(transaction_command(Command::Begin)),
        Stmt::Commit => Ok(transaction_command(Command::Commit)),
        Stmt::Rollback => Ok(transaction_command(Command::Rollback)),
        Stmt::SetSchema(decl) => lower_set_schema(decl, params),
        Stmt::ClearSchema(collection) => Ok(schema_plan(collection, SchemaOp::Clear)),
        Stmt::ShowSchema(collection) => Ok(schema_plan(collection, SchemaOp::Show)),
        Stmt::CreateIndex(decl) => lower_index_ddl(decl, true, params),
        Stmt::DropIndex(decl) => lower_index_ddl(decl, false, params),
        Stmt::ShowIndexes(collection) => Ok(index_ddl_plan(
            collection,
            IndexDdlOp::Show,
        )),
        Stmt::Explain(inner) => {
            let lowered = lower(inner, params)?;
            // Only a read statement has a plan to report (the parser already
            // refuses the other statements; the belt keeps a future variant
            // honest).
            match &lowered.command {
                Command::Query
                | Command::Aggregate(_)
                | Command::Join(_)
                | Command::Match(_)
                | Command::Near(_)
                | Command::Hybrid(_) => {}
                _ => {
                    return Err(plan_error(
                        "`EXPLAIN` explains a read statement only - a write, a DDL statement, a block or a transaction command is not explainable",
                    ))
                }
            }
            Ok(Lowered {
                query: lowered.query.clone(),
                point_read: lowered.point_read.clone(),
                projection: lowered.projection.clone(),
                command: Command::Explain(Box::new(lowered)),
            })
        }
    }
}

/// #755: the lowered form of an index DDL statement - no query.
fn index_ddl_plan(collection: &str, op: IndexDdlOp) -> Lowered {
    Lowered {
        query: Query::new(collection),
        point_read: None,
        projection: ProjectionPlan {
            all: true,
            columns: Vec::new(),
        },
        command: Command::IndexDdl(IndexDdlPlan {
            collection: collection.to_string(),
            op,
        }),
    }
}

/// #755: lower an index DDL statement. The vector clause's metric and
/// parameter members are validated and evaluated to constant literals here
/// (the engine validates dim/metric on create too); the rest is the
/// declaration itself.
fn lower_index_ddl(
    decl: &IndexDecl,
    create: bool,
    params: &HqlParams,
) -> Result<Lowered, HqlError> {
    if let Some(vector) = &decl.vector {
        if !matches!(vector.metric.as_str(), "cosine" | "l2" | "inner_product") {
            return Err(plan_error(&format!(
                "unknown vector metric `{}` - the metrics are cosine, l2, inner_product",
                vector.metric
            )));
        }
        for member in &vector.params {
            if !matches!(
                member.name.as_str(),
                "m" | "ef_construction" | "ef_search" | "binary_stage1"
            ) {
                return Err(plan_error(&format!(
                    "unknown vector parameter `{}` - the parameters are m, ef_construction, ef_search, binary_stage1",
                    member.name
                )));
            }
            let value = lower_value(&member.value, params)?;
            let ok = if member.name == "binary_stage1" {
                matches!(value, Value::Bool(_))
            } else {
                matches!(value, Value::Int(n) if n >= 0)
            };
            if !ok {
                return Err(plan_error(&format!(
                    "the vector parameter `{}` is {}",
                    member.name,
                    if member.name == "binary_stage1" { "a bool" } else { "a non-negative integer" }
                )));
            }
        }
    }
    // The evaluated literals ride the plan (the parser built them from
    // parameters or expressions); the execution reads them back.
    let mut resolved = decl.clone();
    if let Some(vector) = &mut resolved.vector {
        for member in &mut vector.params {
            let value = lower_value(&member.value, params)?;
            member.value = Expr::Literal(value);
        }
    }
    Ok(index_ddl_plan(
        &decl.collection,
        if create {
            IndexDdlOp::Create(resolved)
        } else {
            IndexDdlOp::Drop(resolved)
        },
    ))
}

/// #754: the lowered form of a schema DDL statement - no query.
fn schema_plan(collection: &str, op: SchemaOp) -> Lowered {
    Lowered {
        query: Query::new(collection),
        point_read: None,
        projection: ProjectionPlan {
            all: true,
            columns: Vec::new(),
        },
        command: Command::Schema(SchemaPlan {
            collection: collection.to_string(),
            op,
        }),
    }
}

/// #754: lower a `SET SCHEMA` declaration into the engine's schema, with
/// the kind and default validated here (the engine's `validate()` also
/// runs in `set_schema`).
fn lower_set_schema(
    decl: &SchemaDeclaration,
    params: &HqlParams,
) -> Result<Lowered, HqlError> {
    use crate::schema::{CollectionSchema, FieldKind, FieldRule};
    let mut fields = Vec::with_capacity(decl.fields.len());
    for field in &decl.fields {
        let kind = match field.kind.as_str() {
            "string" => FieldKind::String,
            "int" => FieldKind::Int,
            "float" => FieldKind::Float,
            "bool" => FieldKind::Bool,
            "null" => FieldKind::Null,
            "array" => FieldKind::Array,
            "map" => FieldKind::Map,
            "bytes" => FieldKind::Bytes,
            "timestamp" => FieldKind::Timestamp,
            "any" => FieldKind::Any,
            other => {
                return Err(plan_error(&format!(
                    "unknown field kind `{other}` for `{}`",
                    field.name
                )))
            }
        };
        let mut rule = FieldRule::new(field.name.clone(), kind);
        if field.required {
            rule = rule.required();
        }
        if let Some(expr) = &field.default {
            let value = lower_value(expr, params)?;
            if !kind.matches(&value) {
                return Err(plan_error(&format!(
                    "the default for `{}` is not a {}",
                    field.name,
                    kind.name()
                )));
            }
            rule = rule.with_default(value);
        }
        fields.push(rule);
    }
    Ok(schema_plan(&decl.collection, SchemaOp::Set(CollectionSchema::new(fields))))
}

/// The lowered form of a transaction command - no query, no output.
fn transaction_command(command: Command) -> Lowered {
    Lowered {
        query: Query::new(""),
        point_read: None,
        projection: ProjectionPlan {
            all: true,
            columns: Vec::new(),
        },
        command,
    }
}

/// Lower an `INSERT` - the documents to write.
fn lower_insert(insert: &Insert, params: &HqlParams) -> Result<Lowered, HqlError> {
    let collection = lower_mutation_target(&insert.collection)?;
    let mut rows = Vec::with_capacity(insert.rows.len());
    for row in &insert.rows {
        rows.push(lower_write_row(row, params)?);
    }
    Ok(Lowered {
        query: Query::new(&collection),
        point_read: None,
        projection: ProjectionPlan {
            all: true,
            columns: Vec::new(),
        },
        command: Command::Insert(InsertPlan { collection, rows }),
    })
}

/// Lower one write row - the document's id and its fields.
fn lower_write_row(row: &WriteRow, params: &HqlParams) -> Result<WriteRowPlan, HqlError> {
    let doc_id = match &row.doc_id {
        Some(expr) => match lower_value(expr, params)? {
            Value::String(text) => text,
            _ => return Err(plan_error("the document's id is a string")),
        },
        // The multi-row form's object without the reserved `ID` member.
        None => {
            return Err(plan_error(
                "each row needs the reserved `ID` member - the document's key",
            ))
        }
    };
    let mut fields = Vec::with_capacity(row.values.len());
    for member in &row.values {
        fields.push((member.name.clone(), lower_value(&member.value, params)?));
    }
    Ok(WriteRowPlan { doc_id, fields })
}

/// Lower an `UPDATE` - the fields to set, over the matching documents.
fn lower_update(update: &Update, params: &HqlParams) -> Result<Lowered, HqlError> {
    let collection = lower_mutation_target(&update.collection)?;
    let mut query = Query::new(&collection);
    if let Some(filter) = &update.filter {
        lower_bool(filter, params, &mut query)?;
    }
    let mut updates = Vec::with_capacity(update.assignments.len());
    for assignment in &update.assignments {
        // The engine's patch sets a **top-level** field: a dotted path
        // would need a read-modify-write, which the patch API cannot do.
        if assignment.path.contains('.') {
            return Err(plan_error(
                "the engine's patch sets a top-level field - a dotted path needs a read-modify-write",
            ));
        }
        updates.push((
            assignment.path.clone(),
            lower_value(&assignment.value, params)?,
        ));
    }
    Ok(Lowered {
        query,
        point_read: None,
        projection: ProjectionPlan {
            all: true,
            columns: Vec::new(),
        },
        command: Command::Update(UpdatePlan { collection, updates }),
    })
}

/// Lower a `DELETE` - the matching documents.
fn lower_delete(delete: &Delete, params: &HqlParams) -> Result<Lowered, HqlError> {
    let collection = lower_mutation_target(&delete.collection)?;
    let mut query = Query::new(&collection);
    if let Some(filter) = &delete.filter {
        lower_bool(filter, params, &mut query)?;
    }
    Ok(Lowered {
        query,
        point_read: None,
        projection: ProjectionPlan {
            all: true,
            columns: Vec::new(),
        },
        command: Command::Delete(DeletePlan { collection }),
    })
}

/// Lower an `UPSERT` - the documents to write and the conflict target.
fn lower_upsert(upsert: &Upsert, params: &HqlParams) -> Result<Lowered, HqlError> {
    let collection = lower_mutation_target(&upsert.collection)?;
    // The conflict target is a **top-level** field: the engine's filter
    // reads the top-level fields, and the unique index's fields are
    // top-level too.
    if upsert.conflict_field.contains('.') {
        return Err(plan_error("the conflict target must be a top-level field"));
    }
    let mut rows = Vec::with_capacity(upsert.rows.len());
    for row in &upsert.rows {
        let plan = lower_write_row(row, params)?;
        // The conflict target's value is the field's value in the written
        // document, so the field must be among the row's fields.
        if !plan.fields.iter().any(|(name, _)| *name == upsert.conflict_field) {
            return Err(plan_error("the conflict target's field must be in `VALUES`"));
        }
        rows.push(plan);
    }
    Ok(Lowered {
        query: Query::new(&collection),
        point_read: None,
        projection: ProjectionPlan {
            all: true,
            columns: Vec::new(),
        },
        command: Command::Upsert(UpsertPlan {
            collection,
            conflict_field: upsert.conflict_field.clone(),
            rows,
        }),
    })
}

/// Lower a `BATCH` block - the statements' mutations in one engine batch.
///
/// The block carries the **write** statements only: a read inside a block
/// would not see the block's own writes, so it is refused rather than
/// answer a stale row. A transaction command inside a block is refused
/// too - the transaction and the block are two batch shapes, not nested.
fn lower_batch(batch: &Batch, params: &HqlParams) -> Result<Lowered, HqlError> {
    let mut statements = Vec::with_capacity(batch.statements.len());
    for statement in &batch.statements {
        let lowered = lower(statement, params)?;
        match &lowered.command {
            Command::Insert(_)
            | Command::Update(_)
            | Command::Delete(_)
            | Command::Upsert(_) => {}
            Command::Begin | Command::Commit | Command::Rollback => {
                return Err(plan_error(
                    "a transaction command cannot run inside a `BATCH` block",
                ))
            }
            Command::Batch(_) => return Err(plan_error("a `BATCH` block cannot nest")),
            _ => return Err(plan_error("a `BATCH` block carries write statements only")),
        }
        statements.push(lowered);
    }
    Ok(Lowered {
        query: Query::new(""),
        point_read: None,
        projection: ProjectionPlan {
            all: true,
            columns: Vec::new(),
        },
        command: Command::Batch(BatchPlan { statements }),
    })
}

/// The collection of a mutation - a collection or the nested collection path.
///
/// A two-segment path is the **point read** (`SELECT * FROM c/id`) - a
/// mutation needs a collection, not one document.
fn lower_mutation_target(path: &CollectionPath) -> Result<String, HqlError> {
    if path.quoted {
        // A quoted identifier names a collection literally.
        return Ok(path.segments.join("/"));
    }
    match path.segments.len() {
        1 => Ok(path.segments[0].clone()),
        2 => Err(plan_error(
            "a mutation needs a collection - `c/id` is the point read (`SELECT * FROM c/id`)",
        )),
        // The nested collection path - the full path (the study §5).
        _ => Ok(path.segments.join("/")),
    }
}

/// Lower a `SELECT`.
fn lower_select(select: &Select, params: &HqlParams) -> Result<Lowered, HqlError> {
    let (collection, point_read) = lower_target(&select.collection)?;
    let mut query = Query::new(&collection);
    // A point read reads ONE document by id: the filtered path is the query
    // path (`FROM users`) - the engine has no id-filtered query to lower to.
    if point_read.is_some() {
        if select.filter.is_some() {
            return Err(plan_error(
                "a point read cannot carry a `WHERE` - the filtered path is the query path (`FROM users`)",
            ));
        }
        if !select.order_by.is_empty() {
            return Err(plan_error(
                "a point read cannot carry an `ORDER BY` - it reads one document",
            ));
        }
        if !select.cursor.is_empty() {
            return Err(plan_error(
                "a point read cannot carry a cursor - it reads one document",
            ));
        }
        if select.index_hint.is_some() {
            return Err(plan_error(
                "a point read cannot carry an index hint - it reads one document",
            ));
        }
    }
    // #753: the index hint rides the query (the builder's use_index /
    // require_index; the engine checks it on the query and aggregate paths).
    query.index_hint = select.index_hint.clone();
    if let Some(filter) = &select.filter {
        lower_bool(filter, params, &mut query)?;
    }
    for item in &select.order_by {
        query.order_by.push(OrderBy {
            field: item.path.clone(),
            ascending: item.ascending,
        });
    }
    query.limit = select.limit;
    query.offset = select.offset;
    for bound in &select.cursor {
        match bound {
            CursorBound::At(values) => query.start_at = Some(lower_values(values, params)?),
            CursorBound::After(values) => query.start_after = Some(lower_values(values, params)?),
            CursorBound::Before(values) => query.end_before = Some(lower_values(values, params)?),
            CursorBound::To(values) => query.end_at = Some(lower_values(values, params)?),
        }
    }
    // The `DISTINCT` keys (#693): the **selected fields** (the SQL rule:
    // `DISTINCT` applies to the projected row). The de-dup itself is the
    // engine's capability (#675) - the language only names the keys.
    let distinct = if select.distinct {
        if !select.aggregates.is_empty() {
            return Err(plan_error(
                "a `DISTINCT` cannot carry an aggregate - the aggregate answers a value, not a row set",
            ));
        }
        match &select.projection {
            Projection::All => {
                return Err(plan_error(
                    "a `DISTINCT` needs the named columns - the engine de-duplicates on the selected fields",
                ));
            }
            Projection::Items(items) => {
                let mut fields = Vec::with_capacity(items.len());
                for item in items {
                    match &item.expr {
                        Expr::Path(path) => fields.push(path.clone()),
                        _ => {
                            return Err(plan_error(
                                "a `DISTINCT` column must be a field - the engine de-duplicates on the selected fields",
                            ))
                        }
                    }
                }
                fields
            }
        }
    } else {
        Vec::new()
    };
    // The aggregate commands: the engine's two calls, not the query path.
    if !select.aggregates.is_empty() {
        return lower_aggregate(select, query, point_read, params);
    }
    // A `GROUP BY` without an aggregate is not the query path: the grouping
    // would be dropped, and the rows would be the documents - not the
    // groups. Refuse it rather than answer the wrong rows.
    if !select.group_by.is_empty() {
        return Err(plan_error(
            "a `GROUP BY` needs an aggregate - the grouped command answers the groups",
        ));
    }
    // A `HAVING` without an aggregate: the clause filters the **groups**,
    // and there are none - refuse it rather than ignore it.
    if select.having.is_some() {
        return Err(plan_error(
            "a `HAVING` needs an aggregate - the clause filters the groups",
        ));
    }
    let (all, columns) = match &select.projection {
        Projection::All => (true, Vec::new()),
        Projection::Items(items) => {
            let mut columns = Vec::new();
            for item in items {
                let (name, expr) = match &item.expr {
                    // A plain field reference is named by its last segment;
                    // an expression is named by its alias (the study §6).
                    Expr::Path(path) => (
                        item.alias
                            .clone()
                            .unwrap_or_else(|| last_segment(path).to_string()),
                        item.expr.clone(),
                    ),
                    _ => {
                        let alias = item.alias.clone().ok_or_else(|| {
                            plan_error("an expression needs an alias: `AS name`")
                        })?;
                        (alias, item.expr.clone())
                    }
                };
                check_params(&expr, params)?;
                columns.push(Column { name, expr });
            }
            (false, columns)
        }
    };
    // The engine's projection carries only the field paths - the pushdown is
    // preserved (the study §6).
    query.projection = referenced_paths(&columns);
    // The `DISTINCT` keys ride the query: the engine's de-dup (#675).
    query.distinct = distinct;
    Ok(Lowered {
        query,
        point_read,
        projection: ProjectionPlan { all, columns },
        command: Command::Query,
    })
}

/// Lower an aggregate command - the aggregate-only or the grouped one.
///
/// The two commands are the engine's two calls: `execute_aggregation` (the
/// group fields are empty) and `execute_grouped_aggregation`. The query
/// carries the ops and the group fields; the plan carries the output
/// columns.
fn lower_aggregate(
    select: &Select,
    mut query: Query,
    point_read: Option<PointRead>,
    params: &HqlParams,
) -> Result<Lowered, HqlError> {
    if point_read.is_some() {
        return Err(plan_error(
            "a point read cannot carry an aggregate - it reads one document",
        ));
    }
    let grouped = !select.group_by.is_empty();
    // The `HAVING` filters the **groups**: the aggregate-only command
    // answers one row, and there are no groups to filter.
    if select.having.is_some() && !grouped {
        return Err(plan_error(
            "a `HAVING` needs a `GROUP BY` - the aggregate-only command answers one row",
        ));
    }
    // The cursor's window would run over the **unfiltered** groups (the
    // engine's window), and SQL's runs after the filter.
    if select.having.is_some() && !select.cursor.is_empty() {
        return Err(plan_error(
            "a `HAVING` cannot carry a cursor - the cursor's window would run over the unfiltered groups",
        ));
    }
    // The plain columns: with a grouping they are the group keys; without
    // one, the aggregate-only command answers one row and cannot carry a
    // plain column.
    let plain = match &select.projection {
        Projection::All => {
            return Err(plan_error("`SELECT *` cannot carry an aggregate"));
        }
        Projection::Items(items) => {
            let mut paths = Vec::with_capacity(items.len());
            for item in items {
                match &item.expr {
                    Expr::Path(path) => paths.push(path.clone()),
                    _ => {
                        return Err(plan_error(
                            "an aggregate command's column must be a field - the groups are the fields",
                        ))
                    }
                }
            }
            paths
        }
    };
    if grouped {
        for path in &plain {
            if !select.group_by.iter().any(|field| field == path) {
                return Err(plan_error(&format!(
                    "the column `{path}` is not a GROUP BY field"
                )));
            }
        }
    } else if !plain.is_empty() {
        return Err(plan_error(
            "an aggregate-only SELECT cannot carry a plain column - use `GROUP BY`",
        ));
    }
    // The aggregate-only command answers **one** row: the engine's flat
    // aggregation ignores the order, the limit and the cursor, so a query
    // carrying them would answer something else than it says.
    if !grouped {
        if !select.order_by.is_empty() {
            return Err(plan_error(
                "an aggregate-only SELECT cannot carry an `ORDER BY` - it answers one row",
            ));
        }
        if select.limit.is_some() || select.offset.is_some() {
            return Err(plan_error(
                "an aggregate-only SELECT cannot carry a `LIMIT`/`OFFSET` - it answers one row",
            ));
        }
        if !select.cursor.is_empty() {
            return Err(plan_error(
                "an aggregate-only SELECT cannot carry a cursor - it answers one row",
            ));
        }
    }
    let mut columns = Vec::with_capacity(select.aggregates.len());
    for item in &select.aggregates {
        // #681: the flat aggregation now reads a nested field through
        // `get_path` like the grouped fold, so a dotted path is no longer
        // refused here (it used to be, while the engine answered 0).
        query.aggregations.push(item.op.clone());
        let key = item.op.result_key();
        let name = item.alias.clone().unwrap_or_else(|| key.clone());
        columns.push(AggregateColumn { name, key });
    }
    query.group_by = select.group_by.clone();
    // The `HAVING`: the language's own filter over the groups (the engine
    // has no such call).
    let having = match &select.having {
        Some(expr) => {
            let having = lower_having(expr, params)?;
            // The clause names the **output columns**: the group key columns
            // (named by their last segment) + the aggregate columns (the
            // alias or the engine's key). A name outside them is refused -
            // the filter would read a column no row carries.
            let mut known: Vec<&str> = select
                .group_by
                .iter()
                .map(|field| last_segment(field))
                .collect();
            known.extend(columns.iter().map(|column| column.name.as_str()));
            let mut named = Vec::new();
            eval::having_fields(&having, &mut named);
            for field in named {
                if !known.contains(&field.as_str()) {
                    return Err(plan_error(&format!(
                        "the `HAVING` names `{field}` - the group's row carries {}",
                        known
                            .iter()
                            .map(|name| format!("`{name}`"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )));
                }
            }
            Some(having)
        }
        None => None,
    };
    // The `HAVING` filters the groups **before** the `LIMIT`/`OFFSET` (SQL's
    // order), so the limit/offset stay out of the engine's query and the
    // language applies them after the filter.
    let (limit, offset) = if having.is_some() {
        let limit = select.limit;
        let offset = select.offset;
        query.limit = None;
        query.offset = None;
        (limit, offset)
    } else {
        (None, None)
    };
    Ok(Lowered {
        query,
        point_read: None,
        projection: ProjectionPlan {
            all: false,
            columns: Vec::new(),
        },
        command: Command::Aggregate(AggregatePlan {
            group_fields: select.group_by.clone(),
            columns,
            having,
            limit,
            offset,
        }),
    })
}

/// Lower the `HAVING` - the filter over the **groups**.
///
/// The predicates are the engine's `Filter`s (the engine's comparison
/// semantics); the boolean shape is the language's own, because the engine
/// has no filter over the groups.
fn lower_having(expr: &BoolExpr, params: &HqlParams) -> Result<eval::HavingPlan, HqlError> {
    match expr {
        BoolExpr::And(left, right) => Ok(eval::HavingPlan::All(vec![
            lower_having(left, params)?,
            lower_having(right, params)?,
        ])),
        BoolExpr::Or(left, right) => Ok(eval::HavingPlan::Any(vec![
            lower_having(left, params)?,
            lower_having(right, params)?,
        ])),
        BoolExpr::Not(inner) => Ok(eval::HavingPlan::Not(Box::new(lower_having(
            inner, params,
        )?))),
        BoolExpr::Predicate(predicate) => {
            // The element shapes are the document matcher's shapes: a
            // group's row carries no arrays.
            match predicate {
                Predicate::ElemMatch { .. }
                | Predicate::ArrayAnyOf { .. }
                | Predicate::ArrayAllOf { .. }
                | Predicate::ArrayAll { .. } => {
                    return Err(plan_error(
                        "a `HAVING` cannot carry an element shape - a group's row carries no arrays",
                    ))
                }
                _ => {}
            }
            match lower_predicate(predicate, params, false)? {
                LoweredPredicate::Filters(filters) => Ok(eval::HavingPlan::Filters(filters)),
                LoweredPredicate::ElemMatch(_) => unreachable!("the elemMatch shape is refused"),
            }
        }
    }
}

/// Lower a `JOIN` - the engine's keyed join.
///
/// The engine's join is an **inner** join: only the matched pairs come back
/// (the SQL default). The `WHERE` filters the **outer** rows, and the
/// `LIMIT`/`OFFSET` cut the **joined** rows (the engine's rule).
fn lower_join(command: &Join, params: &HqlParams) -> Result<Lowered, HqlError> {
    let outer = lower_join_target(&command.outer, "outer side")?;
    let inner = lower_join_target(&command.inner, "inner side")?;
    // The engine reads the outer row's key with a **top-level** fetch
    // (`HakoDoc::get`), so a dotted path would never match - refuse it
    // rather than answer no rows.
    if command.on_outer.contains('.') {
        return Err(plan_error(
            "the join's outer key must be a top-level field - the engine reads the outer row's top-level fields",
        ));
    }
    let on_inner = if command.on_inner.contains('.') {
        // The engine re-checks the inner row's key with a top-level fetch
        // too (a stale posting must not match).
        return Err(plan_error(
            "the join's inner key must be a top-level field - the engine re-checks the inner row's top-level fields",
        ));
    } else {
        command.on_inner.clone()
    };
    let mut query = Query::new(&outer);
    if let Some(filter) = &command.filter {
        lower_bool(filter, params, &mut query)?;
    }
    for item in &command.order_by {
        query.order_by.push(OrderBy {
            field: item.path.clone(),
            ascending: item.ascending,
        });
    }
    query.limit = command.limit;
    query.offset = command.offset;
    // The engine's join clause: the by-id shape (the inner document's id)
    // or the by-field shape (an indexed inner field).
    let join = if on_inner.is_empty() {
        crate::query::join::Join::by_id(&inner, &command.on_outer)
    } else {
        crate::query::join::Join::by_field(&inner, &command.on_outer, &on_inner)
    };
    Ok(Lowered {
        query,
        point_read: None,
        projection: ProjectionPlan {
            all: true,
            columns: Vec::new(),
        },
        command: Command::Join(JoinPlan { join }),
    })
}

/// Lower one side of a join - a collection or the nested collection path.
///
/// A two-segment path is the **point read** (`SELECT * FROM c/id`) - a join
/// side is a collection, not one document.
fn lower_join_target(path: &CollectionPath, side: &str) -> Result<String, HqlError> {
    if path.quoted {
        // A quoted identifier names a collection literally.
        return Ok(path.segments.join("/"));
    }
    match path.segments.len() {
        1 => Ok(path.segments[0].clone()),
        2 => Err(plan_error(&format!(
            "a join's {side} must be a collection - `c/id` is the point read"
        ))),
        _ => Ok(path.segments.join("/")),
    }
}

/// Lower a `TRAVERSE` - the reachable set over the query path.
///
/// The traverse is the engine's own traverse filter (the one the builder's
/// `where_traverse` builds), so the scan, the planner, the residual filters,
/// the ordering and the limit are the engine's.
fn lower_traverse(traverse: &Traverse, params: &HqlParams) -> Result<Lowered, HqlError> {
    let (collection, point_read) = lower_target(&traverse.anchor)?;
    let Some(point_read) = point_read else {
        return Err(plan_error(
            "a traverse needs an anchor - `TRAVERSE FROM collection/id`",
        ));
    };
    let depth = traverse.depth.unwrap_or(MAX_TRAVERSE_DEPTH);
    let direction = traverse_dir(traverse.direction);
    let marker = match &traverse.via {
        Some(via) => traverse_filter_weighted(
            &collection,
            &point_read.doc_id,
            direction,
            traverse.edge.as_deref(),
            depth,
            via,
            None,
        ),
        None => traverse_filter(
            &collection,
            &point_read.doc_id,
            direction,
            traverse.edge.as_deref(),
            depth,
        ),
    };
    let mut query = Query::new(&collection);
    query.filters.push(marker);
    if let Some(filter) = &traverse.filter {
        lower_bool(filter, params, &mut query)?;
    }
    // The engine's traverse scan answers **one conjunction**: it applies the
    // negated groups and the elemMatch clauses (the engine's fix, #641),
    // but the planner refuses the traverse plan for an OR group. HQL
    // refuses that shape rather than answer the wrong rows.
    if !query.or_groups.is_empty() {
        return Err(plan_error(
            "the traverse scan answers one conjunction - an OR group is not supported",
        ));
    }
    for item in &traverse.order_by {
        query.order_by.push(OrderBy {
            field: item.path.clone(),
            ascending: item.ascending,
        });
    }
    query.limit = traverse.limit;
    Ok(Lowered {
        query,
        point_read: None,
        // The traverse scan answers the documents, not the walk's metadata.
        projection: ProjectionPlan {
            all: true,
            columns: Vec::new(),
        },
        command: Command::Query,
    })
}

/// Lower a `MATCH` - the node walk with the paths.
fn lower_match(command: &Match) -> Result<Lowered, HqlError> {
    let (collection, point_read) = lower_target(&command.anchor)?;
    let Some(point_read) = point_read else {
        return Err(plan_error("a match needs an anchor - `MATCH collection/id`"));
    };
    let spec = TraverseSpec {
        direction: TraverseDir::Outgoing,
        edge_field: None,
        max_depth: command.depth.unwrap_or(MAX_TRAVERSE_DEPTH),
        limit: command.limit.unwrap_or(100),
        via_edge: command.via.clone(),
        weight_field: None,
        node_match: None,
        edge_type: None,
        edge_match: None,
        // The path rides in the `_path` column - the walk builds it.
        include_path: true,
        include_via: false,
    };
    Ok(Lowered {
        query: Query::new(&collection),
        point_read: None,
        projection: ProjectionPlan {
            all: true,
            columns: Vec::new(),
        },
        command: Command::Match(MatchPlan {
            collection,
            doc_id: point_read.doc_id,
            spec: Box::new(spec),
        }),
    })
}

/// Lower a `NEAR` - the vector KNN.
fn lower_near(near: &Near, params: &HqlParams) -> Result<Lowered, HqlError> {
    let vector = lower_vector(&near.vector, params)?;
    Ok(Lowered {
        query: Query::new(&near.collection),
        point_read: None,
        projection: ProjectionPlan {
            all: true,
            columns: Vec::new(),
        },
        command: Command::Near(NearPlan {
            collection: near.collection.clone(),
            field: near.field.clone(),
            vector,
            k: near.k,
        }),
    })
}

/// Lower a `HYBRID` - the text + vector fusion.
fn lower_hybrid(hybrid: &Hybrid, params: &HqlParams) -> Result<Lowered, HqlError> {
    let vector = lower_vector(&hybrid.vector, params)?;
    let text_query = match lower_value(&hybrid.text_query, params)? {
        Value::String(text) => text,
        _ => return Err(plan_error("the text query is a string")),
    };
    Ok(Lowered {
        query: Query::new(&hybrid.collection),
        point_read: None,
        projection: ProjectionPlan {
            all: true,
            columns: Vec::new(),
        },
        command: Command::Hybrid(HybridPlan {
            collection: hybrid.collection.clone(),
            text_field: hybrid.text_field.clone(),
            text_query,
            vector_field: hybrid.vector_field.clone(),
            vector,
            k: hybrid.k,
        }),
    })
}

/// Lower the query vector - a constant list of numbers or a parameter.
fn lower_vector(vector: &VectorQuery, params: &HqlParams) -> Result<Vec<f32>, HqlError> {
    match vector {
        VectorQuery::List(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(vector_number(&lower_value(item, params)?)?);
            }
            Ok(out)
        }
        VectorQuery::Param(name) => {
            let value = params
                .get(name)
                .ok_or_else(|| plan_error(&format!("parameter `${name}` was not bound")))?;
            match value {
                Value::Array(items) => items.iter().map(vector_number).collect(),
                _ => Err(plan_error("the vector parameter is a list of numbers")),
            }
        }
    }
}

/// A vector member - a number.
fn vector_number(value: &Value) -> Result<f32, HqlError> {
    match value {
        Value::Int(number) => Ok(*number as f32),
        Value::Float(number) => Ok(*number as f32),
        _ => Err(plan_error("the vector is a list of numbers")),
    }
}

/// The walk's direction - the engine's.
fn traverse_dir(direction: Direction) -> TraverseDir {
    match direction {
        Direction::Outgoing => TraverseDir::Outgoing,
        Direction::Incoming => TraverseDir::Incoming,
        Direction::Both => TraverseDir::Both,
    }
}

/// Lower the collection path: the collection, the point read or the nested
/// collection path (the path model of the study §5).
fn lower_target(path: &CollectionPath) -> Result<(String, Option<PointRead>), HqlError> {
    if path.quoted {
        // A quoted identifier names a collection literally - the derived
        // names of the storage model.
        return Ok((path.segments.join("/"), None));
    }
    match path.segments.len() {
        1 => Ok((path.segments[0].clone(), None)),
        2 => {
            let collection = path.segments[0].clone();
            let doc_id = path.segments[1].clone();
            Ok((
                collection.clone(),
                Some(PointRead { collection, doc_id }),
            ))
        }
        // The nested collection path: the **full** path
        // `{parent}/{doc_id}/{subcollection}` - the name the nested API
        // builds. The legacy derivation is never re-interpreted here: the
        // path is the collection's name, as it is in the storage.
        _ => Ok((path.segments.join("/"), None)),
    }
}

/// Lower the `WHERE` into the query's filter lists.
fn lower_bool(expr: &BoolExpr, params: &HqlParams, query: &mut Query) -> Result<(), HqlError> {
    let mut conjuncts = Vec::new();
    flatten_and(expr, &mut conjuncts);
    let mut or_groups = 0usize;
    for conjunct in conjuncts {
        match conjunct {
            BoolExpr::Predicate(predicate) => match lower_predicate(predicate, params, true)? {
                LoweredPredicate::Filters(filters) => query.filters.extend(filters),
                LoweredPredicate::ElemMatch(elem) => query.elem_match.push(elem),
            },
            BoolExpr::Or(..) => {
                or_groups += 1;
                if or_groups > 1 {
                    return Err(plan_error(
                        "two disjunctions are not supported - the engine answers one disjunction (`(a OR b) AND (c OR d)`)",
                    ));
                }
                let mut members = Vec::new();
                flatten_or(conjunct, &mut members);
                let mut group = Vec::new();
                for member in members {
                    match member {
                        BoolExpr::Predicate(predicate) => match lower_predicate(predicate, params, false)? {
                            LoweredPredicate::Filters(filters) => group.extend(filters),
                            LoweredPredicate::ElemMatch(_) => {
                                return Err(plan_error(
                                    "an elemMatch clause cannot sit in an OR group",
                                ))
                            }
                        },
                        BoolExpr::And(..) => {
                            return Err(plan_error(
                                "an OR group cannot contain a conjunction - `a OR (b AND c)` is not supported",
                            ))
                        }
                        BoolExpr::Not(_) => {
                            return Err(plan_error(
                                "an OR group cannot contain a negation - `a OR NOT b` is not supported",
                            ))
                        }
                        BoolExpr::Or(..) => {
                            return Err(plan_error("an OR group cannot contain another disjunction"))
                        }
                    }
                }
                query.or_groups.push(group);
            }
            BoolExpr::Not(inner) => {
                let group = lower_negated(inner, params)?;
                query.not_groups.push(group);
            }
            BoolExpr::And(..) => unreachable!("the AND chain is flattened"),
        }
    }
    Ok(())
}

/// Lower a negated group - the group is evaluated, then negated.
fn lower_negated(inner: &BoolExpr, params: &HqlParams) -> Result<FilterGroup, HqlError> {
    let (logic, members) = match inner {
        BoolExpr::Predicate(_) => (FilterLogic::And, vec![inner]),
        BoolExpr::Or(..) => {
            let mut members = Vec::new();
            flatten_or(inner, &mut members);
            (FilterLogic::Or, members)
        }
        BoolExpr::And(..) => {
            let mut members = Vec::new();
            flatten_and(inner, &mut members);
            (FilterLogic::And, members)
        }
        BoolExpr::Not(_) => return Err(plan_error("a double negation is not supported")),
    };
    let mut filters = Vec::new();
    for member in members {
        match member {
            BoolExpr::Predicate(predicate) => match lower_predicate(predicate, params, false)? {
                LoweredPredicate::Filters(mut group) => filters.append(&mut group),
                LoweredPredicate::ElemMatch(_) => {
                    return Err(plan_error(
                        "an elemMatch clause cannot sit in a negated group",
                    ))
                }
            },
            BoolExpr::Or(..) => {
                return Err(plan_error(
                    "a negated group cannot contain a disjunction",
                ))
            }
            BoolExpr::Not(_) => {
                return Err(plan_error(
                    "a negated group cannot contain a negation",
                ))
            }
            BoolExpr::And(..) => {
                return Err(plan_error(
                    "a negated group cannot contain a conjunction",
                ))
            }
        }
    }
    Ok(FilterGroup { logic, filters })
}

/// What a predicate lowers to.
enum LoweredPredicate {
    /// The filters of the predicate - a `BETWEEN` splits into its two bounds
    /// in an AND context (the engine's `where_filter` does the same).
    Filters(Vec<Filter>),
    /// The elemMatch clause of the predicate.
    ElemMatch(ElemMatch),
}

/// Lower one predicate.
fn lower_predicate(
    predicate: &Predicate,
    params: &HqlParams,
    split_between: bool,
) -> Result<LoweredPredicate, HqlError> {
    match predicate {
        Predicate::Compare { path, op, value } => Ok(LoweredPredicate::Filters(vec![Filter {
            field: path.clone(),
            op: compare_op(*op),
            value: lower_value(value, params)?,
        }])),
        Predicate::In {
            path,
            values,
            negated,
        } => Ok(LoweredPredicate::Filters(vec![Filter {
            field: path.clone(),
            op: if *negated {
                Operator::NotIn
            } else {
                Operator::In
            },
            value: Value::Array(lower_values(values, params)?),
        }])),
        Predicate::Between { path, lo, hi } => {
            let lo = lower_value(lo, params)?;
            let hi = lower_value(hi, params)?;
            if split_between {
                return Ok(LoweredPredicate::Filters(vec![
                    Filter {
                        field: path.clone(),
                        op: Operator::Gte,
                        value: lo,
                    },
                    Filter {
                        field: path.clone(),
                        op: Operator::Lte,
                        value: hi,
                    },
                ]));
            }
            Ok(LoweredPredicate::Filters(vec![Filter {
                field: path.clone(),
                op: Operator::Between,
                value: Value::Array(vec![lo, hi]),
            }]))
        }
        Predicate::Like { path, pattern } => Ok(LoweredPredicate::Filters(vec![Filter {
            field: path.clone(),
            op: Operator::Like,
            value: lower_value(pattern, params)?,
        }])),
        Predicate::Exists { path } => Ok(LoweredPredicate::Filters(vec![Filter {
            field: path.clone(),
            op: Operator::Exists,
            value: Value::Null,
        }])),
        Predicate::IsNull { path, negated } => Ok(LoweredPredicate::Filters(vec![Filter {
            field: path.clone(),
            op: if *negated {
                Operator::IsNotNull
            } else {
                Operator::IsNull
            },
            value: Value::Null,
        }])),
        Predicate::ElemMatch { path, filters } => {
            let mut lowered = Vec::new();
            for filter in filters {
                match lower_predicate(filter, params, false)? {
                    LoweredPredicate::Filters(mut group) => lowered.append(&mut group),
                    LoweredPredicate::ElemMatch(_) => {
                        return Err(plan_error("an elemMatch clause cannot be nested"))
                    }
                }
            }
            Ok(LoweredPredicate::ElemMatch(ElemMatch {
                field: path.clone(),
                filters: lowered,
            }))
        }
        Predicate::ArrayAnyOf { path, values } => Ok(LoweredPredicate::Filters(vec![Filter {
            field: path.clone(),
            op: Operator::ArrayContainsAny,
            value: Value::Array(lower_values(values, params)?),
        }])),
        Predicate::ArrayAllOf { path, values } => Ok(LoweredPredicate::Filters(vec![Filter {
            field: path.clone(),
            op: Operator::ArrayContainsAll,
            value: Value::Array(lower_values(values, params)?),
        }])),
        Predicate::ArrayAll { path, op, value } => Ok(LoweredPredicate::Filters(vec![Filter {
            field: path.clone(),
            op: Operator::ArrayAll,
            value: array_all_predicate(compare_op(*op), lower_value(value, params)?),
        }])),
    }
}

/// The engine's operator of an HQL comparison.
fn compare_op(op: CompareOp) -> Operator {
    match op {
        CompareOp::Eq => Operator::Eq,
        CompareOp::Ne => Operator::Ne,
        CompareOp::Gt => Operator::Gt,
        CompareOp::Gte => Operator::Gte,
        CompareOp::Lt => Operator::Lt,
        CompareOp::Lte => Operator::Lte,
        CompareOp::Contains => Operator::Contains,
        CompareOp::StartsWith => Operator::StartsWith,
        CompareOp::EndsWith => Operator::EndsWith,
    }
}

/// Lower a value: a **constant** expression.
///
/// The engine's filter values are constants, so the expression must not
/// read a field - a field reference here is a plan error. An expression
/// over the constants is evaluated here, at plan time.
fn lower_value(expr: &Expr, params: &HqlParams) -> Result<Value, HqlError> {
    if matches!(expr, Expr::Case { .. }) {
        return Err(plan_error(
            "`CASE` is a projection expression - it cannot be a filter value",
        ));
    }
    if contains_path(expr) {
        return Err(plan_error("a field path cannot be a value here"));
    }
    check_params(expr, params)?;
    match eval::eval(expr, &[], params) {
        Ok(Some(value)) => Ok(value),
        Ok(None) => Err(plan_error("the constant expression has no value")),
        Err(error) => Err(plan_error(&format!(
            "the constant expression cannot be evaluated: {}",
            error_message(&error)
        ))),
    }
}

/// Lower a list of values.
fn lower_values(exprs: &[Expr], params: &HqlParams) -> Result<Vec<Value>, HqlError> {
    exprs.iter().map(|e| lower_value(e, params)).collect()
}

/// Flatten an `AND` chain into its conjuncts.
fn flatten_and<'a>(expr: &'a BoolExpr, out: &mut Vec<&'a BoolExpr>) {
    match expr {
        BoolExpr::And(left, right) => {
            flatten_and(left, out);
            flatten_and(right, out);
        }
        other => out.push(other),
    }
}

/// Flatten an `OR` chain into its members.
fn flatten_or<'a>(expr: &'a BoolExpr, out: &mut Vec<&'a BoolExpr>) {
    match expr {
        BoolExpr::Or(left, right) => {
            flatten_or(left, out);
            flatten_or(right, out);
        }
        other => out.push(other),
    }
}

/// The field paths the projection reads - the engine's projection list.
///
/// The expressions' referenced paths count too: the evaluator sees only the
/// projected fields, so a path an expression reads must be projected (the
/// study §6).
fn referenced_paths(columns: &[Column]) -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();
    for column in columns {
        collect_paths(&column.expr, &mut paths);
    }
    paths
}

/// The paths an expression reads.
fn collect_paths(expr: &Expr, out: &mut Vec<String>) {
    match expr {
        Expr::Path(path) => {
            if !out.contains(path) {
                out.push(path.clone());
            }
        }
        Expr::Neg(inner) => collect_paths(inner, out),
        Expr::Binary { lhs, rhs, .. } => {
            collect_paths(lhs, out);
            collect_paths(rhs, out);
        }
        Expr::Call { args, .. } => {
            for arg in args {
                collect_paths(arg, out);
            }
        }
        Expr::Case { arms, else_expr } => {
            for (condition, value) in arms {
                collect_condition_paths(condition, out);
                collect_paths(value, out);
            }
            if let Some(else_expr) = else_expr {
                collect_paths(else_expr, out);
            }
        }
        Expr::Literal(_) | Expr::Param(_) => {}
    }
}

/// The paths a `CASE WHEN` condition reads.
fn collect_condition_paths(expr: &BoolExpr, out: &mut Vec<String>) {
    match expr {
        BoolExpr::And(lhs, rhs) | BoolExpr::Or(lhs, rhs) => {
            collect_condition_paths(lhs, out);
            collect_condition_paths(rhs, out);
        }
        BoolExpr::Not(inner) => collect_condition_paths(inner, out),
        BoolExpr::Predicate(predicate) => {
            let mut add = |path: &String| {
                if !out.contains(path) {
                    out.push(path.clone());
                }
            };
            match predicate {
                Predicate::Compare { path, .. }
                | Predicate::In { path, .. }
                | Predicate::Between { path, .. }
                | Predicate::Like { path, .. }
                | Predicate::Exists { path }
                | Predicate::IsNull { path, .. }
                | Predicate::ElemMatch { path, .. }
                | Predicate::ArrayAnyOf { path, .. }
                | Predicate::ArrayAllOf { path, .. }
                | Predicate::ArrayAll { path, .. } => add(path),
            }
        }
    }
}

/// Does the expression read a field?
fn contains_path(expr: &Expr) -> bool {
    match expr {
        Expr::Path(_) => true,
        Expr::Neg(inner) => contains_path(inner),
        Expr::Binary { lhs, rhs, .. } => contains_path(lhs) || contains_path(rhs),
        Expr::Call { args, .. } => args.iter().any(contains_path),
        // A `CASE` is a projection expression - it is never a filter value.
        Expr::Case { .. } => true,
        Expr::Literal(_) | Expr::Param(_) => false,
    }
}

/// Every parameter of the expression must be bound.
fn check_params(expr: &Expr, params: &HqlParams) -> Result<(), HqlError> {
    match expr {
        Expr::Param(name) => {
            if params.get(name).is_none() {
                return Err(plan_error(&format!("parameter `${name}` was not bound")));
            }
        }
        Expr::Neg(inner) => check_params(inner, params)?,
        Expr::Binary { lhs, rhs, .. } => {
            check_params(lhs, params)?;
            check_params(rhs, params)?;
        }
        Expr::Call { args, .. } => {
            for arg in args {
                check_params(arg, params)?;
            }
        }
        Expr::Case { arms, else_expr } => {
            for (condition, value) in arms {
                check_params_condition(condition, params)?;
                check_params(value, params)?;
            }
            if let Some(else_expr) = else_expr {
                check_params(else_expr, params)?;
            }
        }
        Expr::Path(_) | Expr::Literal(_) => {}
    }
    Ok(())
}

/// Every parameter of a `CASE WHEN` condition must be bound.
fn check_params_condition(expr: &BoolExpr, params: &HqlParams) -> Result<(), HqlError> {
    match expr {
        BoolExpr::And(lhs, rhs) | BoolExpr::Or(lhs, rhs) => {
            check_params_condition(lhs, params)?;
            check_params_condition(rhs, params)
        }
        BoolExpr::Not(inner) => check_params_condition(inner, params),
        BoolExpr::Predicate(predicate) => match predicate {
            Predicate::Compare { value, .. } => check_params(value, params),
            Predicate::In { values, .. }
            | Predicate::ArrayAnyOf { values, .. }
            | Predicate::ArrayAllOf { values, .. } => {
                for value in values {
                    check_params(value, params)?;
                }
                Ok(())
            }
            Predicate::Between { lo, hi, .. } => {
                check_params(lo, params)?;
                check_params(hi, params)
            }
            Predicate::Like { pattern, .. } | Predicate::ArrayAll { value: pattern, .. } => {
                check_params(pattern, params)
            }
            Predicate::Exists { .. } | Predicate::IsNull { .. } => Ok(()),
            Predicate::ElemMatch { filters, .. } => {
                for filter in filters {
                    check_params_condition(
                        &BoolExpr::Predicate(filter.clone()),
                        params,
                    )?;
                }
                Ok(())
            }
        },
    }
}

/// The message of an error.
fn error_message(error: &HqlError) -> &str {
    match error {
        HqlError::Parse { message, .. }
        | HqlError::Plan { message }
        | HqlError::Runtime { message, .. } => message,
    }
}

/// The last segment of a dotted path - the output name of a plain reference.
pub(crate) fn last_segment(path: &str) -> &str {
    path.rsplit('.').next().unwrap_or(path)
}

/// A plan error - the statement parses but does not lower to an engine call.
pub(crate) fn plan_error(message: &str) -> HqlError {
    HqlError::Plan {
        message: message.to_string(),
    }
}

//! The HQL abstract syntax tree.
//!
//! A plain data tree: the lowering is the only place that knows the engine.

use crate::document::value::Value;
use crate::query::query::{AggregateOp, IndexHint};

/// One statement of an HQL script.
#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    /// A `SELECT` command.
    Select(Select),
    /// A `JOIN` command - the engine's keyed join.
    Join(Join),
    /// An `INSERT` command.
    Insert(Insert),
    /// An `UPDATE` command.
    Update(Update),
    /// A `DELETE` command.
    Delete(Delete),
    /// An `UPSERT` command - insert the document, or update the one that
    /// holds the conflict target's value.
    Upsert(Upsert),
    /// A `BATCH` block - the statements' mutations in **one** engine batch.
    Batch(Batch),
    /// A `BEGIN` command - the transaction starts.
    Begin,
    /// A `COMMIT` command - the transaction's mutations are applied.
    Commit,
    /// A `ROLLBACK` command - the transaction's mutations are dropped.
    Rollback,
    /// A `TRAVERSE` command.
    Traverse(Traverse),
    /// A `MATCH` command.
    Match(Match),
    /// A `NEAR` command.
    Near(Near),
    /// A `HYBRID` command.
    Hybrid(Hybrid),
    /// #754: `SET SCHEMA` - replaces the collection schema.
    SetSchema(SchemaDeclaration),
    /// #754: `CLEAR SCHEMA` - returns the collection to schemaless.
    ClearSchema(String),
    /// #754: `SHOW SCHEMA` - one row per declared field.
    ShowSchema(String),
    /// #755: `CREATE [<lane>] INDEX ...` - declares one index.
    CreateIndex(IndexDecl),
    /// #755: `DROP [<lane>] INDEX ...` - drops one index by its address.
    DropIndex(IndexDecl),
    /// #755: `SHOW INDEXES <collection>` - one row per index on the collection.
    ShowIndexes(String),
    /// #757: `EXPLAIN <read statement>` - the engine's plan report, never
    /// executed.
    Explain(Box<Stmt>),
}

/// #755: the engine's index lanes - a bare `INDEX` is `Secondary`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexLane {
    /// The simple secondary lane.
    Secondary,
    /// The composite lane.
    Composite,
    /// The full-text lane.
    Fts,
    /// The vector (HNSW) lane.
    Vector,
    /// The traverse (tracked collection) lane.
    Traverse,
}

impl IndexLane {
    /// The lane name as `SHOW INDEXES` reports it.
    pub fn name(&self) -> &'static str {
        match self {
            IndexLane::Secondary => "secondary",
            IndexLane::Composite => "composite",
            IndexLane::Fts => "fts",
            IndexLane::Vector => "vector",
            IndexLane::Traverse => "traverse",
        }
    }
}

/// #755: one index declaration (`CREATE` / `DROP INDEX`). Single-field
/// lanes carry `field`; composite carries `fields` (with directions);
/// vector carries its `vector` params; traverse carries none.
#[derive(Debug, Clone, PartialEq)]
pub struct IndexDecl {
    /// The collection the index lives on.
    pub collection: String,
    /// The index lane.
    pub lane: IndexLane,
    /// The field for a single-field lane.
    pub field: Option<String>,
    /// The composite's fields with their ascending flags.
    pub fields: Vec<(String, bool)>,
    /// The composite's unique flag.
    pub unique: bool,
    /// The composite's sparse flag.
    pub sparse: bool,
    /// The vector lane's clause.
    pub vector: Option<VectorIndexDecl>,
}

/// #755: the vector lane's `VECTOR <dim> <metric> {params}` clause.
#[derive(Debug, Clone, PartialEq)]
pub struct VectorIndexDecl {
    /// The embedding dimension.
    pub dim: u32,
    /// The metric word (`cosine`, `l2`, `inner_product`), as the engine's
    /// `Metric` vocabulary.
    pub metric: String,
    /// The HNSW parameter object's members (`m`, `ef_construction`,
    /// `ef_search`, `binary_stage1`).
    pub params: Vec<ObjectMember>,
}


/// #754: a `SET SCHEMA <collection> FIELDS { ... }` declaration - one
/// entry per field: its kind, `REQUIRED`, and an optional default
/// expression (a constant, evaluated at lowering).
#[derive(Debug, Clone, PartialEq)]
pub struct SchemaDeclaration {
    /// The collection to declare.
    pub collection: String,
    /// The declared fields, in the declaration's order.
    pub fields: Vec<SchemaFieldDecl>,
}

/// #754: one declared field of a `SET SCHEMA` declaration.
#[derive(Debug, Clone, PartialEq)]
pub struct SchemaFieldDecl {
    /// The top-level field name.
    pub name: String,
    /// The bare kind word (`string|int|float|bool|null|array|map|bytes|timestamp|any`).
    pub kind: String,
    /// The `REQUIRED` modifier.
    pub required: bool,
    /// The `DEFAULT <literal>` expression - a constant, evaluated at lowering.
    pub default: Option<Expr>,
}

/// A `JOIN` command - the engine's keyed join.
///
/// A join's result is a **joined row**, not a document, so the join is a
/// **separate** command - not a `FROM` clause (the study §17).
#[derive(Debug, Clone, PartialEq)]
pub struct Join {
    /// The outer collection - the side that is scanned.
    pub outer: CollectionPath,
    /// The inner collection - the side that is looked up.
    pub inner: CollectionPath,
    /// The outer field that carries the join key - a **top-level** field.
    pub on_outer: String,
    /// The inner field to join on - empty when the inner document's **id**
    /// is the key (`ON <outer field> = _id`).
    pub on_inner: String,
    /// The `WHERE` filter - the engine's boolean shape, over the **outer**
    /// rows.
    pub filter: Option<BoolExpr>,
    /// The `ORDER BY` keys - the outer query's order (the engine's join
    /// keeps it).
    pub order_by: Vec<OrderItem>,
    /// The `LIMIT` - the most **joined** rows to return.
    pub limit: Option<usize>,
    /// The `OFFSET` - the joined rows to skip.
    pub offset: Option<usize>,
}

/// An `INSERT` command - the documents to write into a collection.
///
/// The engine's insert always takes the document's id (there is no id
/// generation in the engine's API), so the language takes it explicitly -
/// a literal or a parameter. The **single-row** spelling is
/// `INSERT INTO c ID 'u1' VALUES {...}`; the **multi-row** spelling is
/// `INSERT INTO c VALUES {ID: 'u1', ...}, {ID: 'u2', ...}` (the reserved
/// `ID` member is the key, not a stored field).
#[derive(Debug, Clone, PartialEq)]
pub struct Insert {
    /// The collection to write into.
    pub collection: CollectionPath,
    /// The documents to write - one per row.
    pub rows: Vec<WriteRow>,
}

/// One row of a write statement - a document to write.
#[derive(Debug, Clone, PartialEq)]
pub struct WriteRow {
    /// The document's id - a constant (a literal or a parameter). The
    /// single-row form names it explicitly; the multi-row form carries it
    /// in the object's reserved `ID` member. `None` when the multi-row
    /// form's object does not carry the member - the lowering refuses it.
    pub doc_id: Option<Expr>,
    /// The document's fields - the object's members. The reserved `ID`
    /// member is the document's **key**, so it is not a field.
    pub values: Vec<ObjectMember>,
}

/// One member of an object literal - a field and its value.
#[derive(Debug, Clone, PartialEq)]
pub struct ObjectMember {
    /// The field's name.
    pub name: String,
    /// The field's value - a constant expression.
    pub value: Expr,
}

/// An `UPDATE` command - the fields to set, over the matching documents.
#[derive(Debug, Clone, PartialEq)]
pub struct Update {
    /// The collection to patch.
    pub collection: CollectionPath,
    /// The assignments - the fields to set.
    pub assignments: Vec<Assignment>,
    /// The `WHERE` filter - the matching documents.
    pub filter: Option<BoolExpr>,
}

/// One assignment - a field and the value it gets.
#[derive(Debug, Clone, PartialEq)]
pub struct Assignment {
    /// The field's path - a **top-level** field (the engine's patch sets
    /// one).
    pub path: String,
    /// The value - a constant expression.
    pub value: Expr,
}

/// A `DELETE` command - the matching documents.
#[derive(Debug, Clone, PartialEq)]
pub struct Delete {
    /// The collection to delete from.
    pub collection: CollectionPath,
    /// The `WHERE` filter - the matching documents.
    pub filter: Option<BoolExpr>,
}

/// An `UPSERT` command - insert the document, or update the one that
/// holds the **conflict target**'s value.
///
/// The engine's upsert resolves the conflict target and writes the
/// document (the engine's `Hako::upsert`), so the command names the
/// **target** and the documents to write.
#[derive(Debug, Clone, PartialEq)]
pub struct Upsert {
    /// The collection to write into.
    pub collection: CollectionPath,
    /// The conflict target - a **top-level** field.
    pub conflict_field: String,
    /// The documents to write - one per row.
    pub rows: Vec<WriteRow>,
}

/// A `BATCH` block - the statements' mutations in **one** engine batch.
///
/// The block is the NoSQL style's write batch: the statements contribute
/// their mutations to one engine call, so the whole block is atomic.
#[derive(Debug, Clone, PartialEq)]
pub struct Batch {
    /// The block's statements - the write statements, in order.
    pub statements: Vec<Stmt>,
}

/// A `TRAVERSE` command - the reachable set over the query path.
#[derive(Debug, Clone, PartialEq)]
pub struct Traverse {
    /// The anchor - the collection and the document id.
    pub anchor: CollectionPath,
    /// The reference field to follow (`EDGE`) - None follows any.
    pub edge: Option<String>,
    /// The edge collection (`VIA`) - the edge-document hops.
    pub via: Option<String>,
    /// The depth cap (`DEPTH`).
    pub depth: Option<usize>,
    /// The walk's direction (`DIR`).
    pub direction: Direction,
    /// The `WHERE` filter - the engine's boolean shape.
    pub filter: Option<BoolExpr>,
    /// The `ORDER BY` keys.
    pub order_by: Vec<OrderItem>,
    /// The `LIMIT` - the most rows to return.
    pub limit: Option<usize>,
}

/// A `MATCH` command - the node walk with the paths.
#[derive(Debug, Clone, PartialEq)]
pub struct Match {
    /// The start node - the collection and the document id.
    pub anchor: CollectionPath,
    /// The edge collection (`VIA`) - the edge-document hops.
    pub via: Option<String>,
    /// The depth cap (`DEPTH`).
    pub depth: Option<usize>,
    /// The `LIMIT` - the most hits.
    pub limit: Option<usize>,
}

/// A `NEAR` command - the vector KNN.
#[derive(Debug, Clone, PartialEq)]
pub struct Near {
    /// The collection to search.
    pub collection: String,
    /// The vector field.
    pub field: String,
    /// The query vector.
    pub vector: VectorQuery,
    /// The most hits (`LIMIT`).
    pub k: usize,
}

/// A `HYBRID` command - the text + vector fusion.
#[derive(Debug, Clone, PartialEq)]
pub struct Hybrid {
    /// The collection to search.
    pub collection: String,
    /// The text field.
    pub text_field: String,
    /// The text query.
    pub text_query: Expr,
    /// The vector field.
    pub vector_field: String,
    /// The query vector.
    pub vector: VectorQuery,
    /// The most hits (`LIMIT`).
    pub k: usize,
}

/// The query vector - a constant list of numbers or a bound parameter.
#[derive(Debug, Clone, PartialEq)]
pub enum VectorQuery {
    /// The literal list - `[0.1, 0.2]`.
    List(Vec<Expr>),
    /// A bound parameter - `$v`.
    Param(String),
}

/// A walk's direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// The outgoing references.
    Outgoing,
    /// The incoming references.
    Incoming,
    /// Both directions.
    Both,
}

/// A `SELECT` command.
#[derive(Debug, Clone, PartialEq)]
pub struct Select {
    /// The projection: every field of the document, or the named columns.
    pub projection: Projection,
    /// The `DISTINCT` flag - one row per distinct value of the **selected
    /// fields** (#693). The de-dup is the engine's (#675).
    pub distinct: bool,
    /// The aggregate columns - `COUNT(*)`, `SUM(x)`, ...
    pub aggregates: Vec<AggregateItem>,
    /// The `GROUP BY` fields - the grouping. Empty for the aggregate-only
    /// command.
    pub group_by: Vec<String>,
    /// The `HAVING` filter - over the **groups**, not the documents.
    pub having: Option<BoolExpr>,
    /// The collection to read.
    pub collection: CollectionPath,
    /// The `WHERE` filter - the engine's boolean shape.
    pub filter: Option<BoolExpr>,
    /// The `ORDER BY` keys.
    pub order_by: Vec<OrderItem>,
    /// The `LIMIT` - the most rows to return.
    pub limit: Option<usize>,
    /// The `OFFSET` - the rows to skip.
    pub offset: Option<usize>,
    /// The cursor bounds.
    pub cursor: Vec<CursorBound>,
    /// #753: the index hint (`USE INDEX` / `REQUIRE INDEX`).
    pub index_hint: Option<IndexHint>,
}

/// One aggregate column - `COUNT(*)`, `SUM(x)`.
///
/// The op is the **engine's** (`crate::query::query::AggregateOp`) - the
/// language does not invent an aggregate of its own, and the engine's
/// result keys (`count`, `sum_x`, ...) name the output columns.
#[derive(Debug, Clone, PartialEq)]
pub struct AggregateItem {
    /// The aggregate's op.
    pub op: AggregateOp,
    /// The `AS` name - the output name when present.
    pub alias: Option<String>,
}

/// The collection a `SELECT` reads.
#[derive(Debug, Clone, PartialEq)]
pub struct CollectionPath {
    /// The path segments (`users` is one, `users/u1` is two).
    pub segments: Vec<String>,
    /// True when the name was quoted - a literal collection name.
    pub quoted: bool,
}

/// The projection of a `SELECT`.
#[derive(Debug, Clone, PartialEq)]
pub enum Projection {
    /// `SELECT *` - every field of the document.
    All,
    /// The named columns.
    Items(Vec<SelectItem>),
}

/// One output column.
#[derive(Debug, Clone, PartialEq)]
pub struct SelectItem {
    /// The value of the column.
    pub expr: Expr,
    /// The `AS` name - the output name when present.
    pub alias: Option<String>,
}

/// A value expression.
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    /// A field path (dotted) - `profile.city`.
    Path(String),
    /// A literal value.
    Literal(Value),
    /// A bound parameter - `$name` or `$1`.
    Param(String),
    /// The unary minus - `-x`.
    Neg(Box<Expr>),
    /// The arithmetic - `lhs op rhs`.
    Binary {
        /// The operator.
        op: ArithOp,
        /// The left operand.
        lhs: Box<Expr>,
        /// The right operand.
        rhs: Box<Expr>,
    },
    /// A function call - `lower(name)`.
    Call {
        /// The function's name (the lower-case spelling).
        name: String,
        /// The arguments.
        args: Vec<Expr>,
    },
    /// #756: `CASE WHEN <cond> THEN <expr> [WHEN ...] [ELSE <expr>] END` -
    /// the conditional projection; the first true branch wins, no match
    /// without `ELSE` is absent, and only the taken branch evaluates.
    Case {
        /// The `WHEN <cond> THEN <expr>` arms, in order.
        arms: Vec<(BoolExpr, Expr)>,
        /// The `ELSE <expr>` branch, when present.
        else_expr: Option<Box<Expr>>,
    },
}

/// An arithmetic operator - the study §12.4.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArithOp {
    /// `+`.
    Add,
    /// `-`.
    Sub,
    /// `*`.
    Mul,
    /// `/`.
    Div,
}

impl ArithOp {
    /// The operator's word - the error messages name the operation.
    pub fn word(self) -> &'static str {
        match self {
            ArithOp::Add => "add",
            ArithOp::Sub => "subtract",
            ArithOp::Mul => "multiply",
            ArithOp::Div => "divide",
        }
    }
}

/// A boolean expression - the engine's shape (the study §7).
#[derive(Debug, Clone, PartialEq)]
pub enum BoolExpr {
    /// `a AND b`.
    And(Box<BoolExpr>, Box<BoolExpr>),
    /// `a OR b`.
    Or(Box<BoolExpr>, Box<BoolExpr>),
    /// `NOT a`.
    Not(Box<BoolExpr>),
    /// A predicate.
    Predicate(Predicate),
}

/// A predicate over a field.
#[derive(Debug, Clone, PartialEq)]
pub enum Predicate {
    /// `path <op> value`.
    Compare {
        /// The field path.
        path: String,
        /// The comparison.
        op: CompareOp,
        /// The right-hand side.
        value: Expr,
    },
    /// `path IN (...)` / `path NOT IN (...)`.
    In {
        /// The field path.
        path: String,
        /// The values of the list.
        values: Vec<Expr>,
        /// True for `NOT IN`.
        negated: bool,
    },
    /// `path BETWEEN lo AND hi`.
    Between {
        /// The field path.
        path: String,
        /// The inclusive lower bound.
        lo: Expr,
        /// The inclusive upper bound.
        hi: Expr,
    },
    /// `path LIKE 'pattern'`.
    Like {
        /// The field path.
        path: String,
        /// The pattern.
        pattern: Expr,
    },
    /// `path EXISTS`.
    Exists {
        /// The field path.
        path: String,
    },
    /// `path IS NULL` / `path IS NOT NULL`.
    IsNull {
        /// The field path.
        path: String,
        /// True for `IS NOT NULL`.
        negated: bool,
    },
    /// `path ANY (f = v, ...)` - the elemMatch clause.
    ElemMatch {
        /// The field path (the array).
        path: String,
        /// The element-relative predicates.
        filters: Vec<Predicate>,
    },
    /// `path ANY OF (v, ...)` - the array holds any of the values.
    ArrayAnyOf {
        /// The field path (the array).
        path: String,
        /// The values of the list.
        values: Vec<Expr>,
    },
    /// `path ALL OF (v, ...)` - the array holds every value.
    ArrayAllOf {
        /// The field path (the array).
        path: String,
        /// The values of the list.
        values: Vec<Expr>,
    },
    /// `path ALL WHERE <op> <value>` - every element satisfies the predicate.
    ///
    /// The engine's element predicate compares the **element itself** (the
    /// operator and the value ride in the filter's value), so the spelling
    /// carries no element-relative path.
    ArrayAll {
        /// The field path (the array).
        path: String,
        /// The comparison every element must satisfy.
        op: CompareOp,
        /// The right-hand side.
        value: Expr,
    },
}

/// A comparison operator - the engine's, without the scan markers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompareOp {
    /// `=` / `==`.
    Eq,
    /// `!=` / `<>`.
    Ne,
    /// `>`.
    Gt,
    /// `>=`.
    Gte,
    /// `<`.
    Lt,
    /// `<=`.
    Lte,
    /// `CONTAINS`.
    Contains,
    /// `STARTS WITH`.
    StartsWith,
    /// `ENDS WITH`.
    EndsWith,
}

/// One `ORDER BY` key.
#[derive(Debug, Clone, PartialEq)]
pub struct OrderItem {
    /// The field path to sort by.
    pub path: String,
    /// True for `ASC` (the default), false for `DESC`.
    pub ascending: bool,
}

/// One cursor bound - the engine's four cursor windows.
#[derive(Debug, Clone, PartialEq)]
pub enum CursorBound {
    /// `AT (...)` - the inclusive lower bound.
    At(Vec<Expr>),
    /// `AFTER (...)` - the exclusive lower bound.
    After(Vec<Expr>),
    /// `BEFORE (...)` - the exclusive upper bound.
    Before(Vec<Expr>),
    /// `TO (...)` - the inclusive upper bound.
    To(Vec<Expr>),
}

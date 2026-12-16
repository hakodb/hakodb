//! HQL - the Hako Query Language: a command language over the generic NoSQL
//! API.
//!
//! HQL is **not** a second execution engine and **not** a schema layer: every
//! statement lowers to the engine's existing calls, so the planner, the index
//! selection, the residual filters, the cursor window and the ordering are the
//! engine's. A collection is a bag of dynamic documents and a field is
//! whatever a document happens to carry.
//!
//! # The command
//!
//! ```sql
//! SELECT [ * | <expr> [AS <name>], ... ] FROM <collection>[/<id>[/<sub>...]]
//!   [WHERE <boolean>]
//!   [ORDER BY <field> [ASC|DESC], ...]
//!   [LIMIT <n>] [OFFSET <n>]
//!   [CURSOR AT(...)|AFTER(...)|BEFORE(...)|TO(...)]
//!
//! TRAVERSE FROM <collection>/<id> [EDGE <field>] [VIA <edges>] [DEPTH <n>]
//!   [DIR OUTGOING|INCOMING|BOTH] [WHERE <boolean>] [ORDER BY <field> ...] [LIMIT <n>]
//! MATCH <collection>/<id> [VIA <edges>] [DEPTH <n>] [LIMIT <k>]
//! NEAR <collection> FIELD <field> VECTOR [<number>, ...] | $<param> LIMIT <k>
//! HYBRID <collection> TEXT <field> '<text>' VECTOR <field>
//!   VECTOR [<number>, ...] | $<param> LIMIT <k>
//! ```
//!
//! # The rules
//!
//! * the **comparison rules are the engine's** - there is no coercion table
//!   and no type layer, so a `WHERE` written in HQL and the same filter
//!   written in Rust answer the same rows;
//! * the **`WHERE` is exactly the engine's boolean shape**: the plain filters
//!   are AND'ed, the OR groups are OR'ed with each other, the negated groups
//!   must not hold and the elemMatch clauses must hold. A shape the engine
//!   cannot answer (two disjunctions, a conjunction inside an OR group) is
//!   **refused with a plan error**, never silently re-associated;
//! * the **path model is option (A)**: `FROM users` is a collection, `FROM
//!   users/u1` is the **point read** of the document `u1`, `FROM
//!   users/u1/orders` is the **nested collection** path (the full path - the
//!   name the nested API builds), a legacy derived collection name is quoted
//!   (`FROM "u1/orders"`), and the field paths are
//!   the engine's dotted paths (`profile.city`). A point read answers **one**
//!   document (or none) and cannot carry a `WHERE`, an `ORDER BY` or a
//!   cursor - the filtered path is the query path;
//! * the **expressions are HQL's own** - the arithmetic (`+`, `-`, `*`, `/`)
//!   and the closed function set (`lower`, `upper`, `length`, `concat`,
//!   `abs`, `round`, `floor`, `ceil`, `timestamp`) run over the projected
//!   rows. An expression never coerces: a non-numeric operand is a runtime
//!   error;
//! * a **filter's value is a constant** - a literal, a parameter or an
//!   expression over the constants. A field reference there is a plan error,
//!   because the engine's filter values are constants;
//! * the **graph and vector commands** are the engine's own calls: the
//!   `TRAVERSE` is the traverse scan (the query path), the `MATCH` is the
//!   node walk, the `NEAR` is the scored KNN and the `HYBRID` is the RRF
//!   fusion. Their **reserved columns** ride in the row: `_depth` and
//!   `_path` for the `MATCH`, `_score` for the `NEAR` and the `HYBRID`.
//!   The vector query is a **constant** (a list of numbers or a parameter)
//!   - a field reference there is a plan error;
//! * the **`NEAR`/`HYBRID` need a `LIMIT`** - the engine's `k` rides it and
//!   the language does not guess a `k`.
//!
//! # The example
//!
//! ```
//! use hakodb::document::value::Value;
//! use hakodb::hql::HqlParams;
//! # fn demo(db: &hakodb::engine::Hako) -> Result<(), Box<dyn std::error::Error>> {
//! // the same rows the hand-written Rust query answers
//! let rows = db.hql(
//!     "SELECT name, age FROM users WHERE age >= $min ORDER BY age DESC LIMIT 10",
//!     &HqlParams::new().with("min", Value::Int(18)),
//! )?;
//! assert_eq!(rows[0].id, "u1");
//! // the expressions are HQL's own - over the projected rows
//! let rows = db.hql(
//!     "SELECT name, age * 2 AS doubleAge FROM users WHERE age >= $min",
//!     &HqlParams::new().with("min", Value::Int(18)),
//! )?;
//! assert_eq!(rows[0].fields[1], ("doubleAge".to_string(), Value::Int(60)));
//! # Ok(())
//! # }
//! ```

mod ast;
mod eval;
mod lexer;
mod lower;
mod parser;

use crate::document::value::Value;
use crate::engine::Hako;
use crate::error::HakoError;

pub use ast::{
    ArithOp, BoolExpr, CollectionPath, CompareOp, CursorBound, Direction, Expr, Hybrid, Match,
    Near, OrderItem, Predicate, Projection, Select, SelectItem, Stmt, Traverse, VectorQuery,
};
pub use lower::{
    lower, Column, Command, HybridPlan, Lowered, MatchPlan, NearPlan, PointRead, ProjectionPlan,
};
pub use parser::parse;

/// One row of an HQL result.
///
/// The `id` is the document's id (empty for a row that is not a document),
/// and the `fields` are the output columns, in the `SELECT`'s order.
#[derive(Debug, Clone, PartialEq)]
pub struct HqlRow {
    /// The document's id.
    pub id: String,
    /// The output columns, in the `SELECT`'s order.
    pub fields: Vec<(String, Value)>,
}

/// An HQL error: a parse, a plan or a runtime failure.
#[derive(Debug)]
pub enum HqlError {
    /// The script does not parse. The `position` is the byte offset of the
    /// offending token; the message carries the line and the column.
    Parse {
        /// What is wrong.
        message: String,
        /// The byte offset in the script.
        position: usize,
    },
    /// The statement parses but does not lower to an engine call.
    Plan {
        /// What is wrong.
        message: String,
    },
    /// The engine (or the evaluator) failed.
    Runtime {
        /// What is wrong.
        message: String,
        /// The engine's error, when the engine is the source.
        engine: Option<HakoError>,
    },
}

impl std::fmt::Display for HqlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HqlError::Parse { message, .. } => write!(f, "parse: {message}"),
            HqlError::Plan { message } => write!(f, "plan: {message}"),
            HqlError::Runtime { message, .. } => write!(f, "runtime: {message}"),
        }
    }
}

impl std::error::Error for HqlError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            HqlError::Runtime {
                engine: Some(error), ..
            } => Some(error),
            _ => None,
        }
    }
}

impl From<HakoError> for HqlError {
    fn from(error: HakoError) -> Self {
        HqlError::Runtime {
            message: error.to_string(),
            engine: Some(error),
        }
    }
}

/// The bound parameters of an HQL call.
///
/// The named parameters are `$name` and the positional ones are `$1`,
/// `$2`, ... - the two spellings share one table.
#[derive(Debug, Clone, Default)]
pub struct HqlParams {
    /// The bound values.
    values: Vec<(String, Value)>,
}

impl HqlParams {
    /// No parameters.
    pub fn new() -> Self {
        Self::default()
    }

    /// Bind a named parameter.
    pub fn with(mut self, name: &str, value: Value) -> Self {
        self.values.push((name.to_string(), value));
        self
    }

    /// Bind the positional parameters - `$1`, `$2`, ...
    pub fn positional(values: Vec<Value>) -> Self {
        let mut params = Self::default();
        for (index, value) in values.into_iter().enumerate() {
            params.values.push(((index + 1).to_string(), value));
        }
        params
    }

    /// The value of a parameter (the positional ones are named by their
    /// index).
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.values
            .iter()
            .find(|(bound, _)| bound == name)
            .map(|(_, value)| value)
    }
}

impl Hako {
    /// Run an HQL script against the engine.
    ///
    /// The script is one or more statements separated by `;`. Every statement
    /// is a `SELECT`, a `TRAVERSE`, a `MATCH`, a `NEAR` or a `HYBRID`, and
    /// the rows of the script are the rows of its statements, in order.
    ///
    /// # The errors
    ///
    /// * [`HqlError::Parse`] - the script does not parse;
    /// * [`HqlError::Plan`] - the statement does not lower to an engine call
    ///   (a `WHERE` shape the engine cannot answer, an unbound parameter, a
    ///   collection path the model does not have);
    /// * [`HqlError::Runtime`] - the engine failed.
    pub fn hql(&self, script: &str, params: &HqlParams) -> Result<Vec<HqlRow>, HqlError> {
        let statements = parse(script)?;
        let mut rows = Vec::new();
        for statement in &statements {
            let lowered = lower(statement, params)?;
            rows.extend(self.hql_rows(&lowered, params)?);
        }
        Ok(rows)
    }

    /// The rows of one lowered statement.
    fn hql_rows(&self, lowered: &Lowered, params: &HqlParams) -> Result<Vec<HqlRow>, HqlError> {
        match &lowered.command {
            Command::Query => self.hql_query_rows(lowered, params),
            Command::Match(plan) => self.match_rows(plan),
            Command::Near(plan) => self.near_rows(plan),
            Command::Hybrid(plan) => self.hybrid_rows(plan),
        }
    }

    /// The rows of the query path - a `SELECT` or a `TRAVERSE`.
    fn hql_query_rows(
        &self,
        lowered: &Lowered,
        params: &HqlParams,
    ) -> Result<Vec<HqlRow>, HqlError> {
        if let Some(point) = &lowered.point_read {
            return self.point_read_rows(point, lowered, params);
        }
        if lowered.projection.all {
            let rows = self.query(lowered.query.clone())?;
            return Ok(rows
                .into_iter()
                .map(|(id, doc)| HqlRow {
                    id,
                    fields: doc
                        .fields
                        .iter()
                        .map(|(name, value)| (name.to_string(), value.clone()))
                        .collect(),
                })
                .collect());
        }
        let fields = lowered.query.projection.clone();
        let rows = self.query_projected(lowered.query.clone(), &fields)?;
        let mut out = Vec::with_capacity(rows.len());
        for (id, row) in rows {
            let mut columns = Vec::with_capacity(lowered.projection.columns.len());
            for column in &lowered.projection.columns {
                // An expression that reads a field the row does not carry is
                // absent - the column is absent from the row (the study §10).
                if let Some(value) = eval::eval(&column.expr, &row, params)? {
                    columns.push((column.name.clone(), value));
                }
            }
            out.push(HqlRow { id, fields: columns });
        }
        Ok(out)
    }

    /// The rows of a point read.
    ///
    /// The point read answers **one** document (or none): the engine's
    /// projected point read decodes only the referenced fields, and the
    /// expressions run over that row.
    fn point_read_rows(
        &self,
        point: &PointRead,
        lowered: &Lowered,
        params: &HqlParams,
    ) -> Result<Vec<HqlRow>, HqlError> {
        // The LIMIT/OFFSET apply to the one row the point read answers.
        if lowered.query.limit == Some(0) || lowered.query.offset.unwrap_or(0) > 0 {
            return Ok(Vec::new());
        }
        let fields = lowered.query.projection.clone();
        let Some(row) = self.get_projected(&point.collection, &point.doc_id, &fields)? else {
            return Ok(Vec::new());
        };
        if lowered.projection.all {
            return Ok(vec![HqlRow {
                id: point.doc_id.clone(),
                fields: row,
            }]);
        }
        let mut columns = Vec::with_capacity(lowered.projection.columns.len());
        for column in &lowered.projection.columns {
            if let Some(value) = eval::eval(&column.expr, &row, params)? {
                columns.push((column.name.clone(), value));
            }
        }
        Ok(vec![HqlRow {
            id: point.doc_id.clone(),
            fields: columns,
        }])
    }

    /// The rows of a node walk - a `MATCH`.
    ///
    /// The walk's metadata rides in the **reserved columns**: `_depth` (the
    /// hop count) and `_path` (the `collection/id` strings of the path).
    fn match_rows(&self, plan: &MatchPlan) -> Result<Vec<HqlRow>, HqlError> {
        let hits = self.find_paths(&plan.collection, &plan.doc_id, &plan.spec)?;
        Ok(hits
            .into_iter()
            .map(|hit| {
                let mut fields = document_fields(&hit.doc);
                fields.push(("_depth".to_string(), Value::Int(hit.depth as i64)));
                fields.push((
                    "_path".to_string(),
                    Value::Array(
                        hit.path
                            .iter()
                            .map(|(collection, id)| Value::String(format!("{collection}/{id}")))
                            .collect(),
                    ),
                ));
                HqlRow {
                    id: hit.id,
                    fields,
                }
            })
            .collect())
    }

    /// The rows of a vector KNN - a `NEAR`.
    ///
    /// The **reserved column** `_score` carries the engine's score: the
    /// distance, **lower is closer** (the engine's own convention).
    fn near_rows(&self, plan: &NearPlan) -> Result<Vec<HqlRow>, HqlError> {
        let hits = self.find_near_scored(&plan.collection, &plan.field, &plan.vector, plan.k, None)?;
        Ok(hits
            .into_iter()
            .map(|(id, score, doc)| {
                let mut fields = document_fields(&doc);
                fields.push(("_score".to_string(), Value::Float(score)));
                HqlRow { id, fields }
            })
            .collect())
    }

    /// The rows of a text + vector fusion - a `HYBRID`.
    ///
    /// The **reserved column** `_score` carries the engine's fused score
    /// (the RRF score, **higher is better**).
    fn hybrid_rows(&self, plan: &HybridPlan) -> Result<Vec<HqlRow>, HqlError> {
        let hits = self.hybrid_search_filtered(
            &plan.collection,
            &plan.text_field,
            &plan.text_query,
            &plan.vector_field,
            &plan.vector,
            plan.k,
            RRF_K,
            &[],
        )?;
        Ok(hits
            .into_iter()
            .map(|(id, score, doc)| {
                let mut fields = document_fields(&doc);
                fields.push(("_score".to_string(), Value::Float(score)));
                HqlRow { id, fields }
            })
            .collect())
    }
}

/// The RRF constant of the hybrid fusion - the engine's default.
const RRF_K: usize = 60;

/// The document's fields - the output columns of the ranked commands.
fn document_fields(doc: &crate::document::hako_doc::HakoDoc) -> Vec<(String, Value)> {
    doc.fields
        .iter()
        .map(|(name, value)| (name.to_string(), value.clone()))
        .collect()
}

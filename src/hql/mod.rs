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
//! SELECT [ * | <field> [AS <name>], ... ] FROM <collection>
//!   [WHERE <boolean>]
//!   [ORDER BY <field> [ASC|DESC], ...]
//!   [LIMIT <n>] [OFFSET <n>]
//!   [CURSOR AT(...)|AFTER(...)|BEFORE(...)|TO(...)]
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
//! * the **path model is option (A)**: `FROM users` is a collection, a
//!   derived collection name is quoted (`FROM "u1/orders"`), and the field
//!   paths are the engine's dotted paths (`profile.city`).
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
//! # Ok(())
//! # }
//! ```

mod ast;
mod lexer;
mod lower;
mod parser;

use crate::document::value::Value;
use crate::engine::Hako;
use crate::error::HakoError;

pub use ast::{
    BoolExpr, CollectionPath, CompareOp, CursorBound, Expr, OrderItem, Predicate, Projection,
    Select, SelectItem, Stmt,
};
pub use lower::{lower, Column, Lowered, ProjectionPlan};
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
    /// is a `SELECT` in this phase, and the rows of the script are the rows
    /// of its statements, in order.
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
            rows.extend(self.hql_rows(&lowered)?);
        }
        Ok(rows)
    }

    /// The rows of one lowered statement.
    fn hql_rows(&self, lowered: &Lowered) -> Result<Vec<HqlRow>, HqlError> {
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
        Ok(rows
            .into_iter()
            .map(|(id, row)| HqlRow {
                id,
                fields: lowered
                    .projection
                    .columns
                    .iter()
                    .filter_map(|column| {
                        eval(&column.expr, &row).map(|value| (column.name.clone(), value))
                    })
                    .collect(),
            })
            .collect())
    }
}

/// The value of an output column over one projected row. `None` when the
/// row does not carry the field.
fn eval(expr: &Expr, row: &[(String, Value)]) -> Option<Value> {
    match expr {
        Expr::Path(path) => eval_path(path, row),
        Expr::Literal(value) => Some(value.clone()),
        Expr::Param(_) => None,
    }
}

/// The value at a dotted path of a projected row.
///
/// The engine's projection keeps the **top-level** field with the requested
/// sub-paths pruned, so the path is resolved from the top-level field down.
fn eval_path(path: &str, row: &[(String, Value)]) -> Option<Value> {
    let mut segments = path.split('.');
    let first = segments.next()?;
    let mut current = row.iter().find(|(name, _)| name == first).map(|(_, value)| value)?;
    for segment in segments {
        match current {
            Value::Map(entries) => {
                current = entries
                    .iter()
                    .find(|(name, _)| name.as_ref() == segment)
                    .map(|(_, value)| value)?;
            }
            _ => return None,
        }
    }
    Some(current.clone())
}

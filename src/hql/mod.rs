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
//! SELECT [DISTINCT] [ * | <expr> [AS <name>], ... ] FROM <collection>[/<id>[/<sub>...]]
//!   [WHERE <boolean>]
//!   [ORDER BY <field> [ASC|DESC], ...]
//!   [LIMIT <n>] [OFFSET <n>]
//!   [CURSOR AT(...)|AFTER(...)|BEFORE(...)|TO(...)]
//!
//! SELECT <aggregate> [AS <name>], ... FROM <collection> [WHERE <boolean>]
//! SELECT <group key>, <aggregate> [AS <name>], ... FROM <collection>
//!   [WHERE <boolean>] [GROUP BY <field> [, ...]] [HAVING <boolean>]
//!   [ORDER BY <group field> [ASC|DESC]] [LIMIT <n>] [OFFSET <n>]
//!
//! JOIN <outer collection> <inner collection> ON <outer field> = <inner field>
//!   [WHERE <boolean>] [ORDER BY <field> [ASC|DESC], ...]
//!   [LIMIT <n>] [OFFSET <n>]
//!
//! TRAVERSE FROM <collection>/<id> [EDGE <field>] [VIA <edges>] [DEPTH <n>]
//!   [DIR OUTGOING|INCOMING|BOTH] [WHERE <boolean>] [ORDER BY <field> ...] [LIMIT <n>]
//! MATCH <collection>/<id> [VIA <edges>] [DEPTH <n>] [LIMIT <k>]
//! NEAR <collection> FIELD <field> VECTOR [<number>, ...] | $<param> LIMIT <k>
//! HYBRID <collection> TEXT <field> '<text>' VECTOR <field>
//!   VECTOR [<number>, ...] | $<param> LIMIT <k>
//!
//! INSERT INTO <collection> ID <id> VALUES {<field>: <value>, ...}
//! INSERT INTO <collection> VALUES {ID: <id>, <field>: <value>, ...}, {ID: <id>, ...}, ...
//! UPSERT INTO <collection> ID <id> CONFLICT <field> VALUES {<field>: <value>, ...}
//! UPSERT INTO <collection> CONFLICT <field> VALUES {ID: <id>, <field>: <value>, ...}, {ID: <id>, ...}, ...
//! UPDATE <collection> SET <field> = <value>, ... [WHERE <boolean>]
//! DELETE FROM <collection> [WHERE <boolean>]
//! BATCH; <statement>; ...; END;
//! BEGIN [TRANSACTION] | COMMIT | ROLLBACK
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
//! * the **`DISTINCT` is the engine's de-dup** (`Query::distinct`, #675): the
//!   command keeps **one row per distinct value of the selected fields** (the
//!   SQL rule - `DISTINCT` applies to the projected row), the **first**
//!   occurrence's values survive, in the engine's own row order, and the
//!   `LIMIT`/`OFFSET` count the **distinct** rows (the engine cuts the page
//!   after the de-dup). The keys are the **selected fields**, so `SELECT
//!   DISTINCT *` and a `DISTINCT` over an expression are refused with a plan
//!   error - and so is a `DISTINCT` with an aggregate. The keyword is the
//!   flag only when a projection follows it: `SELECT distinct FROM c` reads
//!   the **field** `distinct` (the same rule the aggregate names follow);
//! * the **aggregate commands are the engine's two calls**: the aggregate-only
//!   `SELECT` (`COUNT(*)`, `SUM(x)`, ...) answers **one** row and the grouped
//!   `SELECT` (`GROUP BY`) answers **one row per group** - the id is empty and
//!   the fields are the group key columns + the aggregate columns (the
//!   engine's `f64`s, so every aggregate column is a `Float`). The `HAVING`
//!   filters the **groups**, not the documents: it names the output columns,
//!   it runs **before** the `LIMIT`/`OFFSET` (SQL's order), and a shape it
//!   cannot answer (an element shape, a column no row carries, a cursor) is
//!   refused with a plan error;
//! * the **graph and vector commands** are the engine's own calls: the
//!   `TRAVERSE` is the traverse scan (the query path), the `MATCH` is the
//!   node walk, the `NEAR` is the scored KNN and the `HYBRID` is the RRF
//!   fusion. Their **reserved columns** ride in the row: `_depth` and
//!   `_path` for the `MATCH`, `_score` for the `NEAR` and the `HYBRID`.
//!   The vector query is a **constant** (a list of numbers or a parameter)
//!   - a field reference there is a plan error;
//! * the **`JOIN` is the engine's keyed join** (`Hako::join`): the outer
//!   rows are scanned, the inner side is looked up by the inner document's
//!   id (`ON <outer field> = _id`) or by an **indexed** inner field. It is
//!   an **inner** join (only the matched pairs), the `WHERE` filters the
//!   **outer** rows, and the `LIMIT`/`OFFSET` cut the **joined** rows. The
//!   row's id is the **outer** document's id and the inner document's
//!   fields ride in the **reserved namespace** (`_inner_id`,
//!   `_inner_<field>`) - the two sides never collide;
//! * the **`NEAR`/`HYBRID` need a `LIMIT`** - the engine's `k` rides it and
//!   the language does not guess a `k`;
//! * the **mutations are the engine's own writes**: the `INSERT` is
//!   `Hako::write_batch` (the engine's insert always takes the document's
//!   id, so the language takes it explicitly - a literal or a parameter),
//!   the `UPDATE` is `Hako::patch_where` and the `DELETE` is
//!   `Hako::delete_where` (the soft delete). Each one answers **one row**:
//!   the `INSERT` carries the document's id and its fields, the `UPDATE`
//!   carries `updated` (the number of the patched documents), the `DELETE`
//!   carries `deleted` (the number of the deleted documents);
//! * the **write batch** is the engine's batch, twice over: the
//!   **inline multi-row form** (`INSERT INTO c VALUES {ID: 'u1', ...},
//!   {ID: 'u2', ...}`) writes its documents in **one** `write_batch` (the
//!   reserved `ID` member is the document's **key**, not a stored field),
//!   and the **block** (`BATCH; <statement>; ...; END;`) collects its
//!   statements' mutations into **one** `write_batch` - atomic, in the
//!   statements' order. The block's **reads** (the query-shaped
//!   statements' resolution, the `UPSERT`'s conflict lookup) see the
//!   **committed** state, so a block's own writes are not visible to them;
//!   a transaction command inside a block is refused, a nested block is
//!   refused, a read inside a block is refused, and a block inside a
//!   transaction is the transaction's buffered mutations (the commit
//!   applies them as one batch);
//! * the **`UPSERT` inserts the document, or updates the one that holds
//!   the conflict target's value**: the conflict target is one **top-level**
//!   field, and its value is the field's value in the written document (so
//!   the field must be in `VALUES`). One match -> the fields are **merged**
//!   into the matched document (the engine's patch) and the matched
//!   document's id is kept; no match -> the document is **inserted** under
//!   the given id, and an id that is already taken is **refused** (never
//!   overwritten); more than one match -> **refused** (the collection needs
//!   a unique index on the field). The row carries the document's id, the
//!   written fields and `upserted` (`inserted` or `updated`). The
//!   **multi-row** form decides its rows **together**: the rows that share
//!   a conflict value land in one document (the first row's id) - the
//!   engine's batch upsert's rule;
//! * the **transactions are the engine's own**: a `BEGIN` opens the
//!   engine's `SerializableTransaction`, the writes inside it are buffered
//!   as mutations, the reads inside it feed the read-set, and the `COMMIT`
//!   applies the mutations with the engine's own conflict detection (a
//!   conflict is a runtime error, never a silent overwrite). There is no
//!   automatic retry - the caller retries the whole script. The
//!   transaction state lives between the statements of **one** script (or
//!   of one **session**, `Hako::hql_session`, across the calls).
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
use crate::engine::{BatchMutation, Hako, SerializableTransaction, UpsertOutcome};
use crate::error::HakoError;

use lower::{last_segment, plan_error};

pub use ast::{
    AggregateItem, ArithOp, Assignment, Batch, BoolExpr, CollectionPath, CompareOp, CursorBound,
    Delete, Direction, Expr, Hybrid, Insert, Match, Near, ObjectMember, OrderItem, Predicate,
    Projection, Select, SelectItem, Stmt, Traverse, Update, Upsert, VectorQuery, WriteRow,
};
pub use eval::HavingPlan;
pub use lower::{
    lower, AggregateColumn, AggregatePlan, BatchPlan, Column, Command, DeletePlan, HybridPlan,
    InsertPlan, JoinPlan, Lowered, MatchPlan, NearPlan, PointRead, ProjectionPlan, UpdatePlan,
    UpsertPlan, WriteRowPlan,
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
    /// is a `SELECT`, a `TRAVERSE`, a `MATCH`, a `NEAR`, a `HYBRID`, an
    /// `INSERT`, an `UPDATE`, a `DELETE`, an `UPSERT`, a `BATCH` block, a
    /// `BEGIN`, a `COMMIT` or a `ROLLBACK`, and the rows of the script are
    /// the rows of its statements, in order.
    ///
    /// **The transaction.** A `BEGIN` opens the session's transaction: the
    /// writes inside it are buffered as mutations, the reads inside it feed
    /// the read-set, and the `COMMIT` applies them with the engine's own
    /// conflict detection. A `ROLLBACK` drops them. The transaction state
    /// lives between the statements of **one** script (the study §9).
    ///
    /// # The errors
    ///
    /// * [`HqlError::Parse`] - the script does not parse;
    /// * [`HqlError::Plan`] - the statement does not lower to an engine call
    ///   (a `WHERE` shape the engine cannot answer, an unbound parameter, a
    ///   collection path the model does not have, a `COMMIT` without a
    ///   `BEGIN`);
    /// * [`HqlError::Runtime`] - the engine failed.
    pub fn hql(&self, script: &str, params: &HqlParams) -> Result<Vec<HqlRow>, HqlError> {
        let mut session = HqlSession {
            db: self,
            tx: None,
        };
        session.execute(script, params)
    }

    /// An HQL session - the transaction state between the statements.
    ///
    /// The session holds the open transaction: the reads inside it feed the
    /// read-set, the writes are buffered as mutations, and the `COMMIT`
    /// applies them with the engine's own conflict detection (the study
    /// §9). The session is what the FFI's `hk_hql_begin` wraps (Phase 7).
    pub fn hql_session(&self) -> HqlSession<'_> {
        HqlSession {
            db: self,
            tx: None,
        }
    }

    /// The rows of an `INSERT` - the documents' ids and their fields.
    ///
    /// The write is the engine's: the statement's documents go in **one**
    /// `write_batch` (the single-row form is the one-row case), or they
    /// are buffered as the transaction's mutations inside a transaction.
    fn insert_rows(
        &self,
        plan: &InsertPlan,
        tx: Option<&mut SerializableTransaction>,
    ) -> Result<Vec<HqlRow>, HqlError> {
        let (mutations, rows) = insert_mutations(plan);
        match tx {
            // Inside a transaction the write is buffered as a mutation -
            // the `COMMIT` applies it.
            Some(tx) => tx.write_batch(self, mutations)?,
            None => {
                self.write_batch(mutations)?;
            }
        }
        Ok(rows)
    }

    /// The rows of an `UPDATE` - the number of the patched documents.
    fn update_rows(
        &self,
        lowered: &Lowered,
        plan: &UpdatePlan,
        tx: Option<&mut SerializableTransaction>,
    ) -> Result<Vec<HqlRow>, HqlError> {
        let count = match tx {
            // Inside a transaction the patches are buffered - one per
            // matching document, and each one registers the document's
            // version in the read-set (the conflict detection).
            Some(tx) => {
                let ids = self.matching_ids(&lowered.query)?;
                for id in &ids {
                    tx.patch(self, &plan.collection, id, plan.updates.clone())?;
                }
                ids.len()
            }
            None => self.patch_where(lowered.query.clone(), plan.updates.clone())?,
        };
        Ok(vec![count_row("updated", count)])
    }

    /// The rows of a `DELETE` - the number of the deleted documents.
    fn delete_rows(
        &self,
        lowered: &Lowered,
        plan: &DeletePlan,
        tx: Option<&mut SerializableTransaction>,
    ) -> Result<Vec<HqlRow>, HqlError> {
        let count = match tx {
            // The soft delete, exactly like `Hako::delete_where`.
            Some(tx) => {
                let ids = self.matching_ids(&lowered.query)?;
                for id in &ids {
                    tx.delete(&plan.collection, id);
                }
                ids.len()
            }
            None => self.delete_where(lowered.query.clone())?,
        };
        Ok(vec![count_row("deleted", count)])
    }

    /// The rows of an `UPSERT` - the affected documents' ids and their
    /// fields.
    ///
    /// The conflict target's value decides the branch: the document that
    /// holds it is **updated** (the engine's patch - a merge), otherwise
    /// the document is **inserted** under its id (the engine's put).
    ///
    /// The **plain** path delegates to the engine's own upsert (the
    /// single-row and the batch form - the index lane included). The
    /// **transaction** and the **block** paths need the mutations, not a
    /// write, so they use the engine's resolution (the same rule) and
    /// buffer the write.
    fn upsert_rows(
        &self,
        plan: &UpsertPlan,
        tx: Option<&mut SerializableTransaction>,
    ) -> Result<Vec<HqlRow>, HqlError> {
        let rows = upsert_rows_of(plan);
        let outcomes = match tx {
            // Inside a transaction the write is buffered - the engine's
            // resolution decides the branch, the commit applies it.
            Some(tx) => {
                let (mutations, outcomes) =
                    self.resolve_upsert_batch(&plan.collection, &plan.conflict_field, rows)?;
                tx.write_batch(self, mutations)?;
                outcomes
            }
            None => {
                if rows.len() == 1 {
                    // The engine's single-row upsert.
                    let (doc_id, fields) = &rows[0];
                    vec![self.upsert(
                        &plan.collection,
                        &plan.conflict_field,
                        doc_id,
                        fields.clone(),
                    )?]
                } else {
                    self.upsert_batch(&plan.collection, &plan.conflict_field, rows)?
                }
            }
        };
        Ok(upsert_outcome_rows(plan, outcomes))
    }

    /// The rows of a `BATCH` block - the statements' rows, in order.
    ///
    /// The block's statements contribute their mutations to **one** engine
    /// batch: the reads (the query-shaped statements' resolution and the
    /// upsert's conflict lookup) see the committed state, and the writes
    /// land together - atomic, in the statements' order.
    fn batch_rows(
        &self,
        plan: &BatchPlan,
        tx: Option<&mut SerializableTransaction>,
    ) -> Result<Vec<HqlRow>, HqlError> {
        let mut mutations: Vec<BatchMutation> = Vec::new();
        let mut rows = Vec::new();
        for statement in &plan.statements {
            match &statement.command {
                Command::Insert(plan) => {
                    let (mutations_of, rows_of) = insert_mutations(plan);
                    mutations.extend(mutations_of);
                    rows.extend(rows_of);
                }
                Command::Update(plan) => {
                    // The resolution is a read - the committed state.
                    let ids = self.matching_ids_for_batch(&statement.query)?;
                    for id in &ids {
                        mutations.push(BatchMutation::Patch {
                            collection: plan.collection.clone(),
                            doc_id: id.clone(),
                            updates: plan.updates.clone(),
                        });
                    }
                    rows.push(count_row("updated", ids.len()));
                }
                Command::Delete(plan) => {
                    // The resolution is a read - the committed state.
                    let ids = self.matching_ids_for_batch(&statement.query)?;
                    for id in &ids {
                        mutations.push(BatchMutation::SoftDelete {
                            collection: plan.collection.clone(),
                            doc_id: id.clone(),
                        });
                    }
                    rows.push(count_row("deleted", ids.len()));
                }
                Command::Upsert(plan) => {
                    // The conflict resolution is a read - the committed
                    // state - so the branch (put or patch) is resolved
                    // there.
                    let (mutations_of, outcomes) = self.resolve_upsert_batch(
                        &plan.collection,
                        &plan.conflict_field,
                        upsert_rows_of(plan),
                    )?;
                    mutations.extend(mutations_of);
                    rows.extend(upsert_outcome_rows(plan, outcomes));
                }
                // The lowering refuses everything else.
                _ => return Err(plan_error("a `BATCH` block carries write statements only")),
            }
        }
        // ONE atomic batch: every row lands or none does.
        match tx {
            // Inside a transaction the mutations are buffered - the
            // `COMMIT` applies them as one batch.
            Some(tx) => tx.write_batch(self, mutations)?,
            None => {
                if !mutations.is_empty() {
                    self.write_batch(mutations)?;
                }
            }
        }
        Ok(rows)
    }

    /// The ids of the documents a mutation's query matches.
    fn matching_ids(&self, query: &crate::query::query::Query) -> Result<Vec<String>, HqlError> {
        Ok(self
            .query(query.clone())?
            .into_iter()
            .map(|(id, _)| id)
            .collect())
    }

    /// The ids of the documents a mutation's query matches - the engine's
    /// own mutation resolution: the index lane when it can answer the
    /// match set **exhaustively**, the scan otherwise.
    ///
    /// The batch block's statements resolve their queries the way
    /// `patch_where` / `delete_where` do (#688) - the same match set.
    fn matching_ids_for_batch(
        &self,
        query: &crate::query::query::Query,
    ) -> Result<Vec<String>, HqlError> {
        match self.matching_ids_from_index(query) {
            Some(ids) => Ok(ids),
            None => self.matching_ids(query),
        }
    }

    /// The rows of one lowered statement.
    fn hql_rows(
        &self,
        lowered: &Lowered,
        params: &HqlParams,
        tx: Option<&mut SerializableTransaction>,
    ) -> Result<Vec<HqlRow>, HqlError> {
        match &lowered.command {
            Command::Query => self.hql_query_rows(lowered, params, tx),
            Command::Aggregate(plan) => self.aggregate_rows(lowered, plan),
            Command::Join(plan) => self.join_rows(lowered, plan),
            Command::Match(plan) => self.match_rows(plan),
            Command::Near(plan) => self.near_rows(plan),
            Command::Hybrid(plan) => self.hybrid_rows(plan),
            _ => Ok(Vec::new()),
        }
    }

    /// The rows of an aggregate command - the aggregate-only or the grouped
    /// one.
    ///
    /// The **aggregate-only** command answers one row: the id is empty and
    /// the fields are the aggregates, in the `SELECT`'s order. The
    /// **grouped** command answers one row per group: the id is empty and
    /// the fields are the group key columns + the aggregate columns (the
    /// design §10).
    ///
    /// The values are the engine's `f64`s, so every aggregate column is a
    /// `Float`. An aggregate the engine did not answer (a `MIN` over no
    /// row: the engine leaves the key absent) is **absent** from the row,
    /// the same rule the projected columns follow.
    fn aggregate_rows(
        &self,
        lowered: &Lowered,
        plan: &AggregatePlan,
    ) -> Result<Vec<HqlRow>, HqlError> {
        if plan.group_fields.is_empty() {
            let values = self.execute_aggregation(lowered.query.clone())?;
            let mut fields = Vec::with_capacity(plan.columns.len());
            for column in &plan.columns {
                if let Some(value) = values.get(&column.key) {
                    fields.push((column.name.clone(), Value::Float(*value)));
                }
            }
            return Ok(vec![HqlRow {
                id: String::new(),
                fields,
            }]);
        }
        let groups = self.execute_grouped_aggregation(lowered.query.clone())?;
        let mut rows = Vec::with_capacity(groups.len());
        for group in groups {
            let mut fields = Vec::with_capacity(plan.group_fields.len() + plan.columns.len());
            // The group key columns: the engine's group fields, named by
            // their last segment (the projection's naming rule).
            for (field, (_, value)) in plan.group_fields.iter().zip(group.key.iter()) {
                fields.push((last_segment(field).to_string(), value.clone()));
            }
            for column in &plan.columns {
                if let Some(value) = group.values.get(&column.key) {
                    fields.push((column.name.clone(), Value::Float(*value)));
                }
            }
            // The `HAVING` filters the **groups** - before the limit/offset
            // (SQL's order).
            if let Some(having) = &plan.having {
                if !eval::having_matches(having, &fields) {
                    continue;
                }
            }
            rows.push(HqlRow {
                id: String::new(),
                fields,
            });
        }
        // The `LIMIT`/`OFFSET` - applied after the `HAVING` filter (the
        // engine's own call carries them when there is no filter).
        let offset = plan.offset.unwrap_or(0);
        if offset > 0 {
            rows = rows.split_off(offset.min(rows.len()));
        }
        if let Some(limit) = plan.limit {
            rows.truncate(limit);
        }
        Ok(rows)
    }

    /// The rows of a `JOIN` - the engine's joined rows.
    ///
    /// The id is the **outer** document's id and the fields are the outer
    /// document's fields + the inner document's fields, which ride in the
    /// **reserved namespace** (`_inner_id`, `_inner_<field>`) - the two
    /// sides never collide (the engine's `JoinRow` keeps them apart too).
    fn join_rows(&self, lowered: &Lowered, plan: &JoinPlan) -> Result<Vec<HqlRow>, HqlError> {
        let joined = self.join(lowered.query.clone(), plan.join.clone())?;
        Ok(joined
            .into_iter()
            .map(|row| {
                let mut fields: Vec<(String, Value)> = row
                    .outer
                    .fields
                    .iter()
                    .map(|(name, value)| (name.to_string(), value.clone()))
                    .collect();
                fields.push(("_inner_id".to_string(), Value::String(row.inner_id.clone())));
                for (name, value) in row.inner.fields.iter() {
                    fields.push((format!("_inner_{name}"), value.clone()));
                }
                HqlRow {
                    id: row.outer_id,
                    fields,
                }
            })
            .collect())
    }

    /// The rows of the query path - a `SELECT` or a `TRAVERSE`.
    fn hql_query_rows(
        &self,
        lowered: &Lowered,
        params: &HqlParams,
        tx: Option<&mut SerializableTransaction>,
    ) -> Result<Vec<HqlRow>, HqlError> {
        if let Some(point) = &lowered.point_read {
            return self.point_read_rows(point, lowered, params, tx);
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
    ///
    /// **Inside a transaction** the read goes through the transaction's own
    /// read API - the read feeds the **read-set**, so a concurrent write
    /// conflicts at the `COMMIT`. The price is the projection: the
    /// transaction's read returns the whole document, and the expressions
    /// run over it (the pushdown is a read-path optimization; the read-set
    /// is the correctness rule).
    fn point_read_rows(
        &self,
        point: &PointRead,
        lowered: &Lowered,
        params: &HqlParams,
        tx: Option<&mut SerializableTransaction>,
    ) -> Result<Vec<HqlRow>, HqlError> {
        // The LIMIT/OFFSET apply to the one row the point read answers.
        if lowered.query.limit == Some(0) || lowered.query.offset.unwrap_or(0) > 0 {
            return Ok(Vec::new());
        }
        let fields = lowered.query.projection.clone();
        if let Some(tx) = tx {
            let Some(doc) = tx.get(self, &point.collection, &point.doc_id)? else {
                return Ok(Vec::new());
            };
            let row: Vec<(String, Value)> = doc
                .fields
                .iter()
                .map(|(name, value)| (name.to_string(), value.clone()))
                .collect();
            return Ok(vec![self.point_row(point, lowered, params, row)?]);
        }
        let Some(row) = self.get_projected(&point.collection, &point.doc_id, &fields)? else {
            return Ok(Vec::new());
        };
        Ok(vec![self.point_row(point, lowered, params, row)?])
    }

    /// The row of a point read - the document's fields, or the projection's
    /// columns.
    fn point_row(
        &self,
        point: &PointRead,
        lowered: &Lowered,
        params: &HqlParams,
        row: Vec<(String, Value)>,
    ) -> Result<HqlRow, HqlError> {
        if lowered.projection.all {
            return Ok(HqlRow {
                id: point.doc_id.clone(),
                fields: row,
            });
        }
        let mut columns = Vec::with_capacity(lowered.projection.columns.len());
        for column in &lowered.projection.columns {
            if let Some(value) = eval::eval(&column.expr, &row, params)? {
                columns.push((column.name.clone(), value));
            }
        }
        Ok(HqlRow {
            id: point.doc_id.clone(),
            fields: columns,
        })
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

/// An HQL session - the transaction state between the statements.
///
/// The session holds the open transaction: the reads inside it feed the
/// read-set, the writes are buffered as mutations, and the `COMMIT`
/// applies them with the engine's own conflict detection (the study §9).
///
/// The session is what the FFI's `hk_hql_begin` wraps (Phase 7).
pub struct HqlSession<'a> {
    db: &'a Hako,
    tx: Option<SerializableTransaction>,
}

impl<'a> HqlSession<'a> {
    /// The session's engine.
    pub fn db(&self) -> &Hako {
        self.db
    }

    /// Is a transaction open in this session?
    pub fn in_transaction(&self) -> bool {
        self.tx.is_some()
    }

    /// Run an HQL script in this session.
    ///
    /// The statements run in order, and the session's open transaction (if
    /// any) holds the writes and the read-set **across the calls** - so a
    /// `BEGIN` in one call and a `COMMIT` in the next are one transaction.
    pub fn execute(&mut self, script: &str, params: &HqlParams) -> Result<Vec<HqlRow>, HqlError> {
        execute_script(self.db, &mut self.tx, script, params)
    }
}

/// Run an HQL script against the engine, with the session's transaction.
///
/// The free function behind [`HqlSession::execute`] - the FFI's session
/// holds the engine and the transaction, not a borrowed session, so it
/// runs the **same** loop (one implementation, one behavior).
pub(crate) fn execute_script(
    db: &Hako,
    tx: &mut Option<SerializableTransaction>,
    script: &str,
    params: &HqlParams,
) -> Result<Vec<HqlRow>, HqlError> {
    let statements = parse(script)?;
    let mut rows = Vec::new();
    for statement in &statements {
        let lowered = lower(statement, params)?;
        match &lowered.command {
            Command::Begin => {
                if tx.is_some() {
                    return Err(plan_error("a transaction is already open"));
                }
                *tx = Some(db.begin_serializable_transaction());
            }
            Command::Commit => {
                let Some(open) = tx.take() else {
                    return Err(plan_error("`COMMIT` without a `BEGIN`"));
                };
                // The engine's own conflict detection - the same
                // validation, the same error classes.
                let _ = open.commit(db)?;
            }
            Command::Rollback => {
                let Some(open) = tx.take() else {
                    return Err(plan_error("`ROLLBACK` without a `BEGIN`"));
                };
                // The mutations never reach the engine.
                drop(open);
            }
            Command::Insert(plan) => {
                rows.extend(db.insert_rows(plan, tx.as_mut())?);
            }
            Command::Update(plan) => {
                rows.extend(db.update_rows(&lowered, plan, tx.as_mut())?);
            }
            Command::Delete(plan) => {
                rows.extend(db.delete_rows(&lowered, plan, tx.as_mut())?);
            }
            Command::Upsert(plan) => {
                rows.extend(db.upsert_rows(plan, tx.as_mut())?);
            }
            Command::Batch(plan) => {
                rows.extend(db.batch_rows(plan, tx.as_mut())?);
            }
            _ => rows.extend(db.hql_rows(&lowered, params, tx.as_mut())?),
        }
    }
    Ok(rows)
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

/// The document of a mutation's fields - the engine's document.
fn document_of(fields: &[(String, Value)]) -> crate::document::hako_doc::HakoDoc {
    let mut doc = crate::document::hako_doc::HakoDoc::default();
    for (name, value) in fields {
        doc.insert(name, value.clone());
    }
    doc
}

/// The mutations and the rows of an `INSERT` - the engine's batch and the
/// documents' ids and fields.
fn insert_mutations(plan: &InsertPlan) -> (Vec<BatchMutation>, Vec<HqlRow>) {
    let mutations = plan
        .rows
        .iter()
        .map(|row| BatchMutation::Put {
            collection: plan.collection.clone(),
            doc_id: row.doc_id.clone(),
            doc: document_of(&row.fields),
        })
        .collect();
    let rows = plan
        .rows
        .iter()
        .map(|row| HqlRow {
            id: row.doc_id.clone(),
            fields: row.fields.clone(),
        })
        .collect();
    (mutations, rows)
}

/// The rows of an `UPSERT` - the engine's shape: the document's id and its
/// fields, per row.
fn upsert_rows_of(plan: &UpsertPlan) -> Vec<(String, Vec<(String, Value)>)> {
    plan.rows
        .iter()
        .map(|row| (row.doc_id.clone(), row.fields.clone()))
        .collect()
}

/// The rows of an `UPSERT` - the affected document's id, the written
/// fields and the branch (`inserted` or `updated`).
fn upsert_outcome_rows(plan: &UpsertPlan, outcomes: Vec<UpsertOutcome>) -> Vec<HqlRow> {
    let mut rows = Vec::with_capacity(outcomes.len());
    for (row, outcome) in plan.rows.iter().zip(outcomes) {
        let mut fields = row.fields.clone();
        fields.push((
            "upserted".to_string(),
            Value::String(if outcome.inserted { "inserted" } else { "updated" }.to_string()),
        ));
        rows.push(HqlRow {
            id: outcome.doc_id,
            fields,
        });
    }
    rows
}

/// The row of a counted mutation - `updated` or `deleted`.
fn count_row(name: &str, count: usize) -> HqlRow {
    HqlRow {
        id: String::new(),
        fields: vec![(name.to_string(), Value::Int(count as i64))],
    }
}

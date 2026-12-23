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
//!   [WHERE <boolean>] [USE INDEX <name> | REQUIRE INDEX <name>]
//!   [ORDER BY <field> [ASC|DESC], ...]
//!   [LIMIT <n>] [OFFSET <n>]
//!   [CURSOR AT(...)|AFTER(...)|BEFORE(...)|TO(...)]
//!
//! SELECT <aggregate> [AS <name>], ... FROM <collection> [WHERE <boolean>]
//!   [USE INDEX <name> | REQUIRE INDEX <name>]
//! SELECT <group key>, <aggregate> [AS <name>], ... FROM <collection>
//!   [WHERE <boolean>] [GROUP BY <field> [, ...]] [HAVING <boolean>]
//!   [USE INDEX <name> | REQUIRE INDEX <name>]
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
//! SET SCHEMA <collection> FIELDS { <field>: <kind> [REQUIRED] [DEFAULT <literal>], ... }
//! CLEAR SCHEMA <collection>
//! SHOW SCHEMA <collection>
//! CREATE [COMPOSITE|FTS|VECTOR|TRAVERSE] INDEX <collection>.<field> | <collection> (<f> ASC|DESC, ...) [UNIQUE] [SPARSE]
//!   | <collection>.emb VECTOR <dim> COSINE|L2|INNER_PRODUCT {m: ..., ef_search: ...}
//! DROP [COMPOSITE|FTS|VECTOR|TRAVERSE] INDEX <same address>
//! SHOW INDEXES <collection>
//! EXPLAIN <read statement>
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
//!   `abs`, `round`, `floor`, `ceil`, `timestamp`, `coalesce`, `ifnull`)
//!   run over the projected rows. An expression never coerces: a
//!   non-numeric operand is a runtime error. The **defaulting** functions
//!   (`COALESCE`, `IFNULL`) skip an *absent* argument and return the first
//!   **present** one (a stored `NULL` is present and is returned as-is);
//!   all absent -> the column is absent. **`CASE WHEN <cond> THEN <expr>
//!   [WHEN ...] [ELSE <expr>] END`** is the conditional projection: the
//!   first arm whose condition is TRUE wins, only the taken branch
//!   evaluates (short-circuit), an absent field in a condition is UNKNOWN
//!   (branch not taken), and no arm with no `ELSE` is an absent column;
//!   `CASE` is a projection expression only (a filter value, a `DISTINCT`
//!   key or an aggregate argument refuses it);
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
//! * the **`COUNT(DISTINCT field)` is the engine's distinct count** (#753,
//!   `AggregateOp::CountDistinct`): the result key is `count_distinct_<field>`
//!   (aliasable with `AS`) and it composes with the other aggregates, flat
//!   or grouped; `COUNT(DISTINCT *)`, `COUNT(DISTINCT)` and a nested
//!   aggregate are parse errors;
//! * the **index hint is the engine's `use_index`/`require_index`** (#753):
//!   `USE INDEX <name>` is a preference, `REQUIRE INDEX <name>` fails closed
//!   (a runtime error when the named index cannot serve the query); `<name>`
//!   is a field, or the composite's fields joined with `,`; a point read
//!   refuses a hint;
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
//! * the **schema DDL is the engine's optional schema** (#754): `SET SCHEMA`
//!   replaces the declaration (`Hako::set_schema`; kinds are the bare wire
//!   names `string int float bool null array map bytes timestamp any`,
//!   `REQUIRED` and `DEFAULT <literal>` per field, empty `FIELDS {}` is a
//!   parse error), `CLEAR SCHEMA` removes it (`Hako::clear_schema`), `SHOW
//!   SCHEMA` answers one row per field (`field`, `kind`, `required`, and
//!   `default` when set; zero rows when schemaless). `SET`/`CLEAR` answer
//!   `{collection, fields}`; the DDL applies immediately (not transactional)
//!   and a `BATCH` block refuses it.
//! * the **index DDL is the engine's index lanes** (#755): bare `INDEX` is
//!   the secondary lane, `COMPOSITE`/`FTS`/`VECTOR`/`TRAVERSE` name the
//!   other lanes; single-field lanes are addressed `collection.field` (the
//!   same name a hint takes), a composite by its field list with explicit
//!   `ASC`/`DESC`, traverse by the collection path. `UNIQUE`/`SPARSE` are
//!   composite-only (`SPARSE` needs `UNIQUE`); a vector index carries
//!   `VECTOR <dim> <metric> {m, ef_construction, ef_search, binary_stage1}`.
//!   `CREATE`/`DROP` answer one row describing the index; `SHOW INDEXES`
//!   answers one row per index (zero when none). Dropping a missing index is
//!   a plan error; re-creating an identical one is a no-op; the DDL applies
//!   immediately (not transactional) and a `BATCH` block refuses it.
//! * the **`EXPLAIN <read statement>` is the engine's plan report** (#757):
//!   one row (`collection`, `scan`, `index`, `collection_rows`,
//!   `filter_count`, `filters_satisfied_by_index`, `order_by_satisfied`,
//!   `covering`, `index_hint`, `index_hint_honored`, `report`) from
//!   `Hako::explain_report` over the inner statement's query (hints ride the
//!   plan); a point read answers `scan = point-read`; the graph/vector
//!   commands answer their specialized scan. Nothing executes; a write, a
//!   DDL statement, a block or a transaction command under `EXPLAIN` is
//!   refused, and `EXPLAIN` inside a transaction is refused.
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
    Delete, Direction, Expr, Hybrid, IndexDecl, IndexLane, Insert, Match, Near, ObjectMember,
    OrderItem, Predicate, Projection, SchemaDeclaration, SchemaFieldDecl, Select, SelectItem, Stmt,
    Traverse, Update, Upsert, VectorIndexDecl, VectorQuery, WriteRow,
};
pub use eval::HavingPlan;
pub use lower::{
    lower, AggregateColumn, AggregatePlan, BatchPlan, Column, Command, DeletePlan, HybridPlan,
    IndexDdlOp, IndexDdlPlan, InsertPlan, JoinPlan, Lowered, MatchPlan, NearPlan, PointRead,
    ProjectionPlan, SchemaOp, SchemaPlan, UpdatePlan, UpsertPlan, WriteRowPlan,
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

/// #710: the parsed-AST cache of one engine.
///
/// Parsing is pure: the statements depend on the script text alone (the
/// parameters bind at lowering, not at parse), so a hit needs no
/// invalidation and no TTL. Bounded - a full map clears once, like the
/// other small caches - so a script-churning caller cannot grow it without
/// limit. A parse error is never cached (the caller gets the error).
pub(crate) struct HqlParseCache {
    map: std::sync::Mutex<hashbrown::HashMap<String, std::sync::Arc<Vec<Stmt>>>>,
}

impl Default for HqlParseCache {
    fn default() -> Self {
        Self {
            map: std::sync::Mutex::new(hashbrown::HashMap::new()),
        }
    }
}

/// The cache's entry bound - one full map clear past it.
const HQL_PARSE_CACHE_CAP: usize = 256;

impl HqlParseCache {
    fn get_or_parse(&self, script: &str) -> Result<std::sync::Arc<Vec<Stmt>>, HqlError> {
        if let Ok(cache) = self.map.lock() {
            if let Some(statements) = cache.get(script) {
                return Ok(std::sync::Arc::clone(statements));
            }
        }
        let statements = std::sync::Arc::new(parse(script)?);
        if let Ok(mut cache) = self.map.lock() {
            if cache.len() >= HQL_PARSE_CACHE_CAP {
                cache.clear();
            }
            cache.insert(script.to_string(), std::sync::Arc::clone(&statements));
        }
        Ok(statements)
    }
}

impl Hako {
    /// #710: the script's statements, from the engine's parse cache on a
    /// repeated script, from the parser otherwise.
    pub(crate) fn hql_parse(&self, script: &str) -> Result<std::sync::Arc<Vec<Stmt>>, HqlError> {
        self.hql_parse_cache.get_or_parse(script)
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

/// The projection of a narrow point read (#710).
enum FastProjection {
    /// `SELECT *` - the whole document.
    All,
    /// The named columns, in the `SELECT`'s order.
    Columns(Vec<String>),
}

/// #710: protect the narrow point-read shape - `SELECT * FROM c/id` or
/// `SELECT a, b FROM c/id` - from the parse and the lowering.
///
/// The shape is the one `lower_select` lowers to a `PointRead` with plain
/// top-level columns and no clause: the engine call is the same
/// `get_projected` the full path makes, only the tokenizing, the AST and
/// the plan are skipped. The recognizer accepts ONLY what the full path
/// accepts the same way - ASCII identifiers and whitespace, the two
/// keywords case-insensitive, plain column names (no dotted paths, no
/// aliases, no expressions), no quoted or nested paths, no WHERE / ORDER
/// BY / LIMIT / OFFSET / CURSOR / DISTINCT - and returns `None` for
/// anything else (numeric ids included: they are a parse error, not an
/// optimization target), so the full parser and lowering answer.
fn fast_point_read(script: &str) -> Option<(String, String, FastProjection)> {
    let bytes = script.as_bytes();
    let mut i = 0usize;
    let skip_ws = |i: &mut usize| {
        while *i < bytes.len() && matches!(bytes[*i], b' ' | b'\t' | b'\r' | b'\n') {
            *i += 1;
        }
    };
    let read_ident = |i: &mut usize| -> Option<&str> {
        let start = *i;
        let first = *bytes.get(*i)?;
        if !(first.is_ascii_alphabetic() || first == b'_') {
            return None;
        }
        *i += 1;
        while *i < bytes.len()
            && (bytes[*i].is_ascii_alphanumeric() || bytes[*i] == b'_')
        {
            *i += 1;
        }
        Some(&script[start..*i])
    };
    skip_ws(&mut i);
    let keyword = read_ident(&mut i)?;
    if !keyword.eq_ignore_ascii_case("SELECT") {
        return None;
    }
    skip_ws(&mut i);
    let projection = if bytes.get(i) == Some(&b'*') {
        i += 1;
        FastProjection::All
    } else {
        let mut columns = Vec::new();
        loop {
            skip_ws(&mut i);
            let column = read_ident(&mut i)?;
            // A column spelled `from` is ambiguous with the keyword - let
            // the full parser decide.
            if column.eq_ignore_ascii_case("FROM") {
                return None;
            }
            columns.push(column.to_string());
            skip_ws(&mut i);
            if bytes.get(i) == Some(&b',') {
                i += 1;
                continue;
            }
            break;
        }
        FastProjection::Columns(columns)
    };
    skip_ws(&mut i);
    let keyword = read_ident(&mut i)?;
    if !keyword.eq_ignore_ascii_case("FROM") {
        return None;
    }
    skip_ws(&mut i);
    let collection = read_ident(&mut i)?;
    skip_ws(&mut i);
    if bytes.get(i) != Some(&b'/') {
        return None;
    }
    i += 1;
    skip_ws(&mut i);
    let doc_id = read_ident(&mut i)?;
    skip_ws(&mut i);
    // Only optional trailing semicolons (`;`, `;;` - the parser allows any
    // number after a statement); anything else (a second statement, a
    // clause) is the full path's.
    while bytes.get(i) == Some(&b';') {
        i += 1;
        skip_ws(&mut i);
    }
    if i != bytes.len() {
        return None;
    }
    Some((collection.to_string(), doc_id.to_string(), projection))
}

/// #710: the fast point read - the engine's projected point read, the
/// SELECT's columns in the SELECT's order.
fn fast_point_read_rows(
    db: &Hako,
    collection: &str,
    doc_id: &str,
    projection: &FastProjection,
) -> Result<Vec<HqlRow>, HqlError> {
    let fields: Vec<String> = match projection {
        FastProjection::All => Vec::new(),
        FastProjection::Columns(columns) => columns.clone(),
    };
    let Some(row) = db.get_projected(collection, doc_id, &fields)? else {
        return Ok(Vec::new());
    };
    let fields = match projection {
        FastProjection::All => row,
        FastProjection::Columns(columns) => {
            // The same rule as `point_row`: a column the document does not
            // carry is absent from the row, the SELECT's order is kept.
            let mut out = Vec::with_capacity(columns.len());
            for name in columns {
                if let Some((_, value)) = row.iter().find(|(field, _)| field == name) {
                    out.push((name.clone(), value.clone()));
                }
            }
            out
        }
    };
    Ok(vec![HqlRow {
        id: doc_id.to_string(),
        fields,
    }])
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
    // #710: the narrow point read skips the parse and the lowering - the
    // engine call underneath is the same `get_projected` the full path
    // answers with. A transaction never takes the fast path: its read goes
    // through `tx.get` to feed the read-set.
    if tx.is_none() {
        if let Some((collection, doc_id, projection)) = fast_point_read(script) {
            return fast_point_read_rows(db, &collection, &doc_id, &projection);
        }
    }
    let statements = db.hql_parse(script)?;
    let mut rows = Vec::new();
    for statement in statements.iter() {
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
            // #754: schema DDL applies immediately (not transactional) - the
            // engine's own calls; the rows echo the resulting state.
            Command::Schema(plan) => {
                rows.extend(schema_ddl_rows(db, plan)?);
            }
            Command::IndexDdl(plan) => {
                rows.extend(index_ddl_rows(db, plan, params)?);
            }
            // #757: `EXPLAIN` reports the inner statement's plan; nothing
            // runs. Inside a transaction it is refused (the transaction's
            // reads feed the read-set - there is no plan-only read).
            Command::Explain(inner) => {
                if tx.is_some() {
                    return Err(plan_error("`EXPLAIN` cannot run inside a transaction"));
                }
                rows.extend(explain_rows(db, inner)?);
            }
            _ => rows.extend(db.hql_rows(&lowered, params, tx.as_mut())?),
        }
    }
    Ok(rows)
}

/// #754: the rows of a schema DDL statement - the engine's own calls. `SET`
/// and `CLEAR` echo `{collection, fields}`; `SHOW` answers one row per
/// declared field `{field, kind, required, [default]}`, none when schemaless.
fn schema_ddl_rows(db: &Hako, plan: &SchemaPlan) -> Result<Vec<HqlRow>, HqlError> {
    match &plan.op {
        SchemaOp::Set(schema) => {
            db.set_schema(&plan.collection, schema.clone())?;
            let fields = db
                .schema(&plan.collection)
                .map(|s| s.fields.len())
                .unwrap_or(0);
            Ok(vec![HqlRow {
                id: String::new(),
                fields: vec![
                    ("collection".to_string(), Value::String(plan.collection.clone())),
                    ("fields".to_string(), Value::Int(fields as i64)),
                ],
            }])
        }
        SchemaOp::Clear => {
            db.clear_schema(&plan.collection)?;
            Ok(vec![HqlRow {
                id: String::new(),
                fields: vec![
                    ("collection".to_string(), Value::String(plan.collection.clone())),
                    ("fields".to_string(), Value::Int(0)),
                ],
            }])
        }
        SchemaOp::Show => {
            let Some(schema) = db.schema(&plan.collection) else {
                return Ok(Vec::new());
            };
            Ok(schema
                .fields
                .iter()
                .map(|rule| {
                    let mut fields = vec![
                        ("field".to_string(), Value::String(rule.name.clone())),
                        ("kind".to_string(), Value::String(rule.kind.name().to_string())),
                        ("required".to_string(), Value::Bool(rule.required)),
                    ];
                    if let Some(default) = &rule.default {
                        fields.push(("default".to_string(), default.clone()));
                    }
                    HqlRow {
                        id: String::new(),
                        fields,
                    }
                })
                .collect())
        }
    }
}

/// #755: the rows of an index DDL statement - the engine's own calls.
fn index_ddl_rows(
    db: &Hako,
    plan: &IndexDdlPlan,
    _params: &HqlParams,
) -> Result<Vec<HqlRow>, HqlError> {
    use crate::hql::ast::{IndexDecl, IndexLane};
    fn field_text(decl: &IndexDecl) -> String {
        match decl.lane {
            IndexLane::Composite => decl
                .fields
                .iter()
                .map(|(f, asc)| format!("{f} {}", if *asc { "ASC" } else { "DESC" }))
                .collect::<Vec<_>>()
                .join(", "),
            IndexLane::Traverse => decl.collection.clone(),
            _ => decl.field.clone().unwrap_or_default(),
        }
    }
    match &plan.op {
        IndexDdlOp::Create(decl) => {
            match decl.lane {
                IndexLane::Secondary => db.create_index(&decl.collection, decl.field.as_deref().unwrap())?,
                IndexLane::Fts => db.create_fts_index(&decl.collection, decl.field.as_deref().unwrap())?,
                IndexLane::Traverse => db.create_traverse_index(&decl.collection)?,
                IndexLane::Composite => {
                    let fields: Vec<(String, crate::index::composite::definition::SortDirection)> = decl
                        .fields
                        .iter()
                        .map(|(f, asc)| {
                            (
                                f.clone(),
                                if *asc {
                                    crate::index::composite::definition::SortDirection::Asc
                                } else {
                                    crate::index::composite::definition::SortDirection::Desc
                                },
                            )
                        })
                        .collect();
                    // Re-creating an identical signature is a no-op.
                    let existing = db.list_indexes(Some(&decl.collection)).composite.into_iter().find(|i| {
                        i.unique == decl.unique
                            && i.sparse == decl.sparse
                            && i.fields.len() == fields.len()
                            && i.fields.iter().zip(&fields).all(|(a, (f, dir))| {
                                a.field == *f
                                    && a.direction
                                        == match dir {
                                            crate::index::composite::definition::SortDirection::Asc => "asc",
                                            crate::index::composite::definition::SortDirection::Desc => "desc",
                                        }
                            })
                    });
                    if existing.is_none() {
                        db.create_composite_index_ex(
                            &decl.collection,
                            fields,
                            decl.unique,
                            decl.sparse,
                            None,
                        )?;
                    }
                }
                IndexLane::Vector => {
                    let vector = decl.vector.as_ref().expect("lowering requires the VECTOR clause");
                    let metric = match vector.metric.as_str() {
                        "cosine" => crate::index::vector::Metric::Cosine,
                        "l2" => crate::index::vector::Metric::L2,
                        "inner_product" => crate::index::vector::Metric::InnerProduct,
                        other => {
                            return Err(plan_error(&format!("unknown vector metric `{other}`")))
                        }
                    };
                    let mut hnsw = crate::index::vector::HnswParams::default();
                    for member in &vector.params {
                        // The params were evaluated and validated at lowering;
                        // read the literal back here.
                        match (&member.value, member.name.as_str()) {
                            (Expr::Literal(Value::Bool(v)), "binary_stage1") => {
                                hnsw.binary_stage1 = *v;
                            }
                            (Expr::Literal(Value::Int(n)), name) if *n >= 0 => {
                                let int = *n as usize;
                                match name {
                                    "m" => hnsw.m = Some(int),
                                    "ef_construction" => hnsw.ef_construction = Some(int),
                                    "ef_search" => hnsw.ef_search = Some(int),
                                    _ => {}
                                }
                            }
                            _ => {
                                return Err(plan_error(&format!(
                                    "the vector parameter `{}` is a constant literal",
                                    member.name
                                )))
                            }
                        }
                    }
                    db.create_vector_index_with_params(
                        &decl.collection,
                        decl.field.as_deref().unwrap(),
                        vector.dim,
                        metric,
                        hnsw,
                    )?;
                }
            }
            let mut fields_vec = vec![
                ("collection".to_string(), Value::String(decl.collection.clone())),
                ("lane".to_string(), Value::String(decl.lane.name().to_string())),
            ];
            if decl.lane == IndexLane::Composite {
                let info = db
                    .list_indexes(Some(&decl.collection))
                    .composite
                    .into_iter()
                    .find(|i| {
                        i.unique == decl.unique
                            && i.sparse == decl.sparse
                            && i.fields.len() == decl.fields.len()
                            && i.fields.iter().zip(&decl.fields).all(|(a, (f, asc))| {
                                a.field == *f
                                    && a.direction == if *asc { "asc" } else { "desc" }
                            })
                    });
                if let Some(info) = info {
                    fields_vec.push(("id".to_string(), Value::Int(info.id as i64)));
                }
                fields_vec.push(("fields".to_string(), Value::String(field_text(decl))));
                fields_vec.push(("unique".to_string(), Value::Bool(decl.unique)));
                fields_vec.push(("sparse".to_string(), Value::Bool(decl.sparse)));
            } else {
                fields_vec.push(("fields".to_string(), Value::String(field_text(decl))));
            }
            Ok(vec![HqlRow { id: String::new(), fields: fields_vec }])
        }
        IndexDdlOp::Drop(decl) => {
            let list = db.list_indexes(Some(&decl.collection));
            let missing = |what: &str| {
                plan_error(&format!(
                    "no {what} index `{}` on `{}`",
                    field_text(decl),
                    decl.collection
                ))
            };
            match decl.lane {
                IndexLane::Secondary => {
                    let field = decl.field.as_deref().unwrap();
                    if !list.secondary.get(&decl.collection).is_some_and(|f| f.iter().any(|x| x == field)) {
                        return Err(missing("secondary"));
                    }
                    db.drop_index(&decl.collection, field)?;
                }
                IndexLane::Fts => {
                    let field = decl.field.as_deref().unwrap();
                    if !list.fts.get(&decl.collection).is_some_and(|f| f.iter().any(|x| x == field)) {
                        return Err(missing("fts"));
                    }
                    db.drop_fts_index(&decl.collection, field)?;
                }
                IndexLane::Vector => {
                    let field = decl.field.as_deref().unwrap();
                    if !list.vector.get(&decl.collection).is_some_and(|v| v.iter().any(|x| x.field == field)) {
                        return Err(missing("vector"));
                    }
                    db.drop_vector_index(&decl.collection, field)?;
                }
                IndexLane::Traverse => {
                    if !list.traverse.iter().any(|c| c == &decl.collection) {
                        return Err(missing("traverse"));
                    }
                    db.drop_traverse_index(&decl.collection)?;
                }
                IndexLane::Composite => {
                    let info = db
                        .list_indexes(Some(&decl.collection))
                        .composite
                        .into_iter()
                        .find(|i| {
                            i.unique == decl.unique
                                && i.sparse == decl.sparse
                                && i.fields.len() == decl.fields.len()
                                && i.fields.iter().zip(&decl.fields).all(|(a, (f, asc))| {
                                    a.field == *f
                                        && a.direction == if *asc { "asc" } else { "desc" }
                                })
                        })
                        .ok_or_else(|| missing("composite"))?;
                    db.drop_composite_index(&decl.collection, info.id)?;
                }
            }
            Ok(vec![HqlRow {
                id: String::new(),
                fields: vec![
                    ("collection".to_string(), Value::String(decl.collection.clone())),
                    ("lane".to_string(), Value::String(decl.lane.name().to_string())),
                    ("fields".to_string(), Value::String(field_text(decl))),
                ],
            }])
        }
        IndexDdlOp::Show => {
            let list = db.list_indexes(Some(&plan.collection));
            let mut rows = Vec::new();
            for field in list.secondary.get(&plan.collection).into_iter().flatten() {
                rows.push(HqlRow {
                    id: String::new(),
                    fields: vec![
                        ("lane".to_string(), Value::String("secondary".into())),
                        ("fields".to_string(), Value::String(field.clone())),
                        ("unique".to_string(), Value::Bool(false)),
                        ("sparse".to_string(), Value::Bool(false)),
                    ],
                });
            }
            for field in list.fts.get(&plan.collection).into_iter().flatten() {
                rows.push(HqlRow {
                    id: String::new(),
                    fields: vec![
                        ("lane".to_string(), Value::String("fts".into())),
                        ("fields".to_string(), Value::String(field.clone())),
                        ("unique".to_string(), Value::Bool(false)),
                        ("sparse".to_string(), Value::Bool(false)),
                    ],
                });
            }
            for info in &list.composite {
                if info.collection != plan.collection {
                    continue;
                }
                let text = info
                    .fields
                    .iter()
                    .map(|f| format!("{} {}", f.field, f.direction.to_uppercase()))
                    .collect::<Vec<_>>()
                    .join(", ");
                rows.push(HqlRow {
                    id: String::new(),
                    fields: vec![
                        ("lane".to_string(), Value::String("composite".into())),
                        ("fields".to_string(), Value::String(text)),
                        ("unique".to_string(), Value::Bool(info.unique)),
                        ("sparse".to_string(), Value::Bool(info.sparse)),
                        ("id".to_string(), Value::Int(info.id as i64)),
                    ],
                });
            }
            for info in list.vector.get(&plan.collection).into_iter().flatten() {
                rows.push(HqlRow {
                    id: String::new(),
                    fields: vec![
                        ("lane".to_string(), Value::String("vector".into())),
                        ("fields".to_string(), Value::String(info.field.clone())),
                        ("unique".to_string(), Value::Bool(false)),
                        ("sparse".to_string(), Value::Bool(false)),
                        ("params".to_string(), Value::String(format!(
                            "dim={} metric={} m={:?} ef_construction={:?} ef_search={:?} binary_stage1={}",
                            info.dim, info.metric, info.m, info.ef_construction, info.ef_search, info.binary_stage1
                        ))),
                    ],
                });
            }
            if list.traverse.iter().any(|c| c == &plan.collection) {
                rows.push(HqlRow {
                    id: String::new(),
                    fields: vec![
                        ("lane".to_string(), Value::String("traverse".into())),
                        ("fields".to_string(), Value::String(plan.collection.clone())),
                        ("unique".to_string(), Value::Bool(false)),
                        ("sparse".to_string(), Value::Bool(false)),
                    ],
                });
            }
            Ok(rows)
        }
    }
}

/// #757: the row of an `EXPLAIN` statement - the engine's own explain
/// report for the inner statement's query, or a specialized-scan row for
/// the graph/vector commands. Nothing executes.
fn explain_rows(db: &Hako, inner: &Lowered) -> Result<Vec<HqlRow>, HqlError> {
    let row = |fields: Vec<(&str, Value)>| HqlRow {
        id: String::new(),
        fields: fields.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
    };
    if let Some(point) = &inner.point_read {
        return Ok(vec![row(vec![
            ("collection", Value::String(point.collection.clone())),
            ("scan", Value::String("point-read".into())),
            ("doc_id", Value::String(point.doc_id.clone())),
        ])]);
    }
    match &inner.command {
        Command::Query | Command::Aggregate(_) | Command::Join(_) => {
            let report = db.explain_report(inner.query.clone())?;
            Ok(vec![row(vec![
                ("collection", Value::String(report.collection.clone())),
                ("scan", Value::String(report.scan.clone())),
                (
                    "index",
                    report
                        .index
                        .clone()
                        .map(Value::String)
                        .unwrap_or(Value::Null),
                ),
                ("collection_rows", Value::Int(report.collection_rows as i64)),
                ("filter_count", Value::Int(report.filter_count as i64)),
                (
                    "filters_satisfied_by_index",
                    Value::Bool(report.filters_satisfied_by_index),
                ),
                ("order_by_satisfied", Value::Bool(report.order_by_satisfied)),
                ("covering", Value::Bool(report.covering)),
                (
                    "index_hint",
                    report
                        .index_hint
                        .clone()
                        .map(Value::String)
                        .unwrap_or(Value::Null),
                ),
                ("index_hint_honored", Value::Bool(report.index_hint_honored)),
                ("report", Value::String(report.to_string())),
            ])])
        }
        Command::Match(plan) => Ok(vec![row(vec![
            ("collection", Value::String(plan.collection.clone())),
            ("scan", Value::String("match-walk".into())),
            ("doc_id", Value::String(plan.doc_id.clone())),
        ])]),
        Command::Near(plan) => Ok(vec![row(vec![
            ("collection", Value::String(plan.collection.clone())),
            ("scan", Value::String("vector-knn".into())),
            ("field", Value::String(plan.field.clone())),
        ])]),
        Command::Hybrid(plan) => Ok(vec![row(vec![
            ("collection", Value::String(plan.collection.clone())),
            ("scan", Value::String("hybrid-rrf".into())),
            ("field", Value::String(plan.text_field.clone())),
        ])]),
        _ => Err(plan_error(
            "`EXPLAIN` explains a read statement only",
        )),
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

#[cfg(test)]
mod fast_point_read_tests {
    use super::*;

    fn shape(script: &str) -> Option<(String, String, Vec<String>)> {
        fast_point_read(script).map(|(collection, doc_id, projection)| {
            let columns = match projection {
                FastProjection::All => vec!["*".to_string()],
                FastProjection::Columns(columns) => columns,
            };
            (collection, doc_id, columns)
        })
    }

    #[test]
    fn the_narrow_point_read_shape_is_recognized() {
        assert_eq!(
            shape("SELECT * FROM users/u1"),
            Some(("users".into(), "u1".into(), vec!["*".into()]))
        );
        assert_eq!(
            shape("select name, age from users/u1;"),
            Some(("users".into(), "u1".into(), vec!["name".into(), "age".into()]))
        );
        // Digits in an identifier are ordinary (`p_0000` is a valid id).
        assert_eq!(
            shape("SELECT key, score FROM hql_ids/p_0000"),
            Some(("hql_ids".into(), "p_0000".into(), vec!["key".into(), "score".into()]))
        );
        // Any number of trailing semicolons (the parser allows them).
        assert_eq!(
            shape("SELECT * FROM c/id ; ;"),
            Some(("c".into(), "id".into(), vec!["*".into()]))
        );
    }

    #[test]
    fn every_other_shape_goes_to_the_full_parser() {
        for script in [
            // a clause
            "SELECT * FROM users/u1 WHERE age > 20",
            "SELECT * FROM users/u1 ORDER BY age",
            "SELECT * FROM users/u1 LIMIT 0",
            "SELECT * FROM users/u1 LIMIT 1",
            "SELECT * FROM users/u1 OFFSET 1",
            "SELECT * FROM users/u1 CURSOR AT (30)",
            // not the narrow projection
            "SELECT DISTINCT name FROM users/u1",
            "SELECT name AS n FROM users/u1",
            "SELECT age * 2 AS doubleAge FROM users/u1",
            "SELECT profile.city AS city FROM users/u1",
            // a nested or quoted path
            "SELECT * FROM users/u1/orders",
            "SELECT * FROM \"users\"/u1",
            // a numeric id is a parse error, not an optimization target
            "SELECT * FROM records/0000000011",
            // two statements
            "SELECT * FROM users/u1; SELECT * FROM users/u2",
            "BEGIN; SELECT * FROM users/u1; COMMIT",
            // a collection-only select
            "SELECT * FROM users",
            // a column spelled like the keyword
            "SELECT from FROM users/u1",
            // a parse error
            "SELECT * FROM",
        ] {
            assert!(shape(script).is_none(), "must go to the full parser: {script}");
        }
    }

    #[test]
    fn the_parse_cache_skips_the_parser_and_keeps_errors_out() {
        let cache = HqlParseCache::default();
        let first = cache.get_or_parse("SELECT a FROM c WHERE b = $x").expect("parse");
        let second = cache.get_or_parse("SELECT a FROM c WHERE b = $x").expect("parse");
        assert!(std::sync::Arc::ptr_eq(&first, &second), "the second call is a cache hit");
        // A parse error is answered every time, never cached as a success.
        assert!(cache.get_or_parse("SELECT FROM").is_err());
        assert!(cache.get_or_parse("SELECT FROM").is_err());
        // A different script is a different entry.
        let other = cache.get_or_parse("SELECT a FROM d").expect("parse");
        assert!(!std::sync::Arc::ptr_eq(&first, &other));
    }
}

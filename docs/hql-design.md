# HQL - the Hako Query Language: the design study (Phase 1)

**Status:** the Phase 1 study of #501. A recommendation for every open
decision, with the reason and the engine facts it rests on. Nothing here
is implemented yet - the phases are listed in §16.

**The one-sentence version.** HQL is a **command language** that lowers to
the engine's existing `Query`/`QueryPlan`/engine calls: it is a parser, an
AST, a lowering and an evaluator over projected rows - never a second
execution engine.

---

## 1. Scope and non-goals

**In scope (v1):** the read commands (`SELECT`), the mutations
(`INSERT`/`UPDATE`/`DELETE`), the transactions (`BEGIN`/`COMMIT`/`ROLLBACK`),
the graph command (`TRAVERSE`/`MATCH`), the vector commands
(`NEAR`/`HYBRID`), one expression language shared by all of them, and one
result shape.

**Not in scope (v1):**

* **no schema layer** - no `CREATE TABLE`, no column declaration, no
  migration. A collection is a bag of dynamic documents; a field is
  whatever a document happens to carry;
* **no user functions** - the expression language is closed (the built-ins
  of §13). The C ABI cannot take a closure, so a user-supplied function
  could not be exposed through FFI/JS at all - an open extension point
  would be a promise the FFI cannot keep;
* **no second execution engine** - every statement lowers to the existing
  API, so the engine's planning (index selection, residual filters, cursor
  windows, projection pushdown) is inherited, not re-invented;
* **no writes to the storage model** - the subcollection naming stays as
  it is (§5).

---

## 2. The lexical layer

| rule | decision | why |
|---|---|---|
| keywords | **case-insensitive** (`select`, `SELECT`, `Select` are the same) | the language is meant to be typed by humans and by gateways; the engine's own names are case-sensitive, and the language's keywords are not data |
| identifiers | **case-sensitive**: `[A-Za-z_][A-Za-z0-9_]*` | the collection and field names are the engine's data - `Users` and `users` are different collections there, so the language must not fold them |
| quoted identifiers | `"..."` - any characters, `""` escapes a quote | the only way to name a collection that contains a `/` (§5) or a space |
| string literals | `'...'` - `''` escapes a quote | the CQL spelling; the double quotes stay free for identifiers |
| numbers | `123` -> `Int`, `1.5` / `1e3` -> `Float` | the literal's type is its spelling; there is no implicit widening (a `Float` literal compared with an `Int` field compares numerically - the engine's rule) |
| booleans / null | `TRUE`, `FALSE`, `NULL` | the three literals the engine's `Value` carries |
| comments | `--` to the end of the line, `/* ... */` (not nested) | the two spellings the SQL dialects use |
| statement terminator | `;` is **optional** | a script may be one statement or many; the terminator is allowed but never required |
| parameters | `$name` or `$1` | the values come from the caller (§11) |

The keywords that are **not** reserved words: `count`, `sum`, `avg`, `min`,
`max` are only special inside an aggregate call; `true`/`false`/`null` are
literals, but a field named `null` must be quoted.

---

## 3. The grammar

The EBNF. `?` = optional, `*` = zero or more, `|` = alternatives.

```ebnf
script        = statement ( ";" statement )* ";"? ;

statement     = select | insert | upsert | update | delete | batch
              | begin | commit | rollback
              | traverse | match | near | hybrid ;

select        = "SELECT" [ "DISTINCT" ] projection_list "FROM" path
                where_clause? group_clause? order_clause?
                limit_clause? offset_clause? cursor_clause? ;

projection_list = "*" | select_item ( "," select_item )* ;
select_item   = expression [ "AS" identifier ] ;

path          = identifier ( "/" identifier )* ;      (* see §5 - one segment is a
                                                        collection, two are the point
                                                        read, three or more are the
                                                        nested collection path *)

where_clause  = "WHERE" boolean ;
group_clause  = "GROUP" "BY" path ( "," path )* ;
order_clause  = "ORDER" "BY" order_item ( "," order_item )* ;
order_item    = path [ "ASC" | "DESC" ] ;
limit_clause  = "LIMIT" integer ;
offset_clause = "OFFSET" integer ;
cursor_clause = "CURSOR" cursor_bound [ "," cursor_bound ]* ;
cursor_bound  = ( "AT" | "AFTER" | "BEFORE" | "TO" ) "(" literal_list ")" ;

boolean       = disjunction ;
disjunction   = conjunction ( "OR" conjunction )* ;
conjunction   = negation ( "AND" negation )* ;
negation      = "NOT" negation | primary ;
primary       = "(" boolean ")"
              | comparison | existence | elem_match | array_predicate ;

comparison    = path op literal
              | path "IN" "(" literal_list ")"
              | path "NOT" "IN" "(" literal_list ")"
              | path "BETWEEN" literal "AND" literal
              | path "LIKE" string ;
op            = "=" | "==" | "!=" | "<>" | ">" | ">=" | "<" | "<=" ;
existence     = path ( "EXISTS" | "IS" "NULL" | "IS" "NOT" "NULL" ) ;
elem_match    = path "ANY" "(" filter_list ")" ;
array_predicate = path "ANY" "OF" "(" literal_list ")"      (* array_contains_any *)
                 | path "ALL" "OF" "(" literal_list ")"      (* array_contains_all *)
                 | path "ALL" "WHERE" op literal ;           (* array_all - the element itself *)
filter_list   = filter ( "," filter )* ;
filter        = path op literal ;

insert        = "INSERT" "INTO" path [ "ID" literal ] "VALUES" object ( "," object )* ;
upsert        = "UPSERT" "INTO" path [ "ID" literal ] "CONFLICT" path "VALUES" object ( "," object )* ;
update        = "UPDATE" path "SET" assignment ( "," assignment )* where_clause? ;
assignment    = path "=" expression ;
delete        = "DELETE" "FROM" path where_clause? ;

batch         = "BATCH" ";" statement ( ";" statement )* "END" ;

begin         = "BEGIN" [ "TRANSACTION" ] ;
commit        = "COMMIT" ;
rollback      = "ROLLBACK" ;

traverse      = "TRAVERSE" "FROM" path [ "EDGE" identifier ] [ "VIA" identifier ]
                        [ "DEPTH" integer ] [ "DIR" ( "OUTGOING" | "INCOMING" | "BOTH" ) ]
                        where_clause? order_clause? limit_clause? ;
match         = "MATCH" path [ "VIA" identifier ] [ "DEPTH" integer ] [ "LIMIT" integer ] ;
near          = "NEAR" identifier "FIELD" identifier "VECTOR" vector_literal "LIMIT" integer ;
hybrid        = "HYBRID" identifier "TEXT" identifier string
                        "VECTOR" identifier vector_literal "LIMIT" integer ;
```

**The graph and vector commands (Phase 5's spellings).** The study's
first draft spelled the walk `MATCH a -- e --> b`; the engine cannot
filter on a target (the filters are field-based, and the document id is
not a field), so the arrow form is **dropped**: the `MATCH` walks from
the anchor and the path rides in the row (`_path`). The `HYBRID` names
the vector field with the same `VECTOR` keyword it uses for the query
vector (`HYBRID c TEXT f 'q' VECTOR g VECTOR [...] LIMIT k`).

**The write batch's spellings (Phase 9).** The `INSERT`/`UPSERT` carry
an **optional** `ID` clause: with it the statement is the **single-row**
form (the id is explicit), without it the statement is the **multi-row**
form (each object carries its id in the reserved `ID` member - the
document's **key**, not a stored field). The `BATCH` block is
`BATCH; <statement>; ...; END;` - the statements are the write
statements, and the block ends with `END`.

### 3.1 The expressions

The projection's expressions are a **smaller** language than the WHERE's
boolean expressions:

```ebnf
expression    = term ( ("+" | "-") term )* ;
term          = factor ( ("*" | "/") factor )* ;
factor        = [ "-" ] ( number | string | "TRUE" | "FALSE" | "NULL"
                       | path | "(" expression ")" | function_call
                       | "$" parameter ) ;
function_call = identifier "(" [ expression ( "," expression )* ] ")" ;
```

**No `||` string concatenation and no implicit string/number coercion in
v1**: the engine's `Value` has no textual-concatenation operator and no
coercion table, and inventing one in HQL would give the language a
comparison rule the engine does not have (§9).

### 3.2 What the grammar refuses, and where

* a **bare expression in the projection without `AS`** is allowed, but its
  output name is the expression's **source text** (`score * 2` -> the
  column `score * 2`)? No - that is a trap. **Decision: an expression
  without `AS` is a parse error** ("an expression needs an alias: `AS
  name`"). A plain field reference needs no alias (its name is the field
  name, §6).
* `SELECT` with **no** projection item other than `*` and a `GROUP BY`:
  the aggregate-only shape (§10).
* the semicolon is optional, so `SELECT * FROM a SELECT * FROM b` is a
  parse error (two statements need a `;`).

---

## 4. The AST

The AST is a plain data tree - no engine types in it (the lowering is the
only place that knows the engine).

```rust
pub enum Stmt {
    Select(Select),
    Join(Join),
    Insert(Insert),
    Upsert(Upsert),
    Update(Update),
    Delete(Delete),
    Batch(Batch),
    Begin,
    Commit,
    Rollback,
    Traverse(Traverse),
    Match(Match),
    Near(Near),
    Hybrid(Hybrid),
}

pub struct Select {
    pub projection: Projection,      // All | Items(Vec<SelectItem>)
    pub path: Path,
    pub filter: Option<BoolExpr>,
    pub group_by: Vec<Path>,
    pub order_by: Vec<OrderItem>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    pub cursor: Vec<CursorBound>,
}

pub enum Projection { All, Items(Vec<SelectItem>) }

pub struct SelectItem {
    pub expr: Expr,
    pub alias: Option<String>,
}

// The write statements carry a row list: the single-row form is the
// one-row case, and the multi-row form is the same statement with one
// row per object.
pub struct Insert {
    pub collection: CollectionPath,
    pub rows: Vec<WriteRow>,
}

pub struct Upsert {
    pub collection: CollectionPath,
    pub conflict_field: String,
    pub rows: Vec<WriteRow>,
}

pub struct WriteRow {
    pub doc_id: Option<Expr>,       // the multi-row form's `ID` member
    pub values: Vec<ObjectMember>,
}

pub struct Batch {
    pub statements: Vec<Stmt>,
}

pub enum Expr {
    Literal(Value),
    Path(Path),
    Binary { op: ArithOp, lhs: Box<Expr>, rhs: Box<Expr> },
    Neg(Box<Expr>),
    Call { name: String, args: Vec<Expr> },
    Param(String),
}

pub enum BoolExpr {
    And(Box<BoolExpr>, Box<BoolExpr>),
    Or(Box<BoolExpr>, Box<BoolExpr>),
    Not(Box<BoolExpr>),
    Predicate(Predicate),
}

pub enum Predicate {
    Compare { path: Path, op: CompareOp, value: Expr },
    In { path: Path, values: Vec<Expr>, negated: bool },
    Between { path: Path, lo: Expr, hi: Expr },
    Like { path: Path, pattern: Expr },
    Exists { path: Path },
    IsNull { path: Path, negated: bool },
    ElemMatch { path: Path, filters: Vec<Predicate> },
    ArrayAnyOf { path: Path, values: Vec<Expr> },
    ArrayAllOf { path: Path, values: Vec<Expr> },
    ArrayAll { path: Path, predicate: Box<Predicate> },
}
```

`Path` is a list of segments (`profile.city` -> `["profile", "city"]`);
the **dotted** spelling is the engine's (§5.3).

---

## 5. The path model

#501 §3.2 question 1 asks: option (A) (keep the storage model, compose the
name in HQL) or option (B) (fix the model - the derived name carries the
parent collection).

### 5.1 The engine's facts (why the question exists)

* `Hako::put_subdocument(col, parent_id, subcol, subid, doc)` writes into
  the collection named **`{parent_id}/{subcol}`** - the parent collection's
  name is **not** part of the derived name;
* two parents with the same doc id in different collections therefore
  **share** a subcollection: `users/u1/orders` and `carts/u1/orders` are
  the same collection;
* there is **no** read/query API for subcollections - a subcollection is
  read by querying the derived collection name directly.

### 5.2 The decision: option (A), and the language does not pretend

**Option (A) - the storage model stays.** Option (B) is a **storage and
behaviour change**: every existing subcollection's data moves, and
`put_subdocument` changes what it writes. That is its own issue with its
own migration story and its own measurement - it does not belong in a
language round, and HQL v1 must not depend on it.

Under (A), HQL addresses a collection in exactly these ways:

| spelling | meaning |
|---|---|
| `FROM users` | the collection `users` |
| `FROM users/u1` | the **point read**: the document `u1` in the collection `users` |
| `FROM users/u1/orders` | the **nested collection** path: the collection named `users/u1/orders` - the **full** path |
| `FROM "u1/orders"` | the collection `u1/orders` - a **quoted** identifier names a collection literally, including the model's derived names |

The **segment count decides**: one segment is a collection, two are the point
read, three or more are the nested collection path - the same rule the
engine's storage uses (a slash-name is one collection).

The 3+-segment spelling stopped being a parse error when the **full-path
nested family** landed in the engine (#637: `Hako::nested_collection` and its
helpers). Under that family the nested collection's name **carries the parent
collection** - `users/u1/orders` and `carts/u1/orders` are two different
collections - so the spelling no longer promises a distinction the engine does
not have; it names the collection that exists.

**The legacy derivation is never re-interpreted**: `FROM users/u1/orders` is
the full path, never the legacy `u1/orders`. The legacy derived collections
are addressed by the **quoted** form (`FROM "u1/orders"`), which keeps
working and never changes meaning - so the grammar never moves a consumer's
data.

**What happens to the data written under the other option:** nothing moves.
Option (B) is a *future* storage issue; if it lands, the migration is its
business (read the old `parent_id/subcol`, write the new
`col/parent_id/subcol`), and HQL's quoted form keeps working either way
(a quoted name is a literal).

### 5.3 The dotted paths (the fields)

The field paths are the engine's: `profile.city` is `HakoDoc::get_path`'s
Map-only descent. HQL uses the same spelling and the same rules - a
segment that is not a Map is **absent** (not an error), and a path into a
non-Map is a decided "no value".

The path separator for the **collection** is `/`, for the **fields** it is
`.`. A collection name that contains a `.` is possible in the engine; the
quoted identifier covers it (`FROM "a.b"`).

---

## 6. The projection: aliases and expressions

#501 §9.4 asks where the alias/expression layer lives. The engine's
projection is a **list of field names** (`Query::projection`,
`Hako::query_projected(query, &fields)`) - it cannot carry an expression.

**Decision: the alias/expression layer lives in HQL, over the projected
rows; the engine's projection carries only the field paths.**

The lowering of `SELECT name, score * 2 AS doubleScore FROM users`:

1. the **referenced field paths** are collected from the projection
   (`name`, `score`) and passed to the engine as the projection
   (`select_fields(["name", "score"])`) - **the pushdown is preserved**:
   the engine decodes only those fields;
2. the engine returns the projected rows (`Vec<(String,
   Vec<(String, Value)>)>`);
3. HQL's evaluator computes each output column: a plain reference is the
   value at the path; an expression is evaluated over the row's projected
   fields.

**The output names:** a plain field reference is named by its **last
segment** (`profile.city` -> the column `city`; `profile` -> `profile`);
an expression is named by its **alias** (`AS doubleScore`). A plain
reference may also be aliased (`profile.city AS city`), which is the
explicit spelling of the same thing.

**Why not in the engine:** an expression in the engine's projection would
be a new projection form in the hot path (the decoder, the covering-read
path, the plan cache key) for a feature only HQL needs - and the repo's
rule is *generic engine improvement only*. The expression layer over
projected rows is HQL's own code and costs the engine nothing.

**The cost, stated honestly:** the expressions are evaluated **after** the
projection, so the engine cannot push an expression into the scan. An
expression over a field that is not projected is impossible (the evaluator
sees only the projected fields) - which is exactly why the lowering
collects the referenced paths. A future "expression pushdown" would be an
engine issue (a generic one: a projected *computed* column).

---

## 7. The WHERE: the engine's boolean shape, and what HQL refuses

The engine's filter shape is **not** a general boolean tree. The final
match is:

```
AND( every plain filter holds )
AND( at least one OR-group holds - the groups are OR'ed with each other )
AND( no negated group holds )
AND( every elemMatch clause holds )
```

That is the whole shape (`src/query/query.rs`: `filters`, `or_groups`,
`not_groups`, `elem_match`; the evaluation in
`src/query/executor/worker.rs`: `validate_final_match`).

So the shapes that **lower**:

| HQL | lowering |
|---|---|
| `a AND b` | `filters = [a, b]` |
| `a OR b` | one `or_group = [a, b]` |
| `a AND (b OR c)` | `filters = [a]`, `or_groups = [[b, c]]` |
| `NOT a` | a negated group (AND logic) |
| `NOT (a OR b)` | a negated group (OR logic) |
| `a AND NOT b` | `filters = [a]`, a negated group |
| `p ANY (...)` | an `elem_match` clause |

And the shapes that **do not**:

| HQL | why |
|---|---|
| `(a OR b) AND (c OR d)` | two disjunctions: the engine ORs the groups with each other, so it would answer `a OR b OR c OR d` |
| `a OR (b AND c)` | an OR group holds single filters, never a conjunction |
| `a AND NOT (b OR c) AND d` | is fine (one negated group); but `NOT (a OR b) AND NOT (c OR d)` is two negated groups - and the engine **does** have a list of negated groups, each AND'ed in the "does not hold" sense, so it lowers |

**Decision: HQL v1's WHERE is exactly the engine's shape, and the parser
refuses the rest with a positioned error.** The refusal is loud and
specific ("an OR group cannot contain a conjunction - `a OR (b AND c)` is
not supported; the engine answers one disjunction"), because a language
that silently re-associates a boolean expression is worse than one that
says no.

**The follow-up (a generic engine improvement, its own issue):** the
filter layer grows a **boolean expression tree** (`Filter::Expr`), which
the matcher, the planner, the index paths and the plan-cache key all have
to learn. That is a *generic* capability (usable from Rust and FFI, not
HQL-shaped), and it is the unlock for the SQL-shaped WHERE clauses. Until
it lands, HQL's grammar mirrors the engine.

### 7.1 The operators HQL exposes

The operator set is the engine's (§406's inventory, now complete):

| HQL | the engine's operator |
|---|---|
| `=`, `==` | `Eq` |
| `!=`, `<>` | `Ne` |
| `>`, `>=`, `<`, `<=` | `Gt`, `Gte`, `Lt`, `Lte` |
| `IN (...)`, `NOT IN (...)` | `In`, `NotIn` |
| `BETWEEN a AND b` | `Between` (or `Gte`+`Lte`) |
| `LIKE '...'` | `Like` (the whole value matches; `%`, `_`, `\` - the engine's dialect) |
| `EXISTS`, `IS NULL`, `IS NOT NULL` | `Exists`, `IsNull`, `IsNotNull` |
| `p ANY (f = v, ...)` | `elem_match` |
| `p ANY OF (v, ...)` | `ArrayContainsAny` |
| `p ALL OF (v, ...)` | `ArrayContainsAll` (#612) |
| `p ALL WHERE <op> <value>` | `ArrayAll` (#612) - the element predicate. The engine compares the **element itself** (the predicate rides as `{"op":..., "value":...}`), so the spelling carries **no** element-relative path |

The string operators the engine has but the grammar above does not spell
out: `CONTAINS`, `STARTS WITH`, `ENDS WITH` (`Contains`, `StartsWith`,
`EndsWith`, #507). **Decision: HQL spells them** (`p CONTAINS 'x'`,
`p STARTS WITH 'x'`, `p ENDS WITH 'x'`) - they are the engine's operators
and the language that does not expose them is the poorer one.

---

## 8. The commands and their lowering

| HQL | the engine's call |
|---|---|
| `SELECT * FROM c [WHERE ...] [ORDER BY ...] [LIMIT ...] [OFFSET ...] [CURSOR ...]` | `Hako::query(Query)` |
| `SELECT a, b FROM c ...` | `Hako::query_projected(Query, &["a","b"])` + HQL's evaluator |
| `SELECT DISTINCT a FROM c ...` | `Hako::query_projected(Query, &["a"])` - the query carries the **distinct keys** (`Query::distinct`, #675): the engine's de-dup, so the HQL row and the engine's own query answer the same rows |
| `SELECT * FROM c/id` | `Hako::get(c, id)` (the point read) |
| `SELECT a, b FROM c/id` | the projected point read: `Hako::get_projected(c, id, &["a","b"])` + HQL's evaluator - the engine decodes only the wanted fields (the pushdown, Phase 4) |
| `SELECT ... FROM c/p/s` | `Hako::query(Query)` over the collection named `c/p/s` - the **nested collection path** (the full path, the name the nested API builds) |
| `SELECT COUNT(*), SUM(x) FROM c [WHERE ...]` | `Hako::execute_aggregation(Query)` |
| `SELECT dept, COUNT(*) FROM c GROUP BY dept` | `Hako::execute_grouped_aggregation(Query)` |
| `JOIN a b ON a.f = b.g` | `Hako::join(Query, Join)` - the engine's **keyed** join |
| `INSERT INTO c ID 'u1' VALUES {...}` | `Hako::write_batch` (the engine's insert **always** takes the document id - there is no id generation in the engine), so the language takes it explicitly; the id may be a parameter (`ID $id`) |
| `INSERT INTO c VALUES {ID: 'u1', ...}, {...}` | `Hako::write_batch` - **one** batch for the rows (the reserved `ID` member is the key, not a stored field) |
| `UPSERT INTO c ID 'u1' CONFLICT email VALUES {...}` | `Hako::upsert(c, "email", "u1", fields)` - the engine's **upsert by conflict target** (#689) |
| `UPSERT INTO c CONFLICT email VALUES {ID: 'u1', ...}, {...}` | `Hako::upsert_batch(c, "email", rows)` - **one** conflict resolution, **one** batch (#690) |
| `UPDATE c SET a = 1 WHERE ...` | `Hako::patch_where(Query, updates)` |
| `DELETE FROM c WHERE ...` | `Hako::delete_where(Query)` |
| `BATCH; ...; END;` | `Hako::write_batch` - the block's statements' mutations in **one** batch (inside a transaction: the transaction's buffered mutations, #691) |
| `BEGIN` / `COMMIT` / `ROLLBACK` | `Hako::begin_serializable_transaction()` + `tx.commit(&db)` (§9) |
| `TRAVERSE FROM c/id [EDGE f] [VIA edges] [DEPTH n] [DIR outgoing\|incoming\|both] [WHERE ...] [ORDER BY ...] [LIMIT n]` | the traverse scan: the engine's own traverse filter (the one `QueryBuilder::where_traverse` builds) - the query path, so the WHERE/ORDER/LIMIT ride the engine's machinery |
| `MATCH c/id [VIA edges] [DEPTH n] [LIMIT k]` | `Hako::find_paths(...)` (the node walk) |
| `NEAR c FIELD f VECTOR [...] LIMIT k` | `Hako::find_near_scored(...)` (the exact rescore) |
| `HYBRID c TEXT f 'q' VECTOR g VECTOR [...] LIMIT k` | `Hako::hybrid_search_filtered(...)` (the RRF fusion) |

**Every lowering is the existing API.** The planner, the index selection,
the residual filters, the cursor windows and the projection pushdown are
the engine's - HQL only builds the `Query`.

**One lowering was blocked on an open bug.** `UPDATE`/`DELETE` lower to
`Hako::patch_where` / `Hako::delete_where`, and those **silently affected 0
documents** for an `Eq`/`In` filter on an **unindexed** field (#584). The
bug shipped on its own PR (with its own measurement) before Phase 6, so
the lowering is unblocked: the mutation commands answer what the engine's
own `patch_where`/`delete_where` answer.

**The point read's refusals (Phase 4).** A point read answers **one**
document by id, so it cannot carry a `WHERE`, an `ORDER BY` or a cursor:
the filtered path is the query path (`FROM users`), and the engine has no
id-filtered query to lower to. The `WHERE`'s boolean shape over a single
document is the follow-up engine issue below (the boolean expression
tree), not a phase special. The `LIMIT`/`OFFSET` apply to the one row.

**The `DISTINCT`'s rules (Phase 8).** `SELECT DISTINCT <fields>` keeps **one
row per distinct value of the selected fields** (the SQL rule: `DISTINCT`
applies to the projected row). The de-dup is the **engine's** capability
(`Query::distinct`, #675): the first occurrence's values survive, in the
engine's own row order, and the `LIMIT`/`OFFSET` count the **distinct** rows
(the engine cuts the page after the de-dup). The language adds nothing: it
names the keys (the selected fields) and inherits the engine's rules. So
`SELECT DISTINCT *`, a `DISTINCT` over an expression and a `DISTINCT` with
an aggregate are **refused** with a plan error - the engine's keys are
fields, and the aggregate answers a value, not a row set. The keyword is the
flag only when a projection follows it (`SELECT distinct FROM c` reads the
field `distinct` - the same rule the aggregate names follow).

**The graph and vector commands' rules (Phase 5).** The four commands
need **no new engine capability** - each one is an existing call:

* the **`TRAVERSE`** is the traverse **scan** (the query path), so the
  `WHERE`, the `ORDER BY` and the `LIMIT` ride the engine's own
  machinery. The anchor's depth cap is the query path's (32); the
  `MATCH`'s is the walk's (256);
* the **`MATCH`** walks from the anchor and answers the **reachable set**
  - the arrow form (`MATCH a -- e --> b`) is dropped, because the
  engine's filters are field-based and the document id is not a field.
  The path rides in the row;
* the **`NEAR`/`HYBRID` need a `LIMIT`** - the engine's `k` rides it and
  the language does not guess a `k`. The `MATCH`'s limit defaults to the
  engine's 100 and the `TRAVERSE`'s to the query's default;
* the **vector query is a constant** - a list of numbers or a parameter.
  A field reference there is a plan error (the same rule the filter
  values follow), a non-numeric member is a parse error, and a dimension
  mismatch is the engine's hard error (a runtime error, never a silent
  truncation);
* the **`TRAVERSE`'s `WHERE` is one conjunction** - the traverse scan
  applies the negated groups and the elemMatch clauses (the engine's fix,
  #641 - a wrong-result fix that shipped on its own PR), but the planner
  refuses the traverse plan for an OR group. HQL **refuses** that shape
  with a plan error rather than answer the wrong rows;
* an **unindexed** vector field answers **no rows** (the engine's
  fail-closed behaviour). An incoming `TRAVERSE` without the reverse state
  answers **no rows** too (the query path's fail-closed rule), while the
  `MATCH`'s walk is **loud** there (the engine's runtime error).

**The `ORDER BY` + `GROUP BY` shape:** the grouped aggregation answers
from the index's posting lists when the group field is indexed (the
engine's stage 1), and the groups come back ordered by the group key
unless the query carries an ORDER BY on the same field; the LIMIT/OFFSET
apply to the **groups**. HQL inherits that and documents it.

**The aggregate commands' rules (Phase 8).** The two commands are the
engine's two calls, and the language adds only the **refusals** the
engine's shapes need:

* the aggregate set is **closed** (`COUNT`, `SUM`, `AVG`, `MIN`, `MAX`) -
  a name outside it is a field, not an aggregate, and `COUNT(*)` is the
  **row** count (the engine has no non-null count);
* the **aggregate-only** command answers one row, so it cannot carry an
  `ORDER BY`, a `LIMIT`/`OFFSET` or a cursor: the engine's flat
  aggregation ignores them, and a query carrying them would answer
  something else than it says;
* the **grouped** command's plain columns are the **group keys** - a
  column that is not a `GROUP BY` field, a `GROUP BY` with no aggregate
  and a plain column with no `GROUP BY` are all refused (a dropped
  grouping would answer the documents, not the groups);
* the aggregate's field is a **top-level** field in the aggregate-only
  command: the engine's flat aggregation reads the top-level fields only,
  so a nested field would answer `0` - the wrong answer, not an error
  (#681). The grouped path reads the nested field (its `get_path`), so
  the grouped command accepts it;
* the aggregate command carries **no projection**: the engine reads the
  fields itself, and a projection would cut the fields the aggregate
  needs.

**The `HAVING` (Phase 8).** The engine has **no** "filter over the groups"
call: the grouped aggregation answers the groups and the filter layer works
over **documents**. So the `HAVING` is a **language** surface, like the
aggregate commands themselves:

* the clause runs **after** the grouping and **before** the
  `ORDER BY`/`LIMIT`/`OFFSET` (SQL's order). The engine's grouped call
  applies its own `LIMIT`/`OFFSET` to the groups, so with a `HAVING` the
  limit/offset stay **out** of the engine's query and the language applies
  them after the filter - otherwise the engine would cut the groups before
  the filter ran;
* the clause names the **output columns** (the group key columns - named by
  their last segment - and the aggregate columns - the engine's key or the
  `AS` alias). A name outside them is refused: the filter would read a
  column no row carries;
* the comparisons are the **engine's** (`compare_values`), and the values
  on the right are **constants** (the engine's filter values are
  constants);
* the truth is **three-valued** (SQL's): a predicate over a column the row
  does not carry is **UNKNOWN**, and a group satisfies the clause only when
  the predicate is **true** (`NOT UNKNOWN` is UNKNOWN);
* the **refusals**: a `HAVING` without a `GROUP BY` (the aggregate-only
  command answers one row - there are no groups to filter), an element
  shape (the document matcher's shapes - a group's row carries no arrays),
  and a cursor (the cursor's window would run over the **unfiltered**
  groups, and SQL's runs after the filter).

**The `JOIN` command (Phase 8).** A join's result is a **joined row**, not
a document, so the join is a **separate** command - not a `FROM` clause
(§17). The engine's keyed join (`Hako::join`) is the call:

* the grammar: `JOIN <outer> <inner> ON <outer field> = <inner field>` -
  the inner field may be `_id`, the inner document's id (the reserved
  namespace). The `WHERE` filters the **outer** rows, the `ORDER BY` is the
  outer query's order, and the `LIMIT`/`OFFSET` cut the **joined** rows
  (the engine's rule);
* the **row**: the id is the **outer** document's id and the fields are the
  outer document's fields + the inner document's fields, which ride in the
  **reserved namespace** (`_inner_id`, `_inner_<field>`) - the two sides
  never collide (the engine's `JoinRow` keeps them apart too);
* the **refusals**: a point-read side (a join side is a collection), a
  dotted key (the engine reads the outer row's key - and re-checks the
  inner row's key - with a **top-level** fetch, so a dotted path would
  never match) and an unindexed inner field (the engine refuses it: the
  join would be a cross product);
* **not yet**: a projection (the join takes the whole outer document), the
  hash join and the reference join (the command reaches the **keyed** join
  only).

**The `UPSERT` command (Phase 8).** The engine's **upsert by conflict
target** (#689) is the call - the conflict lookup, the put and the patch
are the engine's:

* the **conflict target** is one **top-level** field, and its value is the
  field's value in the written document (SQL's `ON CONFLICT (col)` names a
  column of the inserted row too), so the field must be in `VALUES`;
* the **lookup** is the engine's query on that field - the engine picks the
  index when the field has one;
* **one match** -> the written fields are **merged** into the matched
  document (the engine's patch - the fields the statement does not name
  survive) and the **matched** document's id is kept (the id in the
  statement names the **inserted** document);
* **no match** -> the document is **inserted** under the given id, and an
  id that is already taken while the conflict target does not match is
  **refused** - the insert would otherwise **replace** that document (a
  silent overwrite);
* **more than one match** -> **refused**: the collection has no unique
  index on the field, so the conflict target does not identify a document.
  The engine's uniqueness guarantee is its **one-field composite unique
  index** (#640/#642): the write path's admission gate refuses a write that
  claims a tuple another document owns, and a same-document re-claim (the
  update branch) is a no-op;
* the **row**: the affected document's id, the written fields and
  `upserted` (`inserted` or `updated`);
* the **refusals**: a dotted conflict target (the engine's filter reads
  the top-level fields), a conflict target that is not in `VALUES`, a
  non-string id, more than one match and a taken id;
* inside a transaction the **conflict lookup is a read**: it sees the
  committed state, not the transaction's own buffered writes (the engine's
  transaction has no overlay - §9).

**The write batch (Phase 9).** The engine's batch write is generic
(`Hako::write_batch` - atomic, the caller's order, the last operation for
an id wins), so the language reaches it in **two** shapes - and it needs
**no new engine capability** beyond the three the phase's engine issues
shipped (#689 the upsert, #690 the batch upsert, #691 the batch that
joins a transaction):

* the **inline multi-row form** (`INSERT INTO c VALUES {ID: 'u1', ...},
  {...}`) is the SQL style's `VALUES (...), (...)`: one **object** per row,
  and the reserved **`ID`** member is the document's **key**, not a stored
  field. The rows go in **one** engine call - one `write_batch` for the
  insert, one conflict resolution + one batch for the upsert. The
  single-row spelling keeps its form (`INSERT INTO c ID 'u1' VALUES
  {...}`);
* the **block** (`BATCH; <statement>; ...; END;`) is the NoSQL style's
  write batch: the statements contribute their mutations to **one** engine
  batch. The **atomicity** is the engine's (every row lands or none
  does), the **ordering** is the statements' order, and the **reads
  inside the block see the committed state** - the query-shaped
  statements resolve their query before the batch is applied, and the
  `UPSERT`'s conflict resolution is a read against the committed state, so
  its branch (put or patch) is resolved there. The language says so, it
  does not pretend: a block's own writes are **not** visible to the
  block's own reads;
* the **refusals**: a transaction command inside a block (the transaction
  and the block are two batch shapes, not nested), a nested block, and a
  read inside a block (it would not see the block's own writes);
* a **block inside a transaction** is the transaction's buffered
  mutations (`tx.write_batch`, #691): the commit applies them as one
  batch, with the transaction's read-set and the engine's conflict
  detection;
* the **upsert's rule stays in one place**: the plain path delegates to
  the engine's own upsert (`Hako::upsert` / `Hako::upsert_batch`), and the
  transaction and the block paths use the engine's **resolution** (the
  same rule, the mutations without the write) - so the language keeps no
  second copy of the conflict rule.

---

## 9. The transactions

#501 §2.5: a session holds the transaction state between the statements;
the reads feed the read-set, the writes are buffered; `COMMIT` applies
them with the engine's conflict detection; `ROLLBACK` drops them.

**Decision: the statement-list form, over the engine's
`SerializableTransaction`, with no automatic retry.**

* `BEGIN` -> `Hako::begin_serializable_transaction()` - the transaction
  holds `reads: HashMap<..>` (the read-set) and `mutations: Vec<..>` (the
  buffered writes);
* the reads inside the transaction go through the transaction's read APIs
  (the read-set), the writes are buffered as mutations;
* `COMMIT` -> `tx.commit(&db)` - the **same** conflict detection, the
  same validation, the same error classes;
* `ROLLBACK` -> the transaction is dropped (the mutations never reach the
  engine);
* a `COMMIT` without a `BEGIN`, or a statement outside a transaction that
  needs one, is a **plan error**.

**The session form.** The Rust API has **two** shapes: the **script** form
(`Hako::hql(script, params)` - one call, the whole script, the transaction
inside it) and the **session** form (`Hako::hql_session()` ->
`HqlSession::execute(script, params)` - the session holds the transaction
across the calls, so a `BEGIN` in one call and a `COMMIT` in the next are
one transaction). The session is what the FFI's `hk_hql_begin` wraps
(Phase 7).

**What the read-set covers (and what it does not).** The read-set is the
engine's - a **per-document** map:

* the **point read** inside a transaction goes through `tx.get`, so it
  registers the document's version (a concurrent write conflicts at the
  `COMMIT`);
* the **mutation targets** register too - `tx.patch` reads the version of
  each document it patches, and the `COMMIT` validates the whole map (the
  engine's own conflict detection, the engine's own error class);
* a **collection scan** (`SELECT ... FROM c`) does **not** register its
  documents: the engine has no scan read-set, and registering every
  scanned document would decode the whole collection twice. HQL inherits
  that (the same as the engine's own transactions);
* the transaction's reads do **not** see the transaction's **own** buffered
  writes: the engine's transaction buffers the mutations and the reads go
  to the committed state (there is no overlay). An `INSERT` followed by a
  `SELECT` of the same document inside one transaction answers the
  **committed** state - the document lands at the `COMMIT`.

**Why no automatic retry:** the engine's retry model is **closure-based**
(`Hako::transaction(policy, closure)` re-runs the closure on a conflict).
A statement list is replayable in principle (the parsed statements are
kept), but re-running it means re-executing the *reads* and the *writes*
- and HQL's writes include side effects the engine cannot roll back
(e.g. a generated id). **Decision: HQL v1 surfaces the conflict error and
lets the caller retry the whole script** - the caller knows whether the
script is idempotent. The engine's guarantees are unchanged: the same
conflict detection, the same validation, the same error classes.

**The FFI/JS surface:** a transaction is a **session**, not a statement.
The FFI's HQL entry points therefore take a **session handle** (or the
caller runs a whole script in one call, which is one implicit
transaction). The JS SDK gets the same two shapes.

---

## 10. The result shape

**The Rust shape:**

```rust
pub struct HqlRow {
    pub id: String,                    // the document id ("" for an aggregate-only row)
    pub fields: Vec<(String, Value)>,  // the output columns, in the SELECT's order
}
```

* a `SELECT` row: the id + the projected columns;
* an **aggregate-only** row (`SELECT COUNT(*) FROM c` - **Phase 8**): the
  id is empty and the fields are the aggregates (`count`, `sum_x`, ...) -
  the engine's `execute_aggregation` returns a `HashMap<String, f64>`, so
  HQL's aggregate-only row is one row with the map's entries (in the
  `SELECT`'s order - the map's own order is not the answer's order);
* a **grouped** row (`GROUP BY` - **Phase 8**): the id is empty, the
  fields are the group key columns + the aggregate columns (the engine's
  `GroupRow`). A `HAVING` filters those rows - it does not change their
  shape;
* a **joined** row (`JOIN` - **Phase 8**): the id is the **outer**
  document's id and the fields are the outer document's fields + the inner
  document's fields in the reserved namespace (`_inner_id`,
  `_inner_<field>`) - the two sides never collide.

**The mutation rows (Phase 6).** The mutation commands answer **one row**
each - the write's own result, not the documents it touched:

| command | the id | the columns |
|---|---|---|
| `INSERT` | the document's id | the inserted fields (the `VALUES`' members) |
| `UPSERT` | the affected document's id | the written fields + `upserted` (`inserted` or `updated`) |
| `UPDATE` | empty | `updated` - an `Int`, the number of the patched documents |
| `DELETE` | empty | `deleted` - an `Int`, the number of the deleted documents |
| `BEGIN`/`COMMIT`/`ROLLBACK` | - | **no row** (the transaction commands answer nothing) |

The count is the engine's own: `patch_where`/`delete_where` return the
number of the documents they touched, and HQL carries it in the row (the
aggregate-only row's shape). A mutation that matched nothing answers
`updated = 0` / `deleted = 0` - **not** an empty result.

**The reserved columns (Phase 5).** The graph and vector commands carry
their metadata in the row, next to the document's fields:

| column | command | the value |
|---|---|---|
| `_depth` | `MATCH` | the hop count (an `Int`) |
| `_path` | `MATCH` | the path's `collection/id` strings (an `Array`) |
| `_score` | `NEAR`, `HYBRID` | the engine's score (a `Float`) - the `NEAR`'s is the **distance** (lower is closer), the `HYBRID`'s is the **RRF score** (higher is better) |

The `TRAVERSE` carries neither: the traverse scan is the query path, and
the engine's scan answers the documents, not the walk's metadata.

The columns are in the **`SELECT`'s order** (the engine's projected row
carries them in the document's order - the two are compared by name). A
field the document does not carry is **absent** from the row, not `NULL`:
the row keeps the engine's projected shape, and the difference between
"the document has no such field" and "the field is null" stays visible
(the engine's `IS NULL` does not match an absent field).

**An expression inherits the rule:** an expression that reads a field the
row does not carry is **absent** too - the column is absent from that
row, not `NULL` and not an error. A stored `NULL` is a value: the
arithmetic over it is a runtime error, never a silent `NULL` (§12.4).

**The FFI/JS shape:** one JSON object per row -
`{"_id":"u1","name":"alice","doubleScore":60}` - and for an aggregate-only
or grouped result, one object per group/row without an `_id` key. The FFI
returns the same JSON string shape as `hk_query_execute` (a `char*` the
caller frees), so the SDKs have one row decoder.

**The key rides under `_id`, not under `id`.** The Rust shape keeps the
document's key (`HqlRow.id`) **apart** from the columns, so a document's
own `id` field is just another column there. The flat JSON has **one**
`id` slot - and a document's own `id` field is common. Under `id` one of
the two would be lost (a duplicate key is not a JSON contract); under
`_id` - HQL's **reserved, underscore-prefixed** namespace, next to
`_depth`/`_path`/`_score` - they never collide. The rule is the same one
the reserved columns follow: an underscore-prefixed name is the
language's, not the document's.

---

## 11. The parameters

`$name` / `$1` in any expression or literal position. The values come
from the caller as a JSON object (by name) or array (by position).

**The parameters are values, not text:** the parameter's JSON value is
converted with the engine's `Value::from_json` rules (a JSON number ->
`Int` if it is integral, else `Float`; a JSON string -> `String`; `null`
-> `Null`; an object -> `Map`; an array -> `Array`).

**A missing parameter is an error** (not `NULL`): "parameter `$min` was
not bound". A null *value* is bound as `Value::Null` - the two are
different, and the difference matters at the comparison (§12).

**The plan cache:** the bound values become the `Filter.value`s, which are
part of the plan-cache key - so two calls with different parameters get
different plans (correct), and the same call with the same parameters hits
the cache (the usual path).

---

## 12. The type and coercion rules (the data-type study)

#501 §5 asks the data-type question explicitly and says the answer is
required before Phase 2.

### 12.1 The answer: **no system-level type layer**

* a "data type" here is the **runtime type of the stored `Value`** -
  `String`, `Int`, `Float`, `Bool`, `Null`, `Timestamp`, `Binary`,
  `Reference`, `Array`, `Map` - exactly what the engine stores. There is
  **no** declared logical type (no "date", no "text"), no type
  declaration, no schema, and no rejection of a document that carries an
  unexpected type. **The NoSQL flexibility is preserved: nothing about
  the stored data changes.**
* the comparison rules are **the engine's** - HQL does not add a coercion
  table. The engine's cross-type comparison is a **total, deterministic
  order over the type weights** (`Null` < `Bool` < `Int`/`Float` <
  `Timestamp` < `String` < `Binary` < `Reference` < `Array` < `Map` <
  `ServerTimestamp`), and the NULL ordering semantics are now written
  down (#613). HQL inherits that and points at it.

**Why not a type layer:** a declared type would need a schema (which HQL
explicitly is not), and an evaluator-level coercion table would give the
language comparison rules the engine does not have - so a `WHERE` written
in HQL and the same filter written in Rust could answer differently. The
one rule that matters is: **HQL's comparison is the engine's comparison,
byte for byte.**

### 12.2 The literals' types

| the spelling | the `Value` |
|---|---|
| `123` | `Int(123)` |
| `1.5`, `1e3` | `Float` |
| `'x'` | `String` |
| `TRUE` / `FALSE` | `Bool` |
| `NULL` | `Null` |
| a bound parameter | the JSON value's `Value::from_json` mapping |

### 12.3 The date-like case

The pressure: a date-like value stored as a `Timestamp` (an i64 of
microseconds) compared against a textual spelling.

**Decision: v1 has no date type and no `%date%` template.** What it has
instead:

* an explicit conversion **function**: `timestamp('2026-01-01T00:00:00Z')`
  -> `Value::Timestamp(micros)` (the ISO-8601 parse; a malformed string
  is a **runtime error**, not a `Null`);
* so a date comparison is written
  `WHERE created_at >= timestamp('2026-01-01T00:00:00Z')` - the literal
  and the stored value are the **same type**, and the comparison is the
  engine's numeric one. No template, no implicit parsing, no
  "string vs timestamp" trap (which, under the type-weight order, would
  compare as `String > Timestamp` and answer "greater" for every row -
  a silent wrong answer, which is exactly why the conversion is explicit).

The `%date%` template syntax (the gateway-era spelling) is **dropped**:
it was a string template, not a type, and it would have to guess the
field's format.

### 12.4 The arithmetic

`+`, `-`, `*`, `/` over the **numeric** values (`Int`, `Float`). A
non-numeric operand is a **runtime error** (not a coercion, not a
`Null`): "cannot add `String` and `Int`". `Int op Int` stays an `Int`
(except `/`, which is a `Float` - the Rust division's rule). The
arithmetic is HQL's own (the engine has no expression evaluator); it runs
over the projected rows.

---

## 13. The built-in functions

The set is **small, pure and closed** (no user functions, §1):

| function | what it does |
|---|---|
| `lower(s)`, `upper(s)` | the ASCII/Unicode case mapping |
| `length(s)` / `length(a)` | the string's length in characters / the array's length |
| `concat(a, b, ...)` | the string concatenation (the one string operation the engine lacks - it is HQL's, over `String` values only) |
| `abs(n)`, `round(n)`, `floor(n)`, `ceil(n)` | the numeric helpers |
| `timestamp(iso)` | the ISO-8601 -> `Timestamp` conversion (§12.3) |

**No `now()`**: a non-deterministic function would break the plan cache's
key (the same HQL text must mean the same thing), the retry/replay model
and the differential tests. A caller that needs "now" binds it as a
**parameter** (`WHERE created_at < $now`).

Every other function name is a **parse error** ("unknown function
`foo`"), not a runtime error - the function set is closed at parse time.

---

## 14. The error model

Three classes, with the phase that raises them:

| class | raised by | an example |
|---|---|---|
| **parse** | the lexer/parser | "unexpected token `WHERE`", "an expression needs an alias" |
| **plan** | the lowering (the AST -> the engine's calls) | "an OR group cannot contain a conjunction", "the path `users/u1/orders` is not a collection - quote the collection name" |
| **runtime** | the engine (or HQL's evaluator) | the engine's `HakoError` (a conflict, a validation failure), "cannot add `String` and `Int`" |

The Rust shape: `HqlError { Parse { message, position }, Plan { message },
Runtime(HakoError) }` - the position is a byte offset (and a line/column
for the message).

**Through the FFI:** the FFI's existing pattern - a **negative return
code** + `hk_last_error()` carrying the message, with the class in the
message's prefix (`parse:`, `plan:`, `runtime:`). The JS SDK turns that
into an exception with the class on it.

**A runtime error aborts the statement.** In a transaction, the abort
leaves the transaction open (the caller may `ROLLBACK`); outside one, it
aborts the script's remaining statements. HQL v1 does **not** continue
after an error (there is no per-statement error recovery) - that keeps the
semantics obvious.

---

## 15. The FFI and SDK surfaces

**The FFI** (Phase 7 ships it; Phase 1 decides the shape):

```
hk_hql_execute(engine, hql, params_json) -> char*   // the JSON rows
hk_hql_begin(engine) -> HK_HqlSession*
hk_hql_execute_in(session, hql, params_json) -> char*
hk_hql_commit(session) -> int
hk_hql_rollback(session) -> int
hk_hql_free(session)
hk_hql_error_kind() -> int                          // 0 none, 1 parse, 2 plan, 3 runtime
```

The JSON row shape is the one in §10, so the SDKs have one decoder. The
parameters are a JSON object (or array).

**The error class is a code, not a string.** §14 puts the class in the
message's prefix (`parse:`, `plan:`, `runtime:`) for the humans; the SDKs
need it **typed**, and an SDK that parses the prefix is string-matching an
error message. So the HQL surface carries its own classification
(`hk_hql_error_kind`: 1 = parse, 2 = plan, 3 = runtime) next to the
message - separate from the engine's `hk_error_last_kind`, which carries
the **engine** classification (e.g. the retryable conflict of a failed
commit).

**The JS SDK** (hakojs): `hql(query, params?)` -> the rows; and a session
for the transaction form. The SDK maps in the SDK language, as with every
other lane.

**The header moves in Phase 7** (the new symbols), not before - a phase
that adds no FFI symbol keeps the header byte-identical.

---

## 16. The phases

| phase | what it ships | what it needs first |
|---|---|---|
| **1** | this study | - (done) |
| **2** | the core commands: `SELECT` (the filter, the projection, the alias, the order, the limit/offset, the cursor) over the generic API | this study |
| **3** | the expression layer: the arithmetic (`+`, `-`, `*`, `/`), the closed function set (§13) and the `timestamp()` conversion - **no type layer** (the study says: no layer) | - |
| **4** | the point read with the projection pushdown: `SELECT ... FROM collection/id` | the pushdown evidence (Phase 2's projection path) |
| **5** | the graph/traverse + the vector commands: `TRAVERSE` (the traverse scan), `MATCH` (the node walk), `NEAR` (the scored KNN), `HYBRID` (the RRF fusion) - the reserved columns `_depth`/`_path`/`_score` | - (done) |
| **6** | the mutation commands + the transactions | Phase 2's differential tests **and #584** (the `patch_where`/`delete_where` bug - a wrong-result fix ships alone) |
| **7** | the FFI + hakojs exposure, the docs | Phase 2-6 |
| **8** | the SQL surface: the aggregate + grouped commands, `HAVING`, the `JOIN` command, `UPSERT`, `DISTINCT` - each item its own issue, its own PR, its own measurement (**the aggregate + grouped commands shipped - #679; the `HAVING` shipped - #683; the `JOIN` command shipped - #685; the `UPSERT` shipped - #687; the `DISTINCT` shipped - #693, on the engine's #675**) | the language-only items need nothing; `DISTINCT`, the subquery and the window functions need their **generic engine issues** first (#675, #676, #677) |
| **9** | the HQL write batch: the block (`BATCH ... END`) and the inline SQL-style multi-row shape, over the insert/update/delete/upsert lanes - **its own phase** (#688) - **shipped** | the engine's upsert, the engine's batch upsert and the batch that joins a transaction - the **generic engine issues** first (#689, #690, #691 - all shipped) |
| **10** | the performance tuning round: the §8.2 queue, worked as one phase (each item its own issue, its own PR, its own measurement) - **the last phase** | the §8.1 capability studies (done) |

**The release cadence:** every phase ships with a **patch bump** after it
(the version lands on `main` through its own PR, then the tag, then the
publish). A phase that adds an FFI symbol moves the header - and says so in
the release notes.

**The follow-up engine issues this study recommends** (each its own issue,
its own PR, its own measurement - and each **generic**, not HQL-shaped):

1. **the boolean expression tree in the filter layer** - the unlock for
   the SQL-shaped `WHERE` (§7). It touches the matcher, the planner, the
   index paths and the plan-cache key, so it is a real engine change with
   a real measurement;
2. **the expression pushdown** - a computed column the engine can decode
   into (only if the demand justifies it; §6);
3. **the storage change of option (B)** - the subcollection naming that
   carries the parent collection (§5.2) - a migration story, its own
   issue, and only if the collision bites;
4. **the multi-collection transaction** - today a transaction is one
   engine; a script that writes two collections is two transactions
   (a real gap, and an explicit non-goal of v1).

---

## 17. What HQL v1 cannot express (the honest list)

* a `WHERE` with two disjunctions, or an OR group holding a conjunction
  (§7) - until the boolean tree lands;
* a date literal or a date arithmetic - there is no date type, only
  `timestamp()` (§12.3);
* a user-defined function, a UDF, a stored procedure;
* a subquery (`WHERE x IN (SELECT ...)`) - the engine has no subquery
  plan;
* a **left** join (the outer rows with no match) - the engine's join is an
  inner join;
* the hash join and the reference join - the `JOIN` command reaches the
  engine's **keyed** join only;
* a write to a subcollection under the parent's name - the model's
  naming (§5);
* `now()` and any other non-deterministic function (§13).

---

## 18. The acceptance criteria for Phase 2 (the differential discipline)

The Phase 2 command must answer **the same rows, in the same order, with
the same values** as the equivalent Rust API call on the same data - the
same rule the map API and the join API follow:

* a **differential test** per statement shape: the HQL script and the
  hand-written Rust `Query` on the same fixture, the rows compared
  (the ids, the order and the values);
* a **plan-parity test**: the HQL script's lowering is the expected
  `Query` (the filters, the projection, the order, the limit/offset) -
  so a lowering change cannot slip through a data-only comparison;
* a **rejection test** per refusal: the parse/plan errors are loud, with
  their position;
* no wrong-result regressions: if a shape exposes one, it gets its own
  issue, its own PR and its own measurement - it does not ride a feature
  PR.

---

## 19. The sources (the engine facts this study rests on)

| the fact | where |
|---|---|
| the `Query` shape (`filters`, `or_groups`, `not_groups`, `elem_match`, `order_by`, `limit`, `offset`, `projection`, `aggregations`, `group_by`, the cursor bounds) | `src/query/query.rs` |
| the boolean evaluation (`AND` the filters, `OR` the groups, no negated group holds, the elemMatch clauses) | `src/query/executor/worker.rs` (`validate_final_match`) |
| the operator set and the comparison rules | `src/query/filter.rs` (+ #613's NULL ordering docs) |
| the type weights (the cross-type order) | `src/document/value.rs` (`type_weight`) |
| the point read, the projected read, the writes, the aggregates, the grouped aggregate, the transactions, the vector and the graph calls | `src/engine/engine.rs` |
| the subcollection naming (`{parent_id}/{subcol}`) | `src/engine/engine.rs` (`put_subdocument`) |
| the dotted field paths | `src/document/hako_doc.rs` (`get_path`) |
| the FFI's error pattern and the JSON row shape | `src/ffi.rs` |
| the operator inventory and the lane/filter/projection gaps | #406, #407 |
| the grouped aggregation's shape and its index-only stage | #408, #426 |
| the NULL ordering semantics | #613 |

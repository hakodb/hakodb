# The HQL reference

HQL is the **command language** over HakoDB's generic NoSQL API. It is not
a second query engine and not a schema layer: every statement lowers to the
engine's existing calls, so the planner, the index selection, the residual
filters, the cursor window and the ordering are the engine's.

The study behind the language (the grammar, the AST, the lowering and the
models) is in [`hql-design.md`](hql-design.md). This file is the **user's
reference**.

- [The quick start](#the-quick-start)
- [The commands](#the-commands)
- [The path model](#the-path-model)
- [The projection](#the-projection)
- [The WHERE](#the-where)
- [The aggregates and the groups](#the-aggregates-and-the-groups)
- [The join](#the-join)
- [The upsert](#the-upsert)
- [The write batch](#the-write-batch)
- [The expressions and the functions](#the-expressions-and-the-functions)
- [The parameters](#the-parameters)
- [The rows](#the-rows)
- [The transactions](#the-transactions)
- [The errors](#the-errors)
- [The FFI and the SDKs](#the-ffi-and-the-sdks)
- [What HQL cannot express](#what-hql-cannot-express)
- [The performance notes](#the-performance-notes)

---

## The quick start

```rust
use hakodb::document::value::Value;
use hakodb::hql::HqlParams;

let rows = db.hql(
    "SELECT name, age FROM users WHERE age >= $min ORDER BY age DESC LIMIT 10",
    &HqlParams::new().with("min", Value::Int(18)),
)?;
assert_eq!(rows[0].id, "u1");
```

The same script from JavaScript (the hakojs SDK):

```ts
const rows = db.hql("SELECT name, age FROM users WHERE age >= $min", { min: 18 });
```

The same script from C:

```c
const char *rows = hk_hql_execute(engine, "SELECT name FROM users", NULL);
/* the rows as a JSON array; free with hk_string_free */
hk_string_free((char *)rows);
```

A runnable tour is in [`hql-examples.md`](hql-examples.md).

---

## The commands

```
SELECT [DISTINCT] [ * | <expr> [AS <name>], ... ] FROM <collection>[/<id>[/<sub>...]]
  [WHERE <boolean>]
  [ORDER BY <field> [ASC|DESC], ...]
  [LIMIT <n>] [OFFSET <n>]
  [CURSOR AT(...)|AFTER(...)|BEFORE(...)|TO(...)]

SELECT <aggregate> [AS <name>], ... FROM <collection> [WHERE <boolean>]
SELECT <group key>, <aggregate> [AS <name>], ... FROM <collection>
  [WHERE <boolean>] [GROUP BY <field> [, ...]] [HAVING <boolean>]
  [ORDER BY <group field> [ASC|DESC]] [LIMIT <n>] [OFFSET <n>]

JOIN <outer collection> <inner collection> ON <outer field> = <inner field>
  [WHERE <boolean>] [ORDER BY <field> [ASC|DESC], ...]
  [LIMIT <n>] [OFFSET <n>]

INSERT INTO <collection> ID <id> VALUES {<field>: <value>, ...}
INSERT INTO <collection> VALUES {ID: <id>, <field>: <value>, ...}, {ID: <id>, ...}, ...
UPSERT INTO <collection> ID <id> CONFLICT <field> VALUES {<field>: <value>, ...}
UPSERT INTO <collection> CONFLICT <field> VALUES {ID: <id>, <field>: <value>, ...}, {ID: <id>, ...}, ...
UPDATE <collection> SET <field> = <value>, ... [WHERE <boolean>]
DELETE FROM <collection> [WHERE <boolean>]
BATCH; <statement>; ...; END;
BEGIN [TRANSACTION] | COMMIT | ROLLBACK

TRAVERSE FROM <collection>/<id> [EDGE <field>] [VIA <edges>] [DEPTH <n>]
  [DIR OUTGOING|INCOMING|BOTH] [WHERE <boolean>] [ORDER BY <field> ...] [LIMIT <n>]
MATCH <collection>/<id> [VIA <edges>] [DEPTH <n>] [LIMIT <k>]
NEAR <collection> FIELD <field> VECTOR [<number>, ...] | $<param> LIMIT <k>
HYBRID <collection> TEXT <field> '<text>' VECTOR <field>
  VECTOR [<number>, ...] | $<param> LIMIT <k>
```

Several statements are separated by `;`. The rows of the script are the
rows of its statements, in order.

| the command | the engine's call |
|---|---|
| `SELECT ... FROM c` | `Hako::query(Query)` |
| `SELECT a, b FROM c` | `Hako::query_projected(Query, &["a","b"])` + HQL's evaluator |
| `SELECT DISTINCT a FROM c` | `Hako::query_projected(Query, &["a"])` - the query carries the distinct keys (the engine's de-dup) |
| `SELECT ... FROM c/id` | the point read (`Hako::get_projected` with the projection) |
| `SELECT ... FROM c/p/s` | `Hako::query(Query)` over the collection named `c/p/s` |
| `SELECT COUNT(*), SUM(x) FROM c` | `Hako::execute_aggregation(Query)` |
| `SELECT dept, COUNT(*) FROM c GROUP BY dept` | `Hako::execute_grouped_aggregation(Query)` |
| `JOIN a b ON a.f = b.g` | `Hako::join(Query, Join)` (the keyed join) |
| `INSERT INTO c ID 'u1' VALUES {...}` | `Hako::write_batch` (the engine's insert - the id is explicit; the id may be a parameter, `ID $id`) |
| `INSERT INTO c VALUES {ID: 'u1', ...}, {...}` | `Hako::write_batch` - **one** batch for the rows |
| `UPSERT INTO c ID 'u1' CONFLICT email VALUES {...}` | `Hako::upsert` (the engine's upsert by conflict target) |
| `UPSERT INTO c CONFLICT email VALUES {ID: 'u1', ...}, {...}` | `Hako::upsert_batch` - **one** conflict resolution, **one** batch |
| `UPDATE c SET a = 1 WHERE ...` | `Hako::patch_where(Query, updates)` |
| `DELETE FROM c WHERE ...` | `Hako::delete_where(Query)` (the soft delete) |
| `BATCH; ...; END;` | `Hako::write_batch` - the block's statements' mutations in **one** batch |
| `BEGIN` / `COMMIT` / `ROLLBACK` | `Hako::begin_serializable_transaction()` + `tx.commit(&db)` |
| `TRAVERSE` | the traverse scan (the query path) |
| `MATCH` | `Hako::find_paths(...)` (the node walk) |
| `NEAR` | `Hako::find_near_scored(...)` (the exact rescore) |
| `HYBRID` | `Hako::hybrid_search_filtered(...)` (the RRF fusion) |

---

## The path model

| the path | what it is |
|---|---|
| `users` | the collection `users` |
| `users/u1` | the **point read** of the document `u1` |
| `users/u1/orders` | the **nested collection** path - the full path `{parent}/{doc_id}/{subcollection}` |
| `"u1/orders"` (quoted) | the collection named **literally** `u1/orders` (the legacy derived name) |

The path model is **option (A)**: the storage model stays as it is, and
the language composes the name. The legacy derivation
(`put_subdocument` ignores the parent collection, so `users/u1/orders` and
`carts/u1/orders` are the same collection) is **pinned and documented** -
the Rust helper `Hako::nested_collection` builds the canonical full path.

A **field path** is the engine's dotted path (`profile.city`).

---

## The projection

* `SELECT *` - every field of the document, in the document's order.
* `SELECT name, age` - the named fields (the engine decodes **only** those
  fields - the projection pushdown).
* `SELECT score * 2 AS doubleScore` - an expression over the projected
  rows. **An expression needs an alias** - a bare expression is a parse
  error.

The output names: a plain field reference is named by its **last segment**
(`profile.city` -> the column `city`); an expression is named by its
alias. The columns are in the `SELECT`'s order.

**A field the document does not carry is absent from the row** - not
`NULL`. The difference between "the document has no such field" and "the
field is null" stays visible.

---

## The DISTINCT

`SELECT DISTINCT <fields> FROM <collection>` keeps **one row per distinct
value** of the selected fields - the SQL rule: `DISTINCT` applies to the
projected row.

```sql
SELECT DISTINCT dept FROM users;          -- one row per department
SELECT DISTINCT dept, name FROM users;    -- one row per (dept, name) pair
```

* the **first occurrence** wins - its values are the row's values, in the
  engine's own row order (the de-dup never reorders what survives);
* the **`LIMIT`/`OFFSET` count the distinct rows** - the page is cut after
  the de-dup;
* the **`ORDER BY` ranks the distinct rows** (the engine's rule);
* a **missing field is one group of its own** (the SQL rule);
* the **keys are the selected fields**: `SELECT DISTINCT *` and a `DISTINCT`
  over an expression are **refused** with a plan error, and so is a
  `DISTINCT` with an aggregate;
* the keyword is the flag only when a projection follows it: `SELECT
  distinct FROM users` reads the **field** `distinct` (the same rule the
  aggregate names follow).

The de-dup is the **engine's** capability (`Query::distinct`, #675): the
command only names the keys, so the HQL row and the engine's own query
answer the same rows.

---

## The WHERE

The `WHERE` is **exactly the engine's boolean shape**:

```
AND( every plain filter holds )
AND( at least one OR-group holds - the groups are OR'ed with each other )
AND( no negated group holds )
AND( every elemMatch clause holds )
```

The operators: `=`, `==`, `!=`, `<>`, `>`, `>=`, `<`, `<=`, `IN (...)`,
`NOT IN (...)`, `BETWEEN a AND b`, `LIKE '...'`, `EXISTS`, `IS NULL`,
`IS NOT NULL`, `CONTAINS`, `STARTS WITH`, `ENDS WITH`, `p ANY (...)`
(the elemMatch), `p ANY OF (...)`, `p ALL OF (...)` and
`p ALL WHERE <op> <value>`.

**The refusals (loud, never a silent wrong answer):**

| the shape | why |
|---|---|
| `(a OR b) AND (c OR d)` | two disjunctions: the engine ORs the groups with each other, so it would answer `a OR b OR c OR d` |
| `a OR (b AND c)` | an OR group holds single filters, never a conjunction |

A filter's value is a **constant** - a literal, a parameter, or an
expression over the constants. A field reference in a value position is a
plan error.

---

## The aggregates and the groups

Two commands, two engine calls:

```
SELECT COUNT(*), SUM(x), AVG(x), MIN(x), MAX(x) FROM <collection> [WHERE ...]
SELECT <group key>, <aggregate>, ... FROM <collection> [WHERE ...] GROUP BY <field> [, ...]
  [HAVING <boolean>]
```

The aggregate set is **closed**: `COUNT`, `SUM`, `AVG`, `MIN`, `MAX` - a
name outside it is a field, not an aggregate (`SELECT count FROM c` reads
the field `count`).

| the aggregate | the engine's op | the output column |
|---|---|---|
| `COUNT(*)` | the row count | `count` |
| `SUM(x)` | the sum of the numeric `x` | `sum_x` |
| `AVG(x)` | the average of the numeric `x` | `avg_x` |
| `MIN(x)` | the smallest numeric `x` | `min_x` |
| `MAX(x)` | the largest numeric `x` | `max_x` |

`AS` renames the column (`SELECT COUNT(*) AS n` -> the column `n`). The
values are the engine's `f64`s, so every aggregate column is a **Float**
(`count` is `4.0`, not `4`).

**The aggregate-only command answers one row** - the id is empty and the
fields are the aggregates, in the `SELECT`'s order. It cannot carry an
`ORDER BY`, a `LIMIT`/`OFFSET` or a cursor: the engine's flat aggregation
answers one row and ignores them, so a query carrying them would answer
something else than it says. They are **plan errors**.

**The grouped command answers one row per group** - the id is empty and the
fields are the **group key columns** + the **aggregate columns**. The group
keys come first (in the `GROUP BY`'s order), the aggregates after them (in
the `SELECT`'s order). The groups come back ordered by the group key
(ascending); an `ORDER BY` names one of the group fields (the engine's
rule), and the `LIMIT`/`OFFSET` apply to the **groups**.

### The `HAVING` - the filter over the groups

The `HAVING` filters the **groups**, not the documents - it runs **after**
the grouping (SQL's order):

```
SELECT dept, COUNT(*) FROM users GROUP BY dept HAVING count > 1
```

It names the **output columns** - the group key columns (named by their
last segment) and the aggregate columns (the engine's key or the `AS`
alias):

```
HAVING count > 1          -- the aggregate column
HAVING dept = 'eng'       -- the group key column
HAVING n > 1              -- the aliased aggregate column
```

The comparisons are the **engine's** (`compare_values`), so a `HAVING` and
the same filter written in Rust answer the same groups. The values on the
right are constants (a literal, a parameter, an expression over the
constants) - a field reference there is a plan error.

The clause runs **before** the `ORDER BY`/`LIMIT`/`OFFSET` (SQL's order):
the groups are filtered first, then the limit/offset cut what is left.

The truth is **three-valued** (SQL's): a predicate over a column the row
does not carry is **UNKNOWN**, and a group satisfies the `HAVING` only when
the predicate is **true** - `NOT UNKNOWN` is UNKNOWN, so such a group is
dropped, not kept.

**The refusals (loud, never a silent wrong answer):**

| the shape | why |
|---|---|
| `COUNT(x)` | the engine's count is the **row** count - the non-null count is not a shape it has |
| a plain column with no `GROUP BY` | the aggregate-only command answers one row - use `GROUP BY` |
| a plain column that is not a `GROUP BY` field | the groups are the fields |
| a `GROUP BY` with no aggregate | the grouping would be dropped, and the rows would be the documents |
| a nested aggregate field (`SUM(profile.score)`) in the aggregate-only command | the engine's flat aggregation reads a **top-level** field only - a nested field would answer `0`, the wrong answer (#681) (the grouped command reads it) |
| a `HAVING` without a `GROUP BY` | the aggregate-only command answers one row, and there are no groups to filter |
| a `HAVING` over an element shape (`p ANY (...)`, `p ALL OF (...)`) | those are the document matcher's shapes - a group's row carries no arrays |
| a `HAVING` over a column no row carries | the filter would read nothing - the clause names the output columns |
| a cursor with a `HAVING` | the cursor's window would run over the **unfiltered** groups |

**The clause names the output columns, not the aggregate calls:** `HAVING
count > 1` is the HQL spelling; `HAVING COUNT(*) > 1` is a parse error.

---

## The join

A join is a **separate command** - not a `FROM` clause - because a join's
result is a **joined row**, not a document:

```
JOIN <outer collection> <inner collection> ON <outer field> = <inner field>
```

The outer rows are scanned; the inner side is looked up by the key the
outer row carries:

| the `ON` clause | the inner side |
|---|---|
| `ON <outer field> = _id` | the inner document's **id** (the reserved namespace) |
| `ON <outer field> = <inner field>` | an **indexed** inner field (the engine refuses an unindexed one - it would be a cross product) |

The rules are the engine's:

* it is an **inner join** - only the matched pairs come back (an outer row
  with no match contributes no row);
* the `WHERE` filters the **outer** rows (the filter layer works over
  documents, never over a joined row);
* the `ORDER BY` is the outer query's order (the inner rows of one outer
  row follow the index's posting-list order);
* the `LIMIT`/`OFFSET` cut the **joined** rows, not the outer ones;
* the key is **byte-exact**: a stored `Int` and a `"7"` string do not match,
  and the by-id shape needs a **string** (the inner document's id).

**The row:** the id is the **outer** document's id, and the fields are the
outer document's fields + the inner document's fields, which ride in the
**reserved namespace** (`_inner_id`, `_inner_<field>`) - the two sides never
collide.

**The refusals (loud, never a silent wrong answer):**

| the shape | why |
|---|---|
| a point-read side (`JOIN a b/id ON ...`) | a join side is a collection, not one document |
| a dotted key (`ON profile.author = _id`) | the engine reads the outer row's key with a **top-level** fetch - a dotted path would never match |
| an unindexed inner field | the engine refuses it (the join would be a cross product) |

**Not in the command yet:** a projection (the join takes the whole outer
document), the hash join (an unindexed inner field) and the reference join
(the outer field holds a `Reference`).

---

## The upsert

The `UPSERT` inserts the document, or updates the document that already
holds the **conflict target**'s value:

```
UPSERT INTO <collection> ID <id> CONFLICT <field> VALUES {<field>: <value>, ...}
```

```sql
UPSERT INTO users ID 'u1' CONFLICT email VALUES {email: 'a@b', name: 'alice'}
```

* the **conflict target** is one **top-level** field, and its value is the
  field's value in the written document - so the field must be in `VALUES`;
* the **lookup** is the engine's own query on that field (the engine picks
  the index when the field has one);
* **one match** -> the written fields are **merged** into the matched
  document (the engine's patch - the fields the statement does not name
  survive), and the **matched** document's id is kept;
* **no match** -> the document is **inserted** under the given id (the
  engine's put). The id must be free: an id that is already taken while the
  conflict target does not match is **refused**, never overwritten;
* **more than one match** -> **refused**: the collection has no unique
  index on the field, so the conflict target does not identify a document.

The engine's uniqueness guarantee is its **one-field composite unique
index**: the write path's admission gate refuses a write that claims a
tuple another document owns, and a same-document re-claim (the update
branch) is a no-op.

**The row:** the id is the affected document's id, the fields are the
written fields + `upserted` (`inserted` or `updated`).

**The refusals (loud, never a silent wrong answer):**

| the shape | why |
|---|---|
| a dotted conflict target (`CONFLICT profile.email`) | the engine's filter reads the top-level fields - a dotted path would never match |
| a conflict target that is not in `VALUES` | the conflict target's value is the field's value in the written document - without it there is nothing to conflict on |
| a non-string id | the document's id is a string (the `INSERT` rule) |
| more than one match | the conflict target is not unique |
| an id that is taken while the conflict target does not match | the insert would replace the document that holds the id |

**Not in the command yet:** a multi-field conflict target, an
`ON CONFLICT DO NOTHING` variant, an id generation (the engine has none -
the id is explicit, like the `INSERT`'s).

---

## The write batch

The engine's batch write is generic (`Hako::write_batch` - atomic, all the
mutations land or none does), and HQL reaches it in **two** shapes.

### The inline multi-row form

The SQL style's `VALUES (...), (...)`: one **object** per row, and the
reserved **`ID`** member is the document's **key** (a string) - not a
stored field.

```sql
INSERT INTO users VALUES {ID: 'u1', name: 'alice'}, {ID: 'u2', name: 'bob'};
UPSERT INTO users CONFLICT email VALUES {ID: 'u1', email: 'a@b'}, {ID: 'u2', email: 'c@d'};
```

* the rows go in **one** engine call - one `write_batch` for the insert,
  one conflict resolution + one batch for the upsert;
* the `ID` member is the uppercase spelling: the identifiers are the
  engine's data and stay case-sensitive, so a document can keep a
  lowercase `id` **field**;
* the upsert's rows are decided **together**: the rows that share a
  conflict value land in **one** document (the first row's id; the last
  row's fields win) - the engine's batch upsert's rule;
* the single-row spelling keeps its form (`INSERT INTO c ID 'u1' VALUES
  {...}`).

### The block

The NoSQL style's write batch: the statements contribute their mutations
to **one** engine batch.

```sql
BATCH;
  INSERT INTO users ID 'u1' VALUES {name: 'alice'};
  UPDATE users SET age = 31 WHERE dept = 'eng';
  DELETE FROM users WHERE age < 18;
  UPSERT INTO users ID 'u9' CONFLICT email VALUES {email: 'a@b', name: 'alice2'};
END;
```

* the **atomicity** is the engine's: the block's mutations go in **one**
  `write_batch` - every row lands or none does;
* the **ordering** is the statements' order (the engine's batch applies
  the caller's order - the **last** operation for an id wins);
* the **reads inside the block see the committed state**: the query-shaped
  statements resolve their query **before** the batch is applied, and the
  `UPSERT`'s conflict resolution is a read against the committed state, so
  its branch (put or patch) is resolved there. A block's own writes are
  **not** visible to the block's own reads;
* the **rows** are the statements' rows, in order (the `INSERT`'s row, the
  `UPDATE`'s `updated` count, the `DELETE`'s `deleted` count, the
  `UPSERT`'s row);
* a **transaction command inside a block is refused** (`BEGIN`, `COMMIT`,
  `ROLLBACK`), a **nested block is refused**, and a **read inside a block
  is refused** (it would not see the block's own writes);
* a **block inside a transaction** is the transaction's buffered
  mutations: the commit applies them as one batch, with the transaction's
  read-set and the engine's conflict detection.

---

## The expressions and the functions

The arithmetic is `+`, `-`, `*`, `/` over the **numeric** values. A
non-numeric operand is a **runtime error** (never a coercion, never a
silent `NULL`). `Int op Int` stays an `Int` (except `/`, which is a
`Float`).

The function set is **small, pure and closed**:

| the function | what it does |
|---|---|
| `lower(s)`, `upper(s)` | the case mapping |
| `length(s)` / `length(a)` | the string's length in characters / the array's length |
| `concat(a, b, ...)` | the string concatenation (`String` values only) |
| `abs(n)`, `round(n)`, `floor(n)`, `ceil(n)` | the numeric helpers |
| `timestamp(iso)` | the ISO-8601 -> `Timestamp` conversion (the **zone is required**) |

There is **no `now()`** - a non-deterministic function would break the
plan-cache key and the replay model. Bind "now" as a parameter.

An unknown function name is a **parse error**, not a runtime error.

---

## The parameters

`$name` (named) and `$1` (positional) work in any expression or literal
position. The values are **values, not text**: a JSON number becomes an
`Int` (if integral) or a `Float`, a JSON string a `String`, `null` a
`Null`, an object a `Map`, an array an `Array`.

**A missing parameter is an error** (not `NULL`): "parameter `$min` was
not bound". A null *value* is bound as `Value::Null` - the two are
different.

---

## The rows

One row per answer:

```rust
pub struct HqlRow {
    pub id: String,                    // the document's id ("" for a row that is not a document)
    pub fields: Vec<(String, Value)>,  // the output columns, in the SELECT's order
}
```

| the command | the id | the columns |
|---|---|---|
| `SELECT` | the document's id | the projected columns |
| an aggregate-only `SELECT` (`COUNT(*)`, `SUM(x)`) | empty | the aggregates |
| a grouped `SELECT` (`GROUP BY`) | empty | the group key columns + the aggregate columns |
| a `JOIN` | the **outer** document's id | the outer document's fields + the inner document's fields (`_inner_id`, `_inner_<field>`) |
| `INSERT` | the document's id | the inserted fields |
| `UPSERT` | the affected document's id | the written fields + `upserted` (`inserted` or `updated`) |
| `UPDATE` | empty | `updated` - the number of the patched documents |
| `DELETE` | empty | `deleted` - the number of the deleted documents |
| `BEGIN`/`COMMIT`/`ROLLBACK` | - | **no row** |

**The JSON shape (the FFI and the SDKs):** one object per row -
`{"_id":"u1","name":"alice","doubleScore":60}` - and **no `_id` key** for a
row that is not a document (the aggregate-only, the grouped and the
mutation count rows).

The document's key rides under **`_id`**, not under `id`: the flat JSON
has one `id` slot, and a document's own `id` field is common - under
`_id` (HQL's reserved, underscore-prefixed namespace, next to
`_depth`/`_path`/`_score`) the two never collide. The **Rust** shape has
no such collision: the key is `HqlRow.id`, apart from the columns.

---

## The transactions

```sql
BEGIN;
INSERT INTO users ID 'u1' VALUES {name: 'alice'};
UPDATE users SET age = 31 WHERE name = 'alice';
COMMIT;
```

The transaction is the **engine's** serializable transaction: the reads
inside it feed the read-set, the writes are buffered as mutations, and the
`COMMIT` applies them with the engine's own conflict detection. A conflict
is a **runtime error**, never a silent overwrite. There is **no automatic
retry** - the caller retries the whole script.

**Two shapes, one behavior:**

* the **script** form - one call, the whole script, the transaction inside
  it (`Hako::hql`, `hk_hql_execute`);
* the **session** form - the session holds the transaction **across the
  calls**, so a `BEGIN` in one call and a `COMMIT` in the next are one
  transaction (`Hako::hql_session`, `hk_hql_begin`).

**What the read-set covers:** the **point read** (it goes through the
transaction's read API) and the **mutation targets** (the patch reads the
version of every document it patches). A **collection scan** does not
register its documents - the engine has no scan read-set - and the
transaction's reads do **not** see the transaction's **own** buffered
writes (the engine's transaction has no overlay): an `INSERT` followed by a
`SELECT` of the same document inside one transaction answers the
**committed** state; the document lands at the `COMMIT`.

The `UPSERT`'s **conflict lookup** is a read, so it sees the committed
state too: inside a transaction, an `UPSERT` does not see the document an
earlier `UPSERT` in the same transaction inserted (the write lands at the
`COMMIT`).

---

## The errors

Three classes:

| the class | raised by | an example |
|---|---|---|
| **parse** | the lexer/parser | "unexpected token `WHERE`", "an expression needs an alias" |
| **plan** | the lowering | "an OR group cannot contain a conjunction", "a mutation needs a collection" |
| **runtime** | the engine (or HQL's evaluator) | the engine's error (a conflict, a validation failure), "cannot add `String` and `Int`" |

The Rust shape: `HqlError::Parse { message, position }`,
`HqlError::Plan { message }`, `HqlError::Runtime { message, engine }` -
the position is a byte offset (the message carries the line and the
column).

**A runtime error aborts the statement.** Inside a transaction, the abort
leaves the transaction open (the caller may `ROLLBACK`); outside one, it
aborts the script's remaining statements. HQL v1 does **not** continue
after an error.

---

## The FFI and the SDKs

```
hk_hql_execute(engine, hql, params_json) -> char*   // the JSON rows
hk_hql_begin(engine) -> HK_HqlSession*
hk_hql_execute_in(session, hql, params_json) -> char*
hk_hql_commit(session) -> int
hk_hql_rollback(session) -> int
hk_hql_free(session)
hk_hql_error_kind() -> int                          // 0 none, 1 parse, 2 plan, 3 runtime
```

The rows are a JSON array (the shape above); free with `hk_string_free`.
The parameters are a JSON **object** (the named parameters) or a JSON
**array** (the positional ones); NULL means "no parameters".

A failure is a NULL return (or -1 for the commit/rollback) with the
message in `hk_last_error()` and the **class** in `hk_hql_error_kind()` -
the SDKs never string-match the message.

The **JS SDK** (hakojs): `hql(query, params?)` -> the rows, and a session
for the transaction form.

---

## What HQL cannot express

The honest list:

* a `WHERE` with two disjunctions, or an OR group holding a conjunction -
  until the boolean tree lands;
* a date literal or a date arithmetic - there is no date type, only
  `timestamp()`;
* a user-defined function, a UDF, a stored procedure;
* a `COUNT(field)` - the engine's count is the **row** count;
* a subquery (`WHERE x IN (SELECT ...)`) - the engine has no subquery
  plan;
* a **left** join (the outer rows with no match) - the engine's join is an
  inner join;
* the hash join and the reference join - the command reaches the engine's
  **keyed** join only;
* a dotted assignment in an `UPDATE` (`SET profile.city = ...`) - the
  engine's patch sets a **top-level** field;
* a mutation on the point-read path (`c/id`) - a mutation needs a
  collection;
* `now()` and any other non-deterministic function.

---

## The performance notes

* **HQL costs the engine nothing on the query path.** A `SELECT` lowers
  to the engine's own `Query`, so the planner, the index selection and
  the residual filters are the engine's. The HQL layer is the parser, the
  lowering and the row shaping.
* **The projection pushdown survives.** The lowering collects the
  referenced field paths and hands them to the engine as the projection,
  so the engine decodes only those fields. The point read
  (`SELECT ... FROM c/id`) pushes the projection down too.
* **The expressions are evaluated after the projection**, over the
  projected rows - the engine cannot push an expression into the scan. An
  expression over a field that is not projected is impossible (the
  lowering collects the referenced paths for exactly this reason).
* **The mutation commands are the engine's writes**: `put`,
  `patch_where` and `delete_where` - the same cost as the Rust API calls.
* **The `UPSERT`'s conflict lookup is a query**: an **indexed** conflict
  field is a point lookup, an unindexed one is a scan (the engine's own
  cost).
* **The transactions are the engine's**: the same read-set, the same
  buffered mutations, the same conflict detection, the same validation.
* **The graph and the vector commands are the engine's calls** - the
  traverse scan, the node walk, the scored KNN and the RRF fusion. The
  walk's metadata rides in the row (`_depth`, `_path`, `_score`).
* **The plan cache** keys on the bound values (the filters' values), so
  the same script with the same parameters hits the cache and a different
  parameter gets its own plan.

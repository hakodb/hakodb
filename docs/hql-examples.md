# The HQL examples

A runnable tour of HQL. The language reference is in
[`hql-reference.md`](hql-reference.md); the study behind it is in
[`hql-design.md`](hql-design.md).

The examples below use one collection, `users`:

| id | name | age | city |
|---|---|---|---|
| `u1` | alice | 30 | Paris |
| `u2` | bob | 25 | Berlin |
| `u3` | carol | 35 | Paris |

---

## 1. The first query

```rust
use hakodb::document::value::Value;
use hakodb::hql::HqlParams;

let rows = db.hql("SELECT name, age FROM users WHERE age >= $min", 
    &HqlParams::new().with("min", Value::Int(30)))?;

assert_eq!(rows.len(), 2);
assert_eq!(rows[0].fields[0], ("name".to_string(), Value::String("alice".to_string())));
```

The same query from JavaScript (the hakojs SDK):

```ts
const rows = db.hql("SELECT name, age FROM users WHERE age >= $min", { min: 30 });
```

and from C:

```c
const char *rows = hk_hql_execute(engine, "SELECT name, age FROM users WHERE age >= 30", NULL);
```

**The parameters are values, not text.** `$min` binds the number `30`; the
same script with `{ "min": "30" }` binds the **string** `"30"` and the
comparison answers nothing (the engine's total order puts the types apart).

---

## 2. The projection pushdown

```rust
// The engine decodes ONLY `name` - the projection is pushed down.
let rows = db.hql("SELECT name FROM users", &HqlParams::new())?;
```

The projection is the engine's: the same `select_fields` the Rust query
builder uses, so an indexed query keeps its index lane.

---

## 3. The expressions

```rust
let rows = db.hql("SELECT score * 2 AS doubled FROM users", &HqlParams::new())?;
```

An expression needs an **alias** - a bare expression is a parse error. The
expression runs **after** the projection, over the projected rows: the
engine cannot push an expression into the scan.

The functions are small, pure and closed: `lower`, `upper`, `length`,
`concat`, `abs`, `round`, `floor`, `ceil` and `timestamp(iso)`. There is
**no `now()`** - a non-deterministic function would break the plan cache
and the replay model.

---

## 4. The ordering, the limit and the cursor

```rust
// The newest two, skipping the first.
let rows = db.hql("SELECT * FROM users ORDER BY age DESC, name ASC LIMIT 2 OFFSET 1", &HqlParams::new())?;

// The cursor window: the rows around a key.
let rows = db.hql("SELECT * FROM users ORDER BY age CURSOR AT (25), BEFORE (35)", &HqlParams::new())?;
```

The ordering, the limit, the offset and the cursor are **the engine's** -
HQL only fills in the `Query`.

---

## 5. The point read

```rust
// One document - the engine's point read, with the projection pushed down.
let rows = db.hql("SELECT name, city FROM users/u1", &HqlParams::new())?;
assert_eq!(rows.len(), 1);
```

A point read carries **no** `WHERE`, **no** `ORDER BY` and **no** cursor -
the document is already one row.

---

## 6. The nested collection path

```rust
// The full path: {parent}/{doc_id}/{subcollection}.
let rows = db.hql("SELECT code, rev FROM posts/abc/revisions ORDER BY rev", &HqlParams::new())?;

// A quoted name stays a literal collection name.
let rows = db.hql("SELECT code FROM \"u1/orders\"", &HqlParams::new())?;
```

The unquoted three-segment path is the **nested collection**; the quoted
one is the collection literally named `u1/orders` (the legacy derived
name). The two are different collections, on purpose.

---

## 7. The mutations

```rust
// INSERT - the row carries the id and the inserted fields.
let rows = db.hql("INSERT INTO users ID $id VALUES {name: 'eve', age: $age}",
    &HqlParams::new().with("id", Value::String("u4".into())).with("age", Value::Int(22)))?;

// UPDATE - the row carries `updated` (the count).
let rows = db.hql("UPDATE users SET age = 31 WHERE name = 'alice'", &HqlParams::new())?;
assert_eq!(rows[0].fields[0], ("updated".to_string(), Value::Int(1)));

// DELETE - the row carries `deleted` (the count).
let rows = db.hql("DELETE FROM users WHERE age < 30", &HqlParams::new())?;

// UPSERT - insert the document, or update the one that holds the
// conflict target's value. The row carries the affected document's id,
// the written fields and `upserted` (`inserted` or `updated`).
let rows = db.hql(
    "UPSERT INTO users ID 'u6' CONFLICT email VALUES {email: 'a@b', name: 'alice2'}",
    &HqlParams::new())?;
assert_eq!(rows[0].id, "u1");   // the MATCHED document's id
assert_eq!(rows[0].fields[2], ("upserted".to_string(), Value::String("updated".into())));
```

A mutation that matches **nothing** answers `updated = 0` (or
`deleted = 0`) - never an empty result. The difference matters: "no
document matched" and "the command did not run" are different answers.

**The `UPSERT`'s conflict target** is one **top-level** field, and its
value is the field's value in the written document (so the field must be
in `VALUES`). One match -> the fields are **merged** into the matched
document (the fields the statement does not name survive) and the matched
document's id is kept; no match -> the document is **inserted** under the
given id; more than one match -> **refused** (the collection needs a
unique index on the field). An id that is already taken while the
conflict target does not match is **refused** too - never overwritten.

**The refusals are loud:** a mutation on the point-read path
(`INSERT INTO users/u1 ...`) and a dotted assignment
(`SET profile.city = 'paris'`) are **plan errors**, never a silent
misinterpretation.

---

## 7b. The write batch

Two shapes reach the engine's **one** batch.

```rust
// The inline multi-row form - the reserved `ID` member is the key, not
// a stored field. The rows go in ONE engine call.
let rows = db.hql(
    "INSERT INTO users VALUES {ID: 'u4', name: 'eve'}, {ID: 'u5', name: 'frank'}",
    &HqlParams::new())?;
assert_eq!(rows.len(), 2);

// The block - the statements contribute their mutations to ONE engine
// batch: atomic, in the statements' order.
let rows = db.hql(
    "BATCH;
       INSERT INTO users ID 'u6' VALUES {name: 'grace'};
       UPDATE users SET age = 31 WHERE name = 'alice';
       DELETE FROM users WHERE age < 18;
     END;",
    &HqlParams::new())?;
// The rows are the statements' rows, in order.
assert_eq!(rows[1].fields[0], ("updated".to_string(), Value::Int(1)));
```

**The reads inside a block see the committed state.** The block's `UPDATE`
resolves its query **before** the block's own insert is applied, so it
does not see the block's writes. The language says so, it does not
pretend.

**A block inside a transaction** is the transaction's buffered mutations:
the commit applies them as one batch, with the transaction's read-set and
the engine's conflict detection.

---

## 8. The transaction

```rust
let mut session = db.hql_session();
session.execute("BEGIN;", &HqlParams::new())?;
session.execute("INSERT INTO users ID 'u5' VALUES {name: 'frank'}", &HqlParams::new())?;
session.execute("COMMIT;", &HqlParams::new())?;
```

The session holds the transaction **across the calls**. The transaction is
the engine's serializable transaction: the writes are buffered, the
`COMMIT` applies them with the engine's own conflict detection, and a
conflict is a **runtime error** (never a silent overwrite).

The script form is the same thing in one call:

```rust
db.hql("BEGIN; INSERT INTO users ID 'u5' VALUES {name: 'frank'}; COMMIT;", &HqlParams::new())?;
```

**The read-set is narrow, on purpose:** the **point read** and the
**mutation targets** feed it. A **collection scan** does not (the engine
has no scan read-set), and the transaction's reads do **not** see its own
buffered writes (the engine's transaction has no overlay) - the document
lands at the `COMMIT`.

From C, the session is the same shape:

```c
HK_HqlSession *session = hk_hql_begin(engine);
hk_hql_execute_in(session, "BEGIN; INSERT INTO users ID 'u5' VALUES {name: 'frank'}", NULL);
hk_hql_commit(session);   /* 0 = committed, -1 = the conflict */
hk_hql_free(session);
```

---

## 9. The graph and the vector commands

```rust
// The walk: the metadata rides in the row (_depth, _path, _score).
let rows = db.hql("TRAVERSE FROM users/u1 EDGE follows DEPTH 3", &HqlParams::new())?;

// The node walk.
let rows = db.hql("MATCH users/u1 DEPTH 3 LIMIT 10", &HqlParams::new())?;

// The scored KNN.
let rows = db.hql("NEAR items FIELD emb VECTOR $v LIMIT 1",
    &HqlParams::new().with("v", Value::Array(vec![Value::Float(1.0), Value::Float(0.0)])))?;

// The hybrid search: the text and the vector lanes, fused.
let rows = db.hql("HYBRID items TEXT name 'alpha' VECTOR emb VECTOR [1.0, 0.0] LIMIT 3", &HqlParams::new())?;
```

Every one of them is an existing engine call - the language builds the
plan and hands it over.

---

## 10. The aggregates and the groups

```rust
// The aggregate-only command: ONE row, the aggregates.
let rows = db.hql("SELECT COUNT(*), SUM(age) FROM users", &HqlParams::new())?;
assert_eq!(rows.len(), 1);
assert_eq!(rows[0].fields[0], ("count".to_string(), Value::Float(3.0)));
assert_eq!(rows[0].fields[1], ("sum_age".to_string(), Value::Float(90.0)));

// The grouped command: ONE row per group - the group key, then the
// aggregate.
let rows = db.hql("SELECT city, COUNT(*) FROM users GROUP BY city", &HqlParams::new())?;
assert_eq!(rows[0].fields[0], ("city".to_string(), Value::String("Paris".to_string())));
assert_eq!(rows[0].fields[1], ("count".to_string(), Value::Float(2.0)));
```

The two commands are the engine's two calls
(`execute_aggregation`, `execute_grouped_aggregation`) - the language only
builds the plan. The aggregate values are the engine's `f64`s, so every
aggregate column is a **Float**.

**The refusals are loud:** `COUNT(age)` (the engine's count is the **row**
count), a plain column with no `GROUP BY`, a column that is not a
`GROUP BY` field, a `GROUP BY` with no aggregate, and an `ORDER BY`/a
`LIMIT` on the aggregate-only command (it answers one row - the engine
would ignore them).

### The `HAVING` - the filter over the groups

```rust
// The clause filters the GROUPS - it runs after the grouping and before
// the limit.
let rows = db.hql(
    "SELECT city, COUNT(*) FROM users GROUP BY city HAVING count > 1",
    &HqlParams::new(),
)?;
assert_eq!(rows.len(), 1);
assert_eq!(rows[0].fields[0], ("city".to_string(), Value::String("Paris".to_string())));
```

The clause names the **output columns** (`count`, `sum_age`, the group key
`city`) - not the aggregate calls (`HAVING COUNT(*) > 1` is a parse error).
The comparisons are the engine's, the truth is three-valued (a column the
row does not carry is UNKNOWN, and only a **true** predicate keeps the
group).

**The refusals are loud:** a `HAVING` without a `GROUP BY`, an element
shape in the clause, a column no row carries, and a cursor with the clause
(the cursor's window would run over the unfiltered groups).

---

## 10b. The `DISTINCT`

```rust
// One row per distinct value of the selected fields - the SQL rule.
let rows = db.hql("SELECT DISTINCT city FROM users", &HqlParams::new())?;
assert_eq!(rows.len(), 2); // Paris and Lyon

// The first occurrence's values survive, in the engine's own row order.
assert_eq!(rows[0].fields[0], ("city".to_string(), Value::String("Paris".to_string())));

// The page counts the DISTINCT rows.
let rows = db.hql("SELECT DISTINCT city FROM users LIMIT 1", &HqlParams::new())?;
assert_eq!(rows.len(), 1);
```

The de-dup is the **engine's** capability (`Query::distinct`, #675): the
command only names the keys (the selected fields), so the HQL row and the
engine's own query answer the same rows.

**The refusals are loud:** `SELECT DISTINCT *` (the keys are the selected
fields), a `DISTINCT` over an expression, and a `DISTINCT` with an
aggregate.

---

## 11. The join

```rust
// The join is a SEPARATE command - a join's result is a joined row, not
// a document.
let rows = db.hql(
    "JOIN books authors ON author = _id",
    &HqlParams::new(),
)?;
// The row's id is the OUTER document's id; the inner document's fields
// ride in the reserved namespace.
assert_eq!(rows[0].id, "b1");
assert_eq!(rows[0].fields[3], ("_inner_id".to_string(), Value::String("a1".to_string())));
```

The inner side is looked up by the inner document's id (`= _id`) or by an
**indexed** inner field (`= code`). The join is an **inner** join (only the
matched pairs), the `WHERE` filters the **outer** rows, and the
`LIMIT`/`OFFSET` cut the **joined** rows.

**The refusals are loud:** a point-read side, a dotted key (the engine reads
the outer row's key with a top-level fetch) and an unindexed inner field
(the engine refuses it - the join would be a cross product).

---

## 12. The errors

```rust
match db.hql("SELECT FROM users", &HqlParams::new()) {
    Err(e) => assert!(e.to_string().starts_with("parse:")),
    Ok(_) => unreachable!(),
}
```

| the class | raised by | an example |
|---|---|---|
| **parse** | the lexer/parser | "unexpected token `WHERE`" |
| **plan** | the lowering | "an OR group cannot contain a conjunction" |
| **runtime** | the engine (or the evaluator) | "cannot add `String` and `Int`" |

The SDKs never string-match the message - the FFI carries the class in
`hk_hql_error_kind()` (0 none, 1 parse, 2 plan, 3 runtime) and the JS SDK
puts it on the exception.

---

## 13. The limits (the honest list)

HQL v1 cannot express:

* a `WHERE` with two disjunctions, or an OR group holding a conjunction;
* a date literal or a date arithmetic (there is no date type, only
  `timestamp()`);
* a user-defined function, a UDF, a stored procedure;
* a `COUNT(field)` - the engine's count is the **row** count;
* a subquery (`WHERE x IN (SELECT ...)`);
* a **left** join (the engine's join is an inner join) and the hash /
  reference joins;
* a dotted assignment in an `UPDATE`;
* a mutation on the point-read path;
* `now()` and any other non-deterministic function.

A refused shape is a **loud error**, never a silently different answer.

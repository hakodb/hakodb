//! The HQL parser.
//!
//! A recursive-descent parser over the lexical layer. The keywords are
//! case-insensitive; the identifiers are the engine's data and stay
//! case-sensitive.

use super::ast::*;
use super::lexer::{lex, Tok, Token};
use super::HqlError;
use crate::query::query::{AggregateOp, HintMode, IndexHint};

/// The closed function set (the study §13) - a name outside it is a parse
/// error, never a runtime error.
const FUNCTIONS: [&str; 11] = [
    "lower",
    "upper",
    "length",
    "concat",
    "abs",
    "round",
    "floor",
    "ceil",
    "timestamp",
    // #756: the projection-shaping functions.
    "coalesce",
    "ifnull",
];

/// The reserved member of the multi-row write forms - the document's
/// **key**, not a stored field (#688).
///
/// The spelling is the uppercase `ID`: the identifiers are the engine's
/// data and stay case-sensitive, so a document can keep a lowercase `id`
/// field.
const ID_MEMBER: &str = "ID";

/// Parse a script into its statements. The `;` between the statements is
/// required; the one at the end is optional.
pub fn parse(script: &str) -> Result<Vec<Stmt>, HqlError> {
    let tokens = lex(script)?;
    let mut parser = Parser {
        src: script,
        tokens,
        pos: 0,
    };
    let mut statements = Vec::new();
    loop {
        while parser.eat_sym(";") {}
        if parser.at_eof() {
            break;
        }
        statements.push(parser.statement()?);
        if !parser.eat_sym(";") && !parser.at_eof() {
            return Err(parser.error("two statements need a `;` between them"));
        }
    }
    Ok(statements)
}

/// The parser state.
struct Parser<'a> {
    /// The script (the error messages quote it).
    src: &'a str,
    /// The tokens of the script.
    tokens: Vec<Token>,
    /// The index of the current token.
    pos: usize,
}

impl<'a> Parser<'a> {
    /// The current token.
    fn peek(&self) -> &Tok {
        &self.tokens[self.pos].tok
    }

    /// The current token's byte offset.
    fn pos(&self) -> usize {
        self.tokens[self.pos].pos
    }

    /// True at the end of the script.
    fn at_eof(&self) -> bool {
        matches!(self.peek(), Tok::Eof)
    }

    /// True when the current token is the given keyword.
    fn at_keyword(&self, keyword: &str) -> bool {
        match self.peek() {
            Tok::Ident(name) => name.eq_ignore_ascii_case(keyword),
            _ => false,
        }
    }

    /// True when the token `offset` positions ahead is the given keyword.
    fn at_keyword_ahead(&self, offset: usize, keyword: &str) -> bool {
        match self.tokens.get(self.pos + offset).map(|t| &t.tok) {
            Some(Tok::Ident(name)) => name.eq_ignore_ascii_case(keyword),
            _ => false,
        }
    }

    /// Consume the given keyword when it is the current token.
    fn eat_keyword(&mut self, keyword: &str) -> bool {
        if self.at_keyword(keyword) {
            self.pos += 1;
            return true;
        }
        false
    }

    /// Consume the given keyword or fail.
    fn expect_keyword(&mut self, keyword: &str) -> Result<(), HqlError> {
        if self.eat_keyword(keyword) {
            return Ok(());
        }
        Err(self.error(&format!("expected `{keyword}`")))
    }

    /// Consume the given symbol when it is the current token.
    fn eat_sym(&mut self, sym: &str) -> bool {
        if matches!(self.peek(), Tok::Sym(s) if *s == sym) {
            self.pos += 1;
            return true;
        }
        false
    }

    /// Consume the given symbol or fail.
    fn expect_sym(&mut self, sym: &str) -> Result<(), HqlError> {
        if self.eat_sym(sym) {
            return Ok(());
        }
        Err(self.error(&format!("expected `{sym}`")))
    }

    /// A parse error at the current token.
    fn error(&self, message: &str) -> HqlError {
        let found = match self.peek() {
            Tok::Ident(name) => format!("`{name}`"),
            Tok::Quoted(name) => format!("`\"{name}\"`"),
            Tok::Str(text) => format!("`'{text}'`"),
            Tok::Int(n) => format!("`{n}`"),
            Tok::Float(f) => format!("`{f}`"),
            Tok::Param(name) => format!("`${name}`"),
            Tok::Sym(sym) => format!("`{sym}`"),
            Tok::Eof => "the end of the script".to_string(),
        };
        super::lexer::error(self.src, self.pos(), &format!("{message}, found {found}"))
    }

    /// One statement.
    fn statement(&mut self) -> Result<Stmt, HqlError> {
        // #757: `EXPLAIN <read statement>` - the plan report, never
        // executed. The inner statement must be read-shaped.
        if self.eat_keyword("EXPLAIN") {
            let inner = self.statement()?;
            return match inner {
                Stmt::Select(_)
                | Stmt::Join(_)
                | Stmt::Traverse(_)
                | Stmt::Match(_)
                | Stmt::Near(_)
                | Stmt::Hybrid(_) => Ok(Stmt::Explain(Box::new(inner))),
                _ => Err(self.error(
                    "`EXPLAIN` explains a read statement only - a write, a DDL statement, a block or a transaction command is not explainable",
                )),
            };
        }
        if self.eat_keyword("SELECT") {
            return Ok(Stmt::Select(self.select()?));
        }
        if self.eat_keyword("JOIN") {
            return Ok(Stmt::Join(self.join()?));
        }
        if self.eat_keyword("INSERT") {
            return Ok(Stmt::Insert(self.insert()?));
        }
        if self.eat_keyword("UPDATE") {
            return Ok(Stmt::Update(self.update()?));
        }
        if self.eat_keyword("DELETE") {
            return Ok(Stmt::Delete(self.delete()?));
        }
        if self.eat_keyword("UPSERT") {
            return Ok(Stmt::Upsert(self.upsert()?));
        }
        if self.eat_keyword("BATCH") {
            return Ok(Stmt::Batch(self.batch()?));
        }
        if self.eat_keyword("BEGIN") {
            // `BEGIN TRANSACTION` - the keyword is optional (the study §3).
            self.eat_keyword("TRANSACTION");
            return Ok(Stmt::Begin);
        }
        if self.eat_keyword("COMMIT") {
            return Ok(Stmt::Commit);
        }
        if self.eat_keyword("ROLLBACK") {
            return Ok(Stmt::Rollback);
        }
        if self.eat_keyword("TRAVERSE") {
            return Ok(Stmt::Traverse(self.traverse()?));
        }
        if self.eat_keyword("MATCH") {
            return Ok(Stmt::Match(self.match_command()?));
        }
        if self.eat_keyword("NEAR") {
            return Ok(Stmt::Near(self.near()?));
        }
        if self.eat_keyword("HYBRID") {
            return Ok(Stmt::Hybrid(self.hybrid()?));
        }
        // #754: the schema DDL. `SET SCHEMA`, `CLEAR SCHEMA`, `SHOW SCHEMA`.
        // #755: the index DDL - `CREATE` / `DROP [<lane>] INDEX ...` and
        // `SHOW INDEXES <collection>`.
        if self.at_keyword("CREATE") || self.at_keyword("DROP") {
            let create = self.eat_keyword("CREATE");
            if !create {
                self.pos += 1;
            }
            return self.index_ddl(create);
        }
        if self.at_keyword("SHOW") && self.at_keyword_ahead(1, "INDEXES") {
            self.pos += 2;
            return Ok(Stmt::ShowIndexes(self.schema_collection()?));
        }
        if (self.at_keyword("SET") || self.at_keyword("CLEAR") || self.at_keyword("SHOW"))
            && self.at_keyword_ahead(1, "SCHEMA")
        {
            let verb = self.identifier()?;
            self.pos += 1; // SCHEMA
            match verb.to_uppercase().as_str() {
                "SET" => return Ok(Stmt::SetSchema(self.set_schema()?)),
                "CLEAR" => return Ok(Stmt::ClearSchema(self.schema_collection()?)),
                "SHOW" => return Ok(Stmt::ShowSchema(self.schema_collection()?)),
                _ => unreachable!("guarded by at_keyword"),
            }
        }
        Err(self.error(
            "unknown command - the commands are `SELECT`, `TRAVERSE`, `MATCH`, `NEAR` and `HYBRID`",
        ))
    }

    /// #755: `[<lane>] INDEX <target> [modifiers]` after `CREATE` / `DROP`.
    fn index_ddl(&mut self, create: bool) -> Result<Stmt, HqlError> {
        let lane = if self.eat_keyword("COMPOSITE") {
            IndexLane::Composite
        } else if self.eat_keyword("FTS") {
            IndexLane::Fts
        } else if self.eat_keyword("VECTOR") {
            IndexLane::Vector
        } else if self.eat_keyword("TRAVERSE") {
            IndexLane::Traverse
        } else {
            IndexLane::Secondary
        };
        self.expect_keyword("INDEX")?;
        // The target: a single-field lane is `collection.field`, the
        // composite is `collection (field ASC|DESC, ...)`, traverse is the
        // collection path. The collection is one identifier (quoted names
        // work) so a dotted field is unambiguous.
        let collection = self.identifier()?;
        let field = if lane == IndexLane::Traverse || lane == IndexLane::Composite {
            None
        } else {
            if !self.eat_sym(".") {
                return Err(self.error(
                    "a single-field index is addressed as `collection.field`",
                ));
            }
            Some(self.path()?)
        };
        let mut fields = Vec::new();
        let mut unique = false;
        let mut sparse = false;
        let mut vector = None;
        if lane == IndexLane::Composite {
            self.expect_sym("(")?;
            loop {
                let name = self.path()?;
                if name.contains('.') {
                    return Err(self.error(
                        "a composite index field is a top-level name - dotted paths are not supported yet",
                    ));
                }
                if fields.iter().any(|(existing, _)| existing == &name) {
                    return Err(self.error(&format!("duplicate composite field `{name}`")));
                }
                let ascending = if self.eat_keyword("DESC") {
                    false
                } else {
                    self.eat_keyword("ASC");
                    true
                };
                fields.push((name, ascending));
                if !self.eat_sym(",") {
                    break;
                }
            }
            self.expect_sym(")")?;
            if fields.is_empty() {
                return Err(self.error("a composite index needs at least one field"));
            }
        }
        // The modifiers: UNIQUE / SPARSE (composite only), or the VECTOR
        // clause (vector lane only, create only).
        loop {
            if !unique && self.eat_keyword("UNIQUE") {
                if lane != IndexLane::Composite {
                    return Err(self.error(
                        "`UNIQUE` is only supported on a composite index",
                    ));
                }
                unique = true;
                continue;
            }
            if !sparse && self.eat_keyword("SPARSE") {
                if lane != IndexLane::Composite {
                    return Err(self.error(
                        "`SPARSE` is only supported on a composite index",
                    ));
                }
                sparse = true;
                continue;
            }
            if vector.is_none() && self.eat_keyword("VECTOR") {
                if lane != IndexLane::Vector || !create {
                    return Err(self.error(
                        "`VECTOR <dim> <metric> {params}` belongs to `CREATE VECTOR INDEX`",
                    ));
                }
                let dim = self.integer()? as u32;
                let metric = self.identifier()?.to_lowercase();
                let params = self.object_members()?;
                vector = Some(VectorIndexDecl { dim, metric, params });
                continue;
            }
            break;
        }
        if lane == IndexLane::Vector && create && vector.is_none() {
            return Err(self.error("a vector index needs `VECTOR <dim> <metric> {params}`"));
        }
        if sparse && !unique {
            return Err(self.error("`SPARSE` needs `UNIQUE`"));
        }
        let decl = IndexDecl {
            collection,
            lane,
            field,
            fields,
            unique,
            sparse,
            vector,
        };
        if create {
            Ok(Stmt::CreateIndex(decl))
        } else {
            Ok(Stmt::DropIndex(decl))
        }
    }

    /// #755: an object literal's members - `{name: expr, ...}` (the same
    /// shape the `VALUES` object uses).
    fn object_members(&mut self) -> Result<Vec<ObjectMember>, HqlError> {
        self.object_literal()
    }

    /// #754: the collection of a schema DDL statement - a collection path
    /// (one segment or a nested collection path); a two-segment path is the
    /// point read, not a collection.
    fn schema_collection(&mut self) -> Result<String, HqlError> {
        let path = self.collection_path()?;
        if !path.quoted && path.segments.len() == 2 {
            return Err(self.error(
                "a schema statement needs a collection - `c/id` is the point read",
            ));
        }
        Ok(path.segments.join("/"))
    }

    /// #754: `SET SCHEMA <collection> FIELDS { <field>: <kind> [REQUIRED]
    /// [DEFAULT <literal>], ... }` - the declaration's fields, in order.
    fn set_schema(&mut self) -> Result<SchemaDeclaration, HqlError> {
        let collection = self.schema_collection()?;
        self.expect_keyword("FIELDS")?;
        self.expect_sym("{")?;
        let mut fields = Vec::new();
        if !self.eat_sym("}") {
            loop {
                let name = self.path()?;
                if name.contains('.') {
                    return Err(self.error(
                        "a schema field is a top-level name - dotted paths are not supported yet",
                    ));
                }
                if fields.iter().any(|f: &SchemaFieldDecl| f.name == name) {
                    return Err(self.error(&format!("duplicate schema field `{name}`")));
                }
                self.expect_sym(":")?;
                let kind = self.identifier()?.to_lowercase();
                if !matches!(
                    kind.as_str(),
                    "string" | "int" | "float" | "bool" | "null" | "array" | "map" | "bytes"
                        | "timestamp" | "any"
                ) {
                    return Err(self.error(&format!(
                        "unknown field kind `{kind}` - the kinds are string, int, float, bool, null, array, map, bytes, timestamp, any"
                    )));
                }
                let mut required = false;
                let mut default = None;
                loop {
                    if !required && self.eat_keyword("REQUIRED") {
                        required = true;
                        continue;
                    }
                    if default.is_none() && self.eat_keyword("DEFAULT") {
                        default = Some(self.expression()?);
                        continue;
                    }
                    break;
                }
                fields.push(SchemaFieldDecl { name, kind, required, default });
                if !self.eat_sym(",") {
                    break;
                }
            }
            self.expect_sym("}")?;
        }
        if fields.is_empty() {
            return Err(self.error(
                "`SET SCHEMA` needs at least one field - use `CLEAR SCHEMA` to remove a schema",
            ));
        }
        Ok(SchemaDeclaration { collection, fields })
    }

    /// A `SELECT` command.
    fn select(&mut self) -> Result<Select, HqlError> {
        // The `DISTINCT` flag (#693): the keyword is the flag only when a
        // projection follows it - `SELECT distinct FROM c` reads the field
        // `distinct` (the same rule the aggregate names follow).
        let distinct = self.at_keyword("DISTINCT")
            && !self.at_keyword_ahead(1, "FROM")
            && !matches!(self.tokens.get(self.pos + 1).map(|t| &t.tok), Some(Tok::Sym(",")));
        if distinct {
            self.pos += 1;
        }
        let (projection, aggregates) = self.projection()?;
        self.expect_keyword("FROM")?;
        let collection = self.collection_path()?;
        // The `WHERE`, the `GROUP BY` and the `HAVING` - the filter over the
        // groups rides with them (SQL puts the `WHERE` first; the issue's
        // grammar puts the `GROUP BY` first).
        let mut filter = None;
        let mut group_by = Vec::new();
        let mut having = None;
        let mut index_hint = None;
        loop {
            if filter.is_none() && self.eat_keyword("WHERE") {
                filter = Some(self.boolean()?);
                continue;
            }
            if group_by.is_empty() && self.eat_keyword("GROUP") {
                self.expect_keyword("BY")?;
                group_by = self.group_fields()?;
                continue;
            }
            if having.is_none() && self.eat_keyword("HAVING") {
                having = Some(self.boolean()?);
                continue;
            }
            // #753: the index hint clause - `USE INDEX` is a preference,
            // `REQUIRE INDEX` fails closed (the builder's `use_index` /
            // `require_index`).
            if index_hint.is_none()
                && (self.at_keyword("USE") || self.at_keyword("REQUIRE"))
            {
                let mode = if self.eat_keyword("USE") {
                    HintMode::Prefer
                } else {
                    self.expect_keyword("REQUIRE")?;
                    HintMode::Require
                };
                self.expect_keyword("INDEX")?;
                index_hint = Some(IndexHint {
                    index: self.index_hint_name()?,
                    mode,
                });
                continue;
            }
            break;
        }
        let order_by = if self.eat_keyword("ORDER") {
            self.expect_keyword("BY")?;
            self.order_items()?
        } else {
            Vec::new()
        };
        let limit = if self.eat_keyword("LIMIT") {
            Some(self.integer()?)
        } else {
            None
        };
        let offset = if self.eat_keyword("OFFSET") {
            Some(self.integer()?)
        } else {
            None
        };
        let cursor = if self.eat_keyword("CURSOR") {
            self.cursor_bounds()?
        } else {
            Vec::new()
        };
        Ok(Select {
            projection,
            distinct,
            aggregates,
            group_by,
            having,
            collection,
            filter,
            order_by,
            limit,
            offset,
            cursor,
            index_hint,
        })
    }

    /// The index name of a hint: a field path, or the composite's fields
    /// joined with `,` (the spelling `Query::use_index` takes).
    fn index_hint_name(&mut self) -> Result<String, HqlError> {
        let first = self.path()?;
        if !self.eat_sym(",") {
            return Ok(first);
        }
        let mut name = first;
        loop {
            name.push(',');
            name.push_str(&self.path()?);
            if !self.eat_sym(",") {
                break;
            }
        }
        Ok(name)
    }

    /// A `JOIN` command - the engine's keyed join.
    ///
    /// The grammar: `JOIN <outer> <inner> ON <outer field> = <inner field>`
    /// - the inner field may be `_id`, the inner document's id (the
    ///   reserved namespace). The `WHERE` filters the **outer** rows, and
    ///   the `LIMIT`/`OFFSET` cut the **joined** rows (the engine's rule).
    fn join(&mut self) -> Result<Join, HqlError> {
        let outer = self.collection_path()?;
        let inner = self.collection_path()?;
        self.expect_keyword("ON")?;
        let on_outer = self.path()?;
        self.expect_sym("=")?;
        let on_inner = if self.at_keyword("_id") {
            self.pos += 1;
            // The inner document's id - the engine's by-id join.
            String::new()
        } else {
            self.path()?
        };
        let filter = if self.eat_keyword("WHERE") {
            Some(self.boolean()?)
        } else {
            None
        };
        let order_by = if self.eat_keyword("ORDER") {
            self.expect_keyword("BY")?;
            self.order_items()?
        } else {
            Vec::new()
        };
        let limit = if self.eat_keyword("LIMIT") {
            Some(self.integer()?)
        } else {
            None
        };
        let offset = if self.eat_keyword("OFFSET") {
            Some(self.integer()?)
        } else {
            None
        };
        Ok(Join {
            outer,
            inner,
            on_outer,
            on_inner,
            filter,
            order_by,
            limit,
            offset,
        })
    }

    /// An `INSERT` command - the documents to write into a collection.
    ///
    /// The spellings: `INSERT INTO c ID 'u1' VALUES {name: 'alice'}` (one
    /// document, the id explicit) and `INSERT INTO c VALUES {ID: 'u1',
    /// name: 'alice'}, {ID: 'u2', name: 'bob'}` (many documents, each
    /// carrying its id in the reserved `ID` member).
    fn insert(&mut self) -> Result<Insert, HqlError> {
        self.expect_keyword("INTO")?;
        let collection = self.collection_path()?;
        let mut rows = Vec::new();
        if self.eat_keyword("ID") {
            // The single-row form: the document's id is explicit.
            let doc_id = self.expression()?;
            self.expect_keyword("VALUES")?;
            let values = self.object_literal()?;
            rows.push(WriteRow {
                doc_id: Some(doc_id),
                values,
            });
        } else {
            // The multi-row form: each object carries its id in the
            // reserved `ID` member.
            self.expect_keyword("VALUES")?;
            loop {
                rows.push(self.write_row()?);
                if !self.eat_sym(",") {
                    break;
                }
            }
        }
        Ok(Insert { collection, rows })
    }

    /// One row of the multi-row write forms - an object whose reserved
    /// `ID` member is the document's **key**.
    ///
    /// The member is the key, not a stored field, so it is lifted out of
    /// the object's fields. A row without it is refused by the lowering
    /// (a plan error - the shape parses).
    fn write_row(&mut self) -> Result<WriteRow, HqlError> {
        let members = self.object_literal()?;
        let mut doc_id = None;
        let mut values = Vec::with_capacity(members.len());
        for member in members {
            if member.name == ID_MEMBER {
                doc_id = Some(member.value);
            } else {
                values.push(member);
            }
        }
        Ok(WriteRow { doc_id, values })
    }

    /// The object literal - `{name: value, ...}`.
    ///
    /// The members' values are the **constant** expressions (a literal, a
    /// parameter, the arithmetic over them) - the engine's document fields
    /// are values, not expressions over a row.
    fn object_literal(&mut self) -> Result<Vec<ObjectMember>, HqlError> {
        self.expect_sym("{")?;
        let mut members = Vec::new();
        if !self.eat_sym("}") {
            loop {
                let name = self.identifier()?;
                self.expect_sym(":")?;
                let value = self.expression()?;
                members.push(ObjectMember { name, value });
                if !self.eat_sym(",") {
                    break;
                }
            }
            self.expect_sym("}")?;
        }
        Ok(members)
    }

    /// An `UPDATE` command - the fields to set, over the matching documents.
    fn update(&mut self) -> Result<Update, HqlError> {
        let collection = self.collection_path()?;
        self.expect_keyword("SET")?;
        let mut assignments = Vec::new();
        loop {
            let path = self.path()?;
            self.expect_sym("=")?;
            let value = self.expression()?;
            assignments.push(Assignment { path, value });
            if !self.eat_sym(",") {
                break;
            }
        }
        let filter = if self.eat_keyword("WHERE") {
            Some(self.boolean()?)
        } else {
            None
        };
        Ok(Update {
            collection,
            assignments,
            filter,
        })
    }

    /// A `DELETE` command - the matching documents.
    fn delete(&mut self) -> Result<Delete, HqlError> {
        self.expect_keyword("FROM")?;
        let collection = self.collection_path()?;
        let filter = if self.eat_keyword("WHERE") {
            Some(self.boolean()?)
        } else {
            None
        };
        Ok(Delete { collection, filter })
    }

    /// An `UPSERT` command - the documents to write.
    ///
    /// The spellings: `UPSERT INTO c ID 'u1' CONFLICT email VALUES
    /// {email: 'a@b', name: 'alice'}` (one document) and `UPSERT INTO c
    /// CONFLICT email VALUES {ID: 'u1', email: 'a@b'}, {ID: 'u2',
    /// email: 'c@d'}` (many documents, each carrying its id in the
    /// reserved `ID` member).
    fn upsert(&mut self) -> Result<Upsert, HqlError> {
        self.expect_keyword("INTO")?;
        let collection = self.collection_path()?;
        // The single-row form names the id before the conflict target; the
        // multi-row form carries the ids in the objects' `ID` members.
        let doc_id = if self.eat_keyword("ID") {
            Some(self.expression()?)
        } else {
            None
        };
        self.expect_keyword("CONFLICT")?;
        let conflict_field = self.path()?;
        self.expect_keyword("VALUES")?;
        let rows = match doc_id {
            Some(doc_id) => vec![WriteRow {
                doc_id: Some(doc_id),
                values: self.object_literal()?,
            }],
            None => {
                let mut rows = Vec::new();
                loop {
                    rows.push(self.write_row()?);
                    if !self.eat_sym(",") {
                        break;
                    }
                }
                rows
            }
        };
        Ok(Upsert {
            collection,
            conflict_field,
            rows,
        })
    }

    /// A `BATCH` block - the statements' mutations in **one** engine batch.
    ///
    /// The spelling: `BATCH; <statement>; ...; END;` - the statements are
    /// the write statements, and the block ends with `END`.
    fn batch(&mut self) -> Result<Batch, HqlError> {
        self.expect_sym(";")?;
        let mut statements = Vec::new();
        loop {
            while self.eat_sym(";") {}
            if self.at_keyword("END") {
                self.pos += 1;
                break;
            }
            if self.at_eof() {
                return Err(self.error("a `BATCH` block needs an `END`"));
            }
            statements.push(self.statement()?);
            if !self.eat_sym(";") && !self.at_keyword("END") {
                return Err(self.error("two statements need a `;` between them"));
            }
        }
        Ok(Batch { statements })
    }

    /// A `TRAVERSE` command - the reachable set over the query path.
    fn traverse(&mut self) -> Result<Traverse, HqlError> {
        self.expect_keyword("FROM")?;
        let anchor = self.anchor_path("TRAVERSE")?;
        let mut edge = None;
        let mut via = None;
        let mut depth = None;
        let mut direction = Direction::Outgoing;
        loop {
            if self.eat_keyword("EDGE") {
                edge = Some(self.identifier()?);
                continue;
            }
            if self.eat_keyword("VIA") {
                via = Some(self.identifier()?);
                continue;
            }
            if self.eat_keyword("DEPTH") {
                depth = Some(self.integer()?);
                continue;
            }
            if self.eat_keyword("DIR") {
                direction = self.direction()?;
                continue;
            }
            break;
        }
        let filter = if self.eat_keyword("WHERE") {
            Some(self.boolean()?)
        } else {
            None
        };
        let order_by = if self.eat_keyword("ORDER") {
            self.expect_keyword("BY")?;
            self.order_items()?
        } else {
            Vec::new()
        };
        let limit = if self.eat_keyword("LIMIT") {
            Some(self.integer()?)
        } else {
            None
        };
        Ok(Traverse {
            anchor,
            edge,
            via,
            depth,
            direction,
            filter,
            order_by,
            limit,
        })
    }

    /// A `MATCH` command - the node walk with the paths.
    ///
    /// The spelling is `MATCH collection/id` - the anchor is the command's
    /// subject, so there is no `FROM` (the study §3).
    fn match_command(&mut self) -> Result<Match, HqlError> {
        let anchor = self.anchor_path("MATCH")?;
        let mut via = None;
        let mut depth = None;
        let mut limit = None;
        loop {
            if self.eat_keyword("VIA") {
                via = Some(self.identifier()?);
                continue;
            }
            if self.eat_keyword("DEPTH") {
                depth = Some(self.integer()?);
                continue;
            }
            if self.eat_keyword("LIMIT") {
                limit = Some(self.integer()?);
                continue;
            }
            break;
        }
        Ok(Match {
            anchor,
            via,
            depth,
            limit,
        })
    }

    /// A `NEAR` command - the vector KNN.
    fn near(&mut self) -> Result<Near, HqlError> {
        let collection = self.identifier()?;
        self.expect_keyword("FIELD")?;
        let field = self.identifier()?;
        self.expect_keyword("VECTOR")?;
        let vector = self.vector()?;
        if !self.eat_keyword("LIMIT") {
            return Err(self.error("`NEAR` needs a `LIMIT` - the engine's `k` rides it"));
        }
        let k = self.integer()?;
        Ok(Near {
            collection,
            field,
            vector,
            k,
        })
    }

    /// A `HYBRID` command - the text + vector fusion.
    ///
    /// The spelling is `HYBRID c TEXT f 'q' VECTOR g VECTOR [...] LIMIT k`:
    /// the first `VECTOR` names the **field**, the second one carries the
    /// **query vector** (the study §3).
    fn hybrid(&mut self) -> Result<Hybrid, HqlError> {
        let collection = self.identifier()?;
        self.expect_keyword("TEXT")?;
        let text_field = self.identifier()?;
        let text_query = self.factor()?;
        self.expect_keyword("VECTOR")?;
        let vector_field = self.identifier()?;
        self.expect_keyword("VECTOR")?;
        let vector = self.vector()?;
        if !self.eat_keyword("LIMIT") {
            return Err(self.error("`HYBRID` needs a `LIMIT` - the engine's `k` rides it"));
        }
        let k = self.integer()?;
        Ok(Hybrid {
            collection,
            text_field,
            text_query,
            vector_field,
            vector,
            k,
        })
    }

    /// The anchor of a walk - the collection and the document id.
    fn anchor_path(&mut self, command: &str) -> Result<CollectionPath, HqlError> {
        let path = self.collection_path()?;
        if path.quoted || path.segments.len() != 2 {
            return Err(self.error(&format!(
                "a walk needs an anchor - `{command} collection/id`"
            )));
        }
        Ok(path)
    }

    /// The walk's direction.
    fn direction(&mut self) -> Result<Direction, HqlError> {
        if self.eat_keyword("OUTGOING") {
            return Ok(Direction::Outgoing);
        }
        if self.eat_keyword("INCOMING") {
            return Ok(Direction::Incoming);
        }
        if self.eat_keyword("BOTH") {
            return Ok(Direction::Both);
        }
        Err(self.error("the direction is `OUTGOING`, `INCOMING` or `BOTH`"))
    }

    /// The query vector - a bracketed list of constants or a parameter.
    fn vector(&mut self) -> Result<VectorQuery, HqlError> {
        if self.eat_sym("[") {
            let mut items = Vec::new();
            if !self.eat_sym("]") {
                loop {
                    items.push(self.vector_member()?);
                    if !self.eat_sym(",") {
                        break;
                    }
                }
                self.expect_sym("]")?;
            }
            return Ok(VectorQuery::List(items));
        }
        if let Tok::Param(name) = self.peek().clone() {
            self.pos += 1;
            return Ok(VectorQuery::Param(name));
        }
        Err(self.error(
            "the vector is a list of numbers - `VECTOR [0.1, 0.2]` - or a parameter",
        ))
    }

    /// A vector member - a number.
    ///
    /// A literal that is not a number is a parse error. A path or a
    /// parameter parses (the vector is a constant, and the lowering refuses
    /// it with a plan error - the same rule the filter values follow).
    fn vector_member(&mut self) -> Result<Expr, HqlError> {
        let start = self.pos();
        let expr = self.factor()?;
        let number = |value: &crate::document::value::Value| {
            matches!(
                value,
                crate::document::value::Value::Int(_) | crate::document::value::Value::Float(_)
            )
        };
        match &expr {
            Expr::Literal(value) if number(value) => Ok(expr),
            Expr::Neg(inner) if matches!(inner.as_ref(), Expr::Literal(value) if number(value)) => {
                Ok(expr)
            }
            Expr::Path(_) | Expr::Param(_) => Ok(expr),
            _ => Err(super::lexer::error(
                self.src,
                start,
                "a vector member is a number",
            )),
        }
    }

    /// The projection: `*` or the named columns - and the aggregate columns.
    ///
    /// The aggregates are pulled out of the select list: they are the
    /// engine's ops, not expressions over a row, so they never ride the
    /// evaluator.
    fn projection(&mut self) -> Result<(Projection, Vec<AggregateItem>), HqlError> {
        if self.eat_sym("*") {
            return Ok((Projection::All, Vec::new()));
        }
        let mut items = Vec::new();
        let mut aggregates = Vec::new();
        loop {
            if let Some(aggregate) = self.aggregate()? {
                aggregates.push(aggregate);
            } else {
                let expr = self.expression()?;
                let alias = if self.eat_keyword("AS") {
                    Some(self.identifier()?)
                } else {
                    None
                };
                // An expression's output name is its alias (the study §6) - a
                // plain field reference is named by its last segment.
                if alias.is_none() && !matches!(expr, Expr::Path(_)) {
                    return Err(self.error("an expression needs an alias: `AS name`"));
                }
                items.push(SelectItem { expr, alias });
            }
            if !self.eat_sym(",") {
                break;
            }
        }
        Ok((Projection::Items(items), aggregates))
    }

    /// An aggregate column - `COUNT(*)`, `SUM(x)` - or `None` when the
    /// current token does not start one.
    ///
    /// The set is **closed** (the study §13's rule for the functions): a
    /// name outside it is a field, not an aggregate - and a name inside it
    /// without a `(` is a field too (`SELECT count FROM c` reads the
    /// field `count`).
    fn aggregate(&mut self) -> Result<Option<AggregateItem>, HqlError> {
        let Tok::Ident(name) = self.peek().clone() else {
            return Ok(None);
        };
        let name = name.to_lowercase();
        if !matches!(name.as_str(), "count" | "sum" | "avg" | "min" | "max") {
            return Ok(None);
        }
        if !matches!(
            self.tokens.get(self.pos + 1).map(|token| &token.tok),
            Some(Tok::Sym("("))
        ) {
            return Ok(None);
        }
        self.pos += 1;
        self.expect_sym("(")?;
        let op = if name == "count" {
            // #753: `COUNT(DISTINCT field)` is the engine's distinct count
            // (`AggregateOp::CountDistinct`).
            if self.eat_keyword("DISTINCT") {
                if self.eat_sym("*") {
                    return Err(self.error("`COUNT(DISTINCT *)` is not supported - name the field"));
                }
                if matches!(self.peek(), Tok::Sym(")")) {
                    return Err(self.error("`COUNT(DISTINCT field)` needs a field"));
                }
                let field = self.path()?;
                if matches!(self.peek(), Tok::Sym("(")) {
                    return Err(self.error("a nested aggregate is not supported"));
                }
                AggregateOp::CountDistinct(field)
            } else if self.eat_sym("*") {
                AggregateOp::Count
            } else {
                // The engine's count is the **row** count - `COUNT(field)`
                // (the non-null count) is not a shape the engine has.
                return Err(self.error("the engine's `COUNT` counts the rows - `COUNT(*)`"));
            }
        } else {
            let field = self.path()?;
            match name.as_str() {
                "sum" => AggregateOp::Sum(field),
                "avg" => AggregateOp::Avg(field),
                "min" => AggregateOp::Min(field),
                "max" => AggregateOp::Max(field),
                _ => unreachable!("the aggregate set is closed"),
            }
        };
        self.expect_sym(")")?;
        let alias = if self.eat_keyword("AS") {
            Some(self.identifier()?)
        } else {
            None
        };
        Ok(Some(AggregateItem { op, alias }))
    }

    /// The `GROUP BY` fields.
    fn group_fields(&mut self) -> Result<Vec<String>, HqlError> {
        let mut fields = Vec::new();
        loop {
            fields.push(self.path()?);
            if !self.eat_sym(",") {
                break;
            }
        }
        Ok(fields)
    }

    /// The collection path.
    ///
    /// The path model of the study §5: `users` is a collection, `users/u1`
    /// is the point read, `users/u1/orders` is the **nested collection**
    /// path (the full path - the name the nested API builds), and a quoted
    /// identifier names a collection literally (the legacy derived names).
    ///
    /// The segment count decides the meaning: one is a collection, two are
    /// the point read, three or more are the nested collection path - the
    /// same rule the engine's storage uses (a slash-name is one
    /// collection). The legacy derivation is **never** re-interpreted:
    /// `users/u1/orders` is the full path, not `u1/orders`.
    fn collection_path(&mut self) -> Result<CollectionPath, HqlError> {
        if let Tok::Quoted(name) = self.peek().clone() {
            self.pos += 1;
            return Ok(CollectionPath {
                segments: vec![name],
                quoted: true,
            });
        }
        let mut segments = vec![self.identifier()?];
        while self.eat_sym("/") {
            segments.push(self.identifier()?);
        }
        Ok(CollectionPath {
            segments,
            quoted: false,
        })
    }

    /// A boolean expression.
    fn boolean(&mut self) -> Result<BoolExpr, HqlError> {
        let mut left = self.conjunction()?;
        while self.eat_keyword("OR") {
            let right = self.conjunction()?;
            left = BoolExpr::Or(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    /// A conjunction.
    fn conjunction(&mut self) -> Result<BoolExpr, HqlError> {
        let mut left = self.negation()?;
        while self.eat_keyword("AND") {
            let right = self.negation()?;
            left = BoolExpr::And(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    /// A negation.
    fn negation(&mut self) -> Result<BoolExpr, HqlError> {
        if self.eat_keyword("NOT") {
            let inner = self.negation()?;
            return Ok(BoolExpr::Not(Box::new(inner)));
        }
        self.primary()
    }

    /// A primary boolean expression.
    fn primary(&mut self) -> Result<BoolExpr, HqlError> {
        if self.eat_sym("(") {
            let inner = self.boolean()?;
            self.expect_sym(")")?;
            return Ok(inner);
        }
        Ok(BoolExpr::Predicate(self.predicate()?))
    }

    /// A predicate over a field.
    fn predicate(&mut self) -> Result<Predicate, HqlError> {
        let path = self.path()?;
        if matches!(
            self.peek(),
            Tok::Sym("+") | Tok::Sym("-") | Tok::Sym("*") | Tok::Sym("/")
        ) {
            return Err(self.error(
                "the left side of a comparison is a field path - an expression cannot be compared",
            ));
        }
        if self.eat_keyword("IN") {
            let values = self.value_list()?;
            return Ok(Predicate::In {
                path,
                values,
                negated: false,
            });
        }
        if self.at_keyword("NOT") && self.at_keyword_ahead(1, "IN") {
            self.pos += 2;
            let values = self.value_list()?;
            return Ok(Predicate::In {
                path,
                values,
                negated: true,
            });
        }
        if self.eat_keyword("BETWEEN") {
            let lo = self.expression()?;
            self.expect_keyword("AND")?;
            let hi = self.expression()?;
            return Ok(Predicate::Between { path, lo, hi });
        }
        if self.eat_keyword("LIKE") {
            let pattern = self.expression()?;
            return Ok(Predicate::Like { path, pattern });
        }
        if self.eat_keyword("EXISTS") {
            return Ok(Predicate::Exists { path });
        }
        if self.eat_keyword("IS") {
            let negated = self.eat_keyword("NOT");
            self.expect_keyword("NULL")?;
            return Ok(Predicate::IsNull { path, negated });
        }
        if self.eat_keyword("ANY") {
            if self.eat_keyword("OF") {
                let values = self.value_list()?;
                return Ok(Predicate::ArrayAnyOf { path, values });
            }
            self.expect_sym("(")?;
            let mut filters = Vec::new();
            if !self.eat_sym(")") {
                loop {
                    filters.push(self.predicate()?);
                    if !self.eat_sym(",") {
                        break;
                    }
                }
                self.expect_sym(")")?;
            }
            if filters.is_empty() {
                // The clause would be vacuously true and match every doc.
                return Err(self.error("an elemMatch clause needs at least one predicate"));
            }
            return Ok(Predicate::ElemMatch { path, filters });
        }
        if self.eat_keyword("ALL") {
            if self.eat_keyword("OF") {
                let values = self.value_list()?;
                return Ok(Predicate::ArrayAllOf { path, values });
            }
            self.expect_keyword("WHERE")?;
            let op = self.compare_op()?;
            let value = self.expression()?;
            return Ok(Predicate::ArrayAll { path, op, value });
        }
        if self.eat_keyword("CONTAINS") {
            let value = self.expression()?;
            return Ok(Predicate::Compare {
                path,
                op: CompareOp::Contains,
                value,
            });
        }
        if self.eat_keyword("STARTS") {
            self.expect_keyword("WITH")?;
            let value = self.expression()?;
            return Ok(Predicate::Compare {
                path,
                op: CompareOp::StartsWith,
                value,
            });
        }
        if self.eat_keyword("ENDS") {
            self.expect_keyword("WITH")?;
            let value = self.expression()?;
            return Ok(Predicate::Compare {
                path,
                op: CompareOp::EndsWith,
                value,
            });
        }
        let op = self.compare_op()?;
        let value = self.expression()?;
        Ok(Predicate::Compare { path, op, value })
    }

    /// A comparison operator.
    fn compare_op(&mut self) -> Result<CompareOp, HqlError> {
        let op = match self.peek() {
            Tok::Sym("=") | Tok::Sym("==") => CompareOp::Eq,
            Tok::Sym("!=") | Tok::Sym("<>") => CompareOp::Ne,
            Tok::Sym(">") => CompareOp::Gt,
            Tok::Sym(">=") => CompareOp::Gte,
            Tok::Sym("<") => CompareOp::Lt,
            Tok::Sym("<=") => CompareOp::Lte,
            _ => return Err(self.error("expected a comparison operator")),
        };
        self.pos += 1;
        Ok(op)
    }

    /// A dotted field path.
    fn path(&mut self) -> Result<String, HqlError> {
        let mut segments = vec![self.identifier()?];
        while self.eat_sym(".") {
            segments.push(self.identifier()?);
        }
        Ok(segments.join("."))
    }

    /// An identifier - bare or quoted.
    fn identifier(&mut self) -> Result<String, HqlError> {
        match self.peek().clone() {
            Tok::Ident(name) => {
                self.pos += 1;
                Ok(name)
            }
            Tok::Quoted(name) => {
                self.pos += 1;
                Ok(name)
            }
            _ => Err(self.error("expected an identifier")),
        }
    }

    /// A value: an expression over the constants (the study §3.1).
    ///
    /// The grammar: `expression = term (("+"|"-") term)*`,
    /// `term = factor (("*"|"/") factor)*`, and a factor is a literal, a
    /// parameter, a path, a parenthesised expression or a function call.
    fn expression(&mut self) -> Result<Expr, HqlError> {
        let mut left = self.term()?;
        loop {
            let op = if self.eat_sym("+") {
                ArithOp::Add
            } else if self.eat_sym("-") {
                ArithOp::Sub
            } else {
                break;
            };
            let right = self.term()?;
            left = Expr::Binary {
                op,
                lhs: Box::new(left),
                rhs: Box::new(right),
            };
        }
        Ok(left)
    }

    /// A term: the factors joined by `*` and `/`.
    fn term(&mut self) -> Result<Expr, HqlError> {
        let mut left = self.factor()?;
        loop {
            let op = if self.eat_sym("*") {
                ArithOp::Mul
            } else if self.eat_sym("/") {
                ArithOp::Div
            } else {
                break;
            };
            let right = self.factor()?;
            left = Expr::Binary {
                op,
                lhs: Box::new(left),
                rhs: Box::new(right),
            };
        }
        Ok(left)
    }

    /// A factor: the operand of the arithmetic.
    fn factor(&mut self) -> Result<Expr, HqlError> {
        // #756: `CASE WHEN ... THEN ... [ELSE ...] END` - the conditional
        // projection.
        if self.at_keyword("CASE") {
            return self.case_expr();
        }
        if self.eat_sym("-") {
            let inner = self.factor()?;
            return Ok(Expr::Neg(Box::new(inner)));
        }
        if self.eat_sym("(") {
            let inner = self.expression()?;
            self.expect_sym(")")?;
            return Ok(inner);
        }
        match self.peek().clone() {
            Tok::Int(n) => {
                self.pos += 1;
                Ok(Expr::Literal(crate::document::value::Value::Int(n)))
            }
            Tok::Float(f) => {
                self.pos += 1;
                Ok(Expr::Literal(crate::document::value::Value::Float(f)))
            }
            Tok::Str(text) => {
                self.pos += 1;
                Ok(Expr::Literal(crate::document::value::Value::String(text)))
            }
            Tok::Param(name) => {
                self.pos += 1;
                Ok(Expr::Param(name))
            }
            Tok::Ident(name) => {
                let literal = if name.eq_ignore_ascii_case("TRUE") {
                    Some(crate::document::value::Value::Bool(true))
                } else if name.eq_ignore_ascii_case("FALSE") {
                    Some(crate::document::value::Value::Bool(false))
                } else if name.eq_ignore_ascii_case("NULL") {
                    Some(crate::document::value::Value::Null)
                } else {
                    None
                };
                if let Some(value) = literal {
                    self.pos += 1;
                    return Ok(Expr::Literal(value));
                }
                // A function call - the name is checked against the closed set
                // (the study §13).
                if matches!(
                    self.tokens.get(self.pos + 1).map(|token| &token.tok),
                    Some(Tok::Sym("("))
                ) {
                    let name = name.to_lowercase();
                    if !FUNCTIONS.contains(&name.as_str()) {
                        return Err(super::lexer::error(
                            self.src,
                            self.pos(),
                            &format!("unknown function `{name}`"),
                        ));
                    }
                    self.pos += 1;
                    return self.function_call(name);
                }
                Ok(Expr::Path(self.path()?))
            }
            _ => Err(self.error("expected an expression")),
        }
    }

    /// A function call - the name is already known to be in the closed set.
    fn function_call(&mut self, name: String) -> Result<Expr, HqlError> {
        self.expect_sym("(")?;
        let mut args = Vec::new();
        if !self.eat_sym(")") {
            loop {
                args.push(self.expression()?);
                if !self.eat_sym(",") {
                    break;
                }
            }
            self.expect_sym(")")?;
        }
        if name == "concat" || name == "coalesce" {
            if args.len() < 2 {
                return Err(super::lexer::error(
                    self.src,
                    self.pos(),
                    &format!("`{name}` needs at least two arguments"),
                ));
            }
        } else if name == "ifnull" {
            if args.len() != 2 {
                return Err(super::lexer::error(
                    self.src,
                    self.pos(),
                    "`ifnull` needs exactly two arguments",
                ));
            }
        } else if args.len() != 1 {
            return Err(super::lexer::error(
                self.src,
                self.pos(),
                &format!("`{name}` needs exactly one argument"),
            ));
        }
        Ok(Expr::Call { name, args })
    }

    /// #756: `CASE WHEN <cond> THEN <expr> [WHEN ...] [ELSE <expr>] END`.
    ///
    /// The condition is the language's boolean shape (evaluated against the
    /// row, three-valued: an absent field is UNKNOWN and the branch is not
    /// taken). No `ELSE` and no matching arm is absent (the absent-column
    /// rule).
    fn case_expr(&mut self) -> Result<Expr, HqlError> {
        let start = self.pos();
        self.expect_keyword("CASE")?;
        let mut arms = Vec::new();
        while self.eat_keyword("WHEN") {
            let condition = self.boolean()?;
            self.expect_keyword("THEN")?;
            let value = self.expression()?;
            arms.push((condition, value));
        }
        if arms.is_empty() {
            return Err(super::lexer::error(
                self.src,
                start,
                "`CASE` needs at least one `WHEN` branch",
            ));
        }
        let else_expr = if self.eat_keyword("ELSE") {
            Some(Box::new(self.expression()?))
        } else {
            None
        };
        self.expect_keyword("END")?;
        Ok(Expr::Case { arms, else_expr })
    }

    /// A parenthesised list of values.
    fn value_list(&mut self) -> Result<Vec<Expr>, HqlError> {
        self.expect_sym("(")?;
        let mut values = Vec::new();
        if !self.eat_sym(")") {
            loop {
                values.push(self.expression()?);
                if !self.eat_sym(",") {
                    break;
                }
            }
            self.expect_sym(")")?;
        }
        Ok(values)
    }

    /// The `ORDER BY` keys.
    fn order_items(&mut self) -> Result<Vec<OrderItem>, HqlError> {
        let mut items = Vec::new();
        loop {
            let path = self.path()?;
            let ascending = if self.eat_keyword("DESC") {
                false
            } else {
                self.eat_keyword("ASC");
                true
            };
            items.push(OrderItem { path, ascending });
            if !self.eat_sym(",") {
                break;
            }
        }
        Ok(items)
    }

    /// The cursor bounds.
    fn cursor_bounds(&mut self) -> Result<Vec<CursorBound>, HqlError> {
        let mut bounds = Vec::new();
        loop {
            let bound = if self.eat_keyword("AT") {
                CursorBound::At(self.value_list()?)
            } else if self.eat_keyword("AFTER") {
                CursorBound::After(self.value_list()?)
            } else if self.eat_keyword("BEFORE") {
                CursorBound::Before(self.value_list()?)
            } else if self.eat_keyword("TO") {
                CursorBound::To(self.value_list()?)
            } else {
                return Err(self.error("expected a cursor bound: AT, AFTER, BEFORE or TO"));
            };
            bounds.push(bound);
            if !self.eat_sym(",") {
                break;
            }
        }
        Ok(bounds)
    }

    /// A non-negative integer.
    fn integer(&mut self) -> Result<usize, HqlError> {
        match self.peek().clone() {
            Tok::Int(n) if n >= 0 => {
                self.pos += 1;
                Ok(n as usize)
            }
            Tok::Int(_) => Err(self.error("expected a non-negative integer")),
            _ => Err(self.error("expected a non-negative integer")),
        }
    }
}

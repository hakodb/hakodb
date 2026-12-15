//! The lowering: the HQL AST -> the engine's calls.
//!
//! Every lowering is an existing API call - the planner, the index selection,
//! the residual filters, the cursor window and the ordering are the engine's.
//! A shape the engine cannot answer is **refused** with a plan error, never
//! silently re-associated (the study §7).

use crate::document::value::Value;
use crate::query::filter::{array_all_predicate, Filter, FilterGroup, FilterLogic, Operator};
use crate::query::order::OrderBy;
use crate::query::query::{ElemMatch, Query};

use super::ast::*;
use super::eval;
use super::{HqlError, HqlParams};

/// A lowered statement: the engine's query and the output plan.
#[derive(Debug, Clone)]
pub struct Lowered {
    /// The engine's query - the collection path's plan.
    pub query: Query,
    /// The point read, when the statement is one (`FROM collection/id`).
    pub point_read: Option<PointRead>,
    /// The output columns of the statement.
    pub projection: ProjectionPlan,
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
    }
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
    Ok(Lowered {
        query,
        point_read,
        projection: ProjectionPlan { all, columns },
    })
}

/// Lower the collection path: the collection, or the point read (the path
/// model of the study §5).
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
        _ => Err(plan_error(&format!(
            "the path `{}` is not a collection - quote the collection name",
            path.segments.join("/")
        ))),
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
        Expr::Literal(_) | Expr::Param(_) => {}
    }
}

/// Does the expression read a field?
fn contains_path(expr: &Expr) -> bool {
    match expr {
        Expr::Path(_) => true,
        Expr::Neg(inner) => contains_path(inner),
        Expr::Binary { lhs, rhs, .. } => contains_path(lhs) || contains_path(rhs),
        Expr::Call { args, .. } => args.iter().any(contains_path),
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
        Expr::Path(_) | Expr::Literal(_) => {}
    }
    Ok(())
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
fn last_segment(path: &str) -> &str {
    path.rsplit('.').next().unwrap_or(path)
}

/// A plan error - the statement parses but does not lower to an engine call.
fn plan_error(message: &str) -> HqlError {
    HqlError::Plan {
        message: message.to_string(),
    }
}

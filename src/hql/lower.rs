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
use super::{HqlError, HqlParams};

/// A lowered statement: the engine's query and the output plan.
#[derive(Debug, Clone)]
pub struct Lowered {
    /// The engine's query.
    pub query: Query,
    /// The output columns of the statement.
    pub projection: ProjectionPlan,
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
    let collection = lower_collection(&select.collection)?;
    let mut query = Query::new(&collection);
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
                let path = match &item.expr {
                    Expr::Path(path) => path.clone(),
                    _ => return Err(plan_error("unsupported projection")),
                };
                let name = item
                    .alias
                    .clone()
                    .unwrap_or_else(|| last_segment(&path).to_string());
                columns.push(Column {
                    name,
                    expr: item.expr.clone(),
                });
            }
            (false, columns)
        }
    };
    // The engine's projection carries only the field paths - the pushdown is
    // preserved (the study §6).
    query.projection = referenced_paths(&columns);
    Ok(Lowered {
        query,
        projection: ProjectionPlan { all, columns },
    })
}

/// The collection name (the path model of the study §5).
fn lower_collection(path: &CollectionPath) -> Result<String, HqlError> {
    if path.quoted {
        return Ok(path.segments.join("/"));
    }
    match path.segments.len() {
        1 => Ok(path.segments[0].clone()),
        2 => Err(plan_error(
            "the point read (`FROM collection/id`) is not part of this phase - it lands with the projection pushdown",
        )),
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

/// Lower a value: a literal, or a bound parameter.
fn lower_value(expr: &Expr, params: &HqlParams) -> Result<Value, HqlError> {
    match expr {
        Expr::Literal(value) => Ok(value.clone()),
        Expr::Param(name) => params.get(name).cloned().ok_or_else(|| {
            plan_error(&format!("parameter `${name}` was not bound"))
        }),
        Expr::Path(_) => Err(plan_error("a field path cannot be a value here")),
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
fn referenced_paths(columns: &[Column]) -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();
    for column in columns {
        if let Expr::Path(path) = &column.expr {
            if !paths.contains(path) {
                paths.push(path.clone());
            }
        }
    }
    paths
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

//! The HQL expression evaluator - over the projected rows.
//!
//! The expressions are HQL's own (the engine has no expression evaluator):
//! they run **after** the engine's projection, over the fields the
//! projection carried. The comparison rules stay the engine's - an
//! expression never coerces: a non-numeric operand is a runtime error.
//!
//! **An absent field is not a `NULL`.** A field the row does not carry
//! makes the expression **absent** (`None`), and the output column is
//! absent from the row - the same rule a plain field reference follows
//! (the study §10). A stored `NULL` is a value: the arithmetic over it is
//! a runtime error, never a silent `NULL`.

use crate::document::value::Value;
use crate::query::filter::{compare_values, is_presence_op, Filter};

use super::ast::{ArithOp, BoolExpr, Expr, Predicate};
use super::{HqlError, HqlParams};

/// Evaluate an expression over a projected row.
///
/// `None` means the expression read a field the row does not carry.
pub(crate) fn eval(
    expr: &Expr,
    row: &[(String, Value)],
    params: &HqlParams,
) -> Result<Option<Value>, HqlError> {
    match expr {
        Expr::Path(path) => Ok(eval_path(path, row)),
        Expr::Literal(value) => Ok(Some(value.clone())),
        Expr::Param(name) => match params.get(name) {
            Some(value) => Ok(Some(value.clone())),
            None => Err(runtime_error(&format!("parameter `${name}` was not bound"))),
        },
        Expr::Neg(inner) => {
            let value = eval(inner, row, params)?;
            match value {
                Some(value) => Ok(Some(negate(value)?)),
                None => Ok(None),
            }
        }
        Expr::Binary { op, lhs, rhs } => {
            let lhs = eval(lhs, row, params)?;
            let rhs = eval(rhs, row, params)?;
            match (lhs, rhs) {
                (Some(lhs), Some(rhs)) => Ok(Some(binary(*op, lhs, rhs)?)),
                _ => Ok(None),
            }
        }
        // #756: the defaulting functions fall through on an absent value,
        // argument by argument - the first PRESENT value wins (a stored
        // `NULL` is present and is returned as-is). All absent -> absent.
        Expr::Call { name, args } if name == "coalesce" || name == "ifnull" => {
            for arg in args {
                match eval(arg, row, params)? {
                    Some(value) => return Ok(Some(value)),
                    None => continue,
                }
            }
            // All absent: the column is absent.
            Ok(None)
        }
        Expr::Call { name, args } => {
            let mut values = Vec::with_capacity(args.len());
            for arg in args {
                match eval(arg, row, params)? {
                    Some(value) => values.push(value),
                    None => return Ok(None),
                }
            }
            Ok(Some(call(name, &values)?))
        }
        // #756: the conditional projection. The first arm whose condition
        // is TRUE wins, and only that arm's value evaluates (short-circuit);
        // no arm and no `ELSE` is absent.
        Expr::Case { arms, else_expr } => {
            for (condition, value) in arms {
                if condition_truth(condition, row, params)? == Truth::True {
                    return eval(value, row, params);
                }
            }
            match else_expr {
                Some(else_value) => eval(else_value, row, params),
                None => Ok(None),
            }
        }
    }
}

/// #756: the truth value of a `CASE WHEN` condition over a projected row.
///
/// Three-valued like the engine's filters: a predicate over a field the row
/// does not carry is UNKNOWN (the branch is not taken), and a presence
/// predicate decides on the absence itself.
fn condition_truth(
    expr: &BoolExpr,
    row: &[(String, Value)],
    params: &HqlParams,
) -> Result<Truth, HqlError> {
    match expr {
        BoolExpr::And(lhs, rhs) => {
            let a = condition_truth(lhs, row, params)?;
            let b = condition_truth(rhs, row, params)?;
            Ok(all_of([a, b].into_iter()))
        }
        BoolExpr::Or(lhs, rhs) => {
            let a = condition_truth(lhs, row, params)?;
            let b = condition_truth(rhs, row, params)?;
            Ok(any_of([a, b].into_iter()))
        }
        BoolExpr::Not(inner) => Ok(match condition_truth(inner, row, params)? {
            Truth::True => Truth::False,
            Truth::False => Truth::True,
            Truth::Unknown => Truth::Unknown,
        }),
        BoolExpr::Predicate(predicate) => predicate_truth(predicate, row, params),
    }
}

/// The truth value of one HQL predicate over a projected row.
fn predicate_truth(
    predicate: &Predicate,
    row: &[(String, Value)],
    params: &HqlParams,
) -> Result<Truth, HqlError> {
    use super::ast::CompareOp;
    let op = |c: CompareOp| match c {
        CompareOp::Eq => crate::query::filter::Operator::Eq,
        CompareOp::Ne => crate::query::filter::Operator::Ne,
        CompareOp::Gt => crate::query::filter::Operator::Gt,
        CompareOp::Gte => crate::query::filter::Operator::Gte,
        CompareOp::Lt => crate::query::filter::Operator::Lt,
        CompareOp::Lte => crate::query::filter::Operator::Lte,
        CompareOp::Contains => crate::query::filter::Operator::Contains,
        CompareOp::StartsWith => crate::query::filter::Operator::StartsWith,
        CompareOp::EndsWith => crate::query::filter::Operator::EndsWith,
    };
    let value_of = |path: &str| eval_path(path, row);
    match predicate {
        Predicate::Compare { path, op: cmp, value } => {
            let right = eval(value, row, params)?;
            match (value_of(path), right) {
                (Some(left), Some(right)) => Ok(bool_truth(compare_values(&left, &op(*cmp), &right))),
                _ => Ok(Truth::Unknown),
            }
        }
        Predicate::In { path, values, negated } => {
            let mut list = Vec::with_capacity(values.len());
            for v in values {
                match eval(v, row, params)? {
                    Some(v) => list.push(v),
                    None => return Ok(Truth::Unknown),
                }
            }
            let Some(left) = value_of(path) else { return Ok(Truth::Unknown) };
            let held = list
                .iter()
                .any(|item| compare_values(&left, &crate::query::filter::Operator::Eq, item));
            Ok(bool_truth(if *negated { !held } else { held }))
        }
        Predicate::Between { path, lo, hi } => {
            let (Some(left), Some(lo), Some(hi)) =
                (value_of(path), eval(lo, row, params)?, eval(hi, row, params)?)
            else {
                return Ok(Truth::Unknown);
            };
            let held = compare_values(&left, &crate::query::filter::Operator::Gte, &lo)
                && compare_values(&left, &crate::query::filter::Operator::Lte, &hi);
            Ok(bool_truth(held))
        }
        Predicate::Like { path, pattern } => {
            let Some(pattern) = eval(pattern, row, params)? else { return Ok(Truth::Unknown) };
            match value_of(path) {
                Some(left) => Ok(bool_truth(compare_values(
                    &left,
                    &crate::query::filter::Operator::Like,
                    &pattern,
                ))),
                None => Ok(Truth::Unknown),
            }
        }
        Predicate::Exists { path } => Ok(bool_truth(value_of(path).is_some())),
        Predicate::IsNull { path, negated } => match value_of(path) {
            Some(value) => Ok(bool_truth(compare_values(
                &value,
                &if *negated {
                    crate::query::filter::Operator::IsNotNull
                } else {
                    crate::query::filter::Operator::IsNull
                },
                &Value::Null,
            ))),
            None => Ok(Truth::Unknown),
        },
        // The element shapes need the array machinery; a projected row's
        // fields are plain values here. Refuse them loudly (never guess).
        _ => Err(runtime_error(
            "an element shape cannot sit in a CASE condition",
        )),
    }
}

fn bool_truth(held: bool) -> Truth {
    if held {
        Truth::True
    } else {
        Truth::False
    }
}

/// The value at a dotted path of a projected row.
///
/// The engine's projection keeps the **top-level** field with the requested
/// sub-paths pruned, so the path is resolved from the top-level field down.
pub(crate) fn eval_path(path: &str, row: &[(String, Value)]) -> Option<Value> {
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

/// The `HAVING` filter over the **groups** - the lowered form of the
/// clause's boolean expression.
///
/// The engine has no filter over the groups, so the language lowers the
/// clause itself: the predicates are the engine's `Filter`s (the engine's
/// comparison semantics) and the boolean shape is the language's own.
#[derive(Debug, Clone)]
pub enum HavingPlan {
    /// Every term must hold.
    All(Vec<HavingPlan>),
    /// At least one term must hold.
    Any(Vec<HavingPlan>),
    /// The term must not hold.
    Not(Box<HavingPlan>),
    /// The engine's filters - every one must hold.
    Filters(Vec<Filter>),
}

/// The truth value of a `HAVING` predicate over a group's row.
///
/// The three-valued logic is SQL's: a predicate over a column the row does
/// not carry is **UNKNOWN**, and a group satisfies the `HAVING` only when
/// the predicate is **true**.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Truth {
    /// The predicate holds.
    True,
    /// The predicate does not hold.
    False,
    /// The predicate read a column the row does not carry.
    Unknown,
}

/// Does the group's row satisfy the `HAVING`?
///
/// Only a **true** predicate satisfies the clause: an unknown one (a column
/// the row does not carry) does not.
pub(crate) fn having_matches(expr: &HavingPlan, row: &[(String, Value)]) -> bool {
    having_truth(expr, row) == Truth::True
}

/// The truth value of the `HAVING` over the group's row.
fn having_truth(expr: &HavingPlan, row: &[(String, Value)]) -> Truth {
    match expr {
        HavingPlan::All(terms) => all_of(terms.iter().map(|term| having_truth(term, row))),
        HavingPlan::Any(terms) => any_of(terms.iter().map(|term| having_truth(term, row))),
        HavingPlan::Not(inner) => match having_truth(inner, row) {
            Truth::True => Truth::False,
            Truth::False => Truth::True,
            Truth::Unknown => Truth::Unknown,
        },
        HavingPlan::Filters(filters) => {
            all_of(filters.iter().map(|filter| filter_truth(filter, row)))
        }
    }
}

/// The truth value of the terms that must **all** hold.
fn all_of(truths: impl Iterator<Item = Truth>) -> Truth {
    let mut unknown = false;
    for truth in truths {
        match truth {
            Truth::False => return Truth::False,
            Truth::Unknown => unknown = true,
            Truth::True => {}
        }
    }
    if unknown {
        Truth::Unknown
    } else {
        Truth::True
    }
}

/// The truth value of the terms of which **at least one** must hold.
fn any_of(truths: impl Iterator<Item = Truth>) -> Truth {
    let mut unknown = false;
    for truth in truths {
        match truth {
            Truth::True => return Truth::True,
            Truth::Unknown => unknown = true,
            Truth::False => {}
        }
    }
    if unknown {
        Truth::Unknown
    } else {
        Truth::False
    }
}

/// The truth value of one engine filter over a group's row.
///
/// The row's columns are **flat** (the group key's last segment, the
/// aggregate's output name), so the filter's field is the column's name.
/// A column the row does not carry is **UNKNOWN** - except the presence
/// predicates, which decide on the absence itself (the engine's rule).
fn filter_truth(filter: &Filter, row: &[(String, Value)]) -> Truth {
    match row.iter().find(|(name, _)| name == &filter.field) {
        Some((_, value)) => {
            if compare_values(value, &filter.op, &filter.value) {
                Truth::True
            } else {
                Truth::False
            }
        }
        None if is_presence_op(&filter.op) => Truth::False,
        None => Truth::Unknown,
    }
}

/// The columns the `HAVING` names.
pub(crate) fn having_fields(expr: &HavingPlan, out: &mut Vec<String>) {
    match expr {
        HavingPlan::All(terms) | HavingPlan::Any(terms) => {
            for term in terms {
                having_fields(term, out);
            }
        }
        HavingPlan::Not(inner) => having_fields(inner, out),
        HavingPlan::Filters(filters) => {
            for filter in filters {
                out.push(filter.field.clone());
            }
        }
    }
}

/// The arithmetic over the numeric values.
fn binary(op: ArithOp, lhs: Value, rhs: Value) -> Result<Value, HqlError> {
    match (&lhs, &rhs) {
        (Value::Int(a), Value::Int(b)) => int_binary(op, *a, *b),
        (Value::Int(a), Value::Float(b)) => float_binary(op, *a as f64, *b),
        (Value::Float(a), Value::Int(b)) => float_binary(op, *a, *b as f64),
        (Value::Float(a), Value::Float(b)) => float_binary(op, *a, *b),
        _ => Err(runtime_error(&format!(
            "cannot {} `{}` and `{}`",
            op.word(),
            type_name(&lhs),
            type_name(&rhs)
        ))),
    }
}

/// The arithmetic over two integers - `Int op Int` stays an `Int`, except
/// the division, which is a `Float`.
fn int_binary(op: ArithOp, a: i64, b: i64) -> Result<Value, HqlError> {
    match op {
        ArithOp::Add => a.checked_add(b).map(Value::Int).ok_or_else(overflow),
        ArithOp::Sub => a.checked_sub(b).map(Value::Int).ok_or_else(overflow),
        ArithOp::Mul => a.checked_mul(b).map(Value::Int).ok_or_else(overflow),
        ArithOp::Div => {
            if b == 0 {
                return Err(runtime_error("cannot divide by zero"));
            }
            Ok(Value::Float(a as f64 / b as f64))
        }
    }
}

/// The arithmetic over two floats.
fn float_binary(op: ArithOp, a: f64, b: f64) -> Result<Value, HqlError> {
    Ok(Value::Float(match op {
        ArithOp::Add => a + b,
        ArithOp::Sub => a - b,
        ArithOp::Mul => a * b,
        ArithOp::Div => a / b,
    }))
}

/// The unary minus.
fn negate(value: Value) -> Result<Value, HqlError> {
    match value {
        Value::Int(a) => a.checked_neg().map(Value::Int).ok_or_else(overflow),
        Value::Float(a) => Ok(Value::Float(-a)),
        other => Err(runtime_error(&format!(
            "cannot negate `{}`",
            type_name(&other)
        ))),
    }
}

/// The built-in functions - the set is closed and pure (the parser refuses
/// an unknown name, so the fallthrough is a guard, never a panic).
fn call(name: &str, args: &[Value]) -> Result<Value, HqlError> {
    match name {
        "lower" => Ok(Value::String(one_string(args, name)?.to_lowercase())),
        "upper" => Ok(Value::String(one_string(args, name)?.to_uppercase())),
        "length" => Ok(Value::Int(length(args, name)?)),
        "concat" => {
            let mut out = String::new();
            for arg in args {
                match arg {
                    Value::String(text) => out.push_str(text),
                    other => {
                        return Err(wrong_type("concat", "a string", other));
                    }
                }
            }
            Ok(Value::String(out))
        }
        "abs" => Ok(match one_number(args, name)? {
            Value::Int(a) => Value::Int(a.checked_abs().ok_or_else(overflow)?),
            Value::Float(a) => Value::Float(a.abs()),
            other => return Err(wrong_type("abs", "a number", &other)),
        }),
        "round" => Ok(match one_number(args, name)? {
            Value::Int(a) => Value::Int(a),
            Value::Float(a) => Value::Float(a.round()),
            other => return Err(wrong_type("round", "a number", &other)),
        }),
        "floor" => Ok(match one_number(args, name)? {
            Value::Int(a) => Value::Int(a),
            Value::Float(a) => Value::Float(a.floor()),
            other => return Err(wrong_type("floor", "a number", &other)),
        }),
        "ceil" => Ok(match one_number(args, name)? {
            Value::Int(a) => Value::Int(a),
            Value::Float(a) => Value::Float(a.ceil()),
            other => return Err(wrong_type("ceil", "a number", &other)),
        }),
        "timestamp" => {
            let text = one_string(args, name)?;
            Ok(Value::Timestamp(parse_timestamp(text)?))
        }
        other => Err(runtime_error(&format!("unknown function `{other}`"))),
    }
}

/// The one string argument of a function.
fn one_string<'a>(args: &'a [Value], name: &str) -> Result<&'a str, HqlError> {
    match args.first() {
        Some(Value::String(text)) => Ok(text),
        Some(other) => Err(wrong_type(name, "a string", other)),
        None => Err(runtime_error(&format!("`{name}` needs an argument"))),
    }
}

/// The one numeric argument of a function.
fn one_number(args: &[Value], name: &str) -> Result<Value, HqlError> {
    match args.first() {
        Some(value @ (Value::Int(_) | Value::Float(_))) => Ok(value.clone()),
        Some(other) => Err(wrong_type(name, "a number", other)),
        None => Err(runtime_error(&format!("`{name}` needs an argument"))),
    }
}

/// The length of a string (in characters) or of an array.
fn length(args: &[Value], name: &str) -> Result<i64, HqlError> {
    match args.first() {
        Some(Value::String(text)) => Ok(text.chars().count() as i64),
        Some(Value::Array(items)) => Ok(items.len() as i64),
        Some(other) => Err(wrong_type(name, "a string or an array", other)),
        None => Err(runtime_error(&format!("`{name}` needs an argument"))),
    }
}

/// Parse an ISO-8601 timestamp into the epoch microseconds.
///
/// The accepted form: `YYYY-MM-DDTHH:MM:SS[.fraction][Z|+HH:MM|-HH:MM]`.
/// The zone is **required** - a local time without one is ambiguous, and a
/// silent guess is a wrong answer. The fraction is truncated to the
/// microseconds.
fn parse_timestamp(text: &str) -> Result<i64, HqlError> {
    let fail = |what: &str| -> HqlError {
        runtime_error(&format!(
            "`{text}` is not an ISO-8601 timestamp: {what}"
        ))
    };
    let (date, time) = text
        .split_once('T')
        .ok_or_else(|| fail("the date and the time are separated by `T`"))?;
    let mut date_parts = date.split('-');
    let year: i64 = date_parts
        .next()
        .and_then(|part| part.parse().ok())
        .ok_or_else(|| fail("the year is not a number"))?;
    let month: i64 = date_parts
        .next()
        .and_then(|part| part.parse().ok())
        .ok_or_else(|| fail("the month is not a number"))?;
    let day: i64 = date_parts
        .next()
        .and_then(|part| part.parse().ok())
        .ok_or_else(|| fail("the day is not a number"))?;
    if date_parts.next().is_some() {
        return Err(fail("the date has too many parts"));
    }
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return Err(fail("the month or the day is out of range"));
    }
    let (time, zone) = split_zone(time).ok_or_else(|| fail("the time zone is missing"))?;
    let offset = zone_offset(zone).ok_or_else(|| fail("the time zone is not `Z` or `+HH:MM`"))?;
    let (clock, fraction) = match time.split_once('.') {
        Some((clock, fraction)) => (clock, fraction),
        None => (time, ""),
    };
    let mut clock_parts = clock.split(':');
    let hour: i64 = clock_parts
        .next()
        .and_then(|part| part.parse().ok())
        .ok_or_else(|| fail("the hour is not a number"))?;
    let minute: i64 = clock_parts
        .next()
        .and_then(|part| part.parse().ok())
        .ok_or_else(|| fail("the minute is not a number"))?;
    let second: i64 = clock_parts
        .next()
        .and_then(|part| part.parse().ok())
        .ok_or_else(|| fail("the second is not a number"))?;
    if clock_parts.next().is_some() {
        return Err(fail("the time has too many parts"));
    }
    if hour > 23 || minute > 59 || second > 60 {
        return Err(fail("the time is out of range"));
    }
    let micros = if fraction.is_empty() {
        0
    } else {
        if !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(fail("the fraction is not a number"));
        }
        let padded = format!("{fraction:0<6}");
        padded[..6]
            .parse::<i64>()
            .map_err(|_| fail("the fraction is not a number"))?
    };
    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + hour * 3_600 + minute * 60 + second - offset;
    Ok(seconds * 1_000_000 + micros)
}

/// Split the time from its zone.
fn split_zone(time: &str) -> Option<(&str, &str)> {
    if let Some(stripped) = time.strip_suffix('Z') {
        return Some((stripped, "Z"));
    }
    if let Some(stripped) = time.strip_suffix('z') {
        return Some((stripped, "Z"));
    }
    // The clock carries neither a `+` nor a `-`, so the last one is the zone.
    let index = time.rfind(['+', '-'])?;
    Some((&time[..index], &time[index..]))
}

/// The offset of a time zone, in seconds.
fn zone_offset(zone: &str) -> Option<i64> {
    if zone == "Z" {
        return Some(0);
    }
    let sign = match zone.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let (hours, minutes) = zone[1..].split_once(':')?;
    let hours: i64 = hours.parse().ok()?;
    let minutes: i64 = minutes.parse().ok()?;
    if hours > 23 || minutes > 59 {
        return None;
    }
    Some(sign * (hours * 3_600 + minutes * 60))
}

/// The days since the Unix epoch of a civil date.
///
/// Howard Hinnant's `days_from_civil` - the era-based form, valid for every
/// year (including the ones before the epoch).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_of_year = (month + 9) % 12;
    let day_of_year = (153 * month_of_year + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The name of a value's type - the error messages name the operand.
fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "Null",
        Value::Bool(_) => "Bool",
        Value::Int(_) => "Int",
        Value::Float(_) => "Float",
        Value::String(_) => "String",
        Value::Binary(_) => "Binary",
        Value::BlobLink { .. } => "BlobLink",
        Value::Reference { .. } => "Reference",
        Value::Timestamp(_) => "Timestamp",
        Value::ServerTimestamp => "ServerTimestamp",
        Value::Map(_) => "Map",
        Value::Array(_) => "Array",
    }
}

/// The error of a function that got the wrong type.
fn wrong_type(name: &str, want: &str, value: &Value) -> HqlError {
    runtime_error(&format!(
        "`{name}` needs {want}, got `{}`",
        type_name(value)
    ))
}

/// The overflow of an integer operation.
fn overflow() -> HqlError {
    runtime_error("the integer arithmetic overflowed")
}

/// A runtime error - the evaluator's own.
pub(crate) fn runtime_error(message: &str) -> HqlError {
    HqlError::Runtime {
        message: message.to_string(),
        engine: None,
    }
}

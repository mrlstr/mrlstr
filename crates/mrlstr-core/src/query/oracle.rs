//! Independent in-memory Filter and ordering oracle.
use super::{Filter, GroupBy, Leaf, Op, SortDir, SortKey, compile};
use crate::{Error, Field, FieldType, IndexedItem, document::normalize_created};
use serde_json::Value;
use std::{cmp::Ordering, collections::BTreeSet};

pub(super) fn value(item: &IndexedItem, name: &str) -> Value {
    match name {
        "title" => Value::String(item.title.clone()),
        "created" => Value::String(item.created_instant.clone()),
        "sort" => Value::String(item.sort.clone()),
        "done" => item.done.map_or(Value::Null, Value::Bool),
        _ => serde_json::from_str::<Value>(&item.fields_json)
            .ok()
            .and_then(|v| v.get(name).cloned())
            .unwrap_or(Value::Null),
    }
}

pub(super) fn group_value(item: &IndexedItem, group: &GroupBy) -> Value {
    let mut v = value(item, &group.field);
    if group.field == "created"
        && let Value::String(s) = &mut v
    {
        s.truncate(10);
    }
    v
}

/// Evaluate a Filter using two-valued absent semantics.
///
/// # Errors
/// Returns [`Error::Validation`] for unknown references, incompatible operators,
/// malformed operands, or AST limits. Corpus-dependent choice validation belongs
/// to [`super::items`], which has the complete snapshot.
pub fn matches(
    filter: &Filter,
    item: &IndexedItem,
    fields: &[Field],
    completable: bool,
) -> Result<bool, Error> {
    compile::validate_shape(filter, 1, &mut 0)?;
    validate(filter, fields, completable)?;
    evaluate(filter, item, fields)
}

fn validate(filter: &Filter, fields: &[Field], completable: bool) -> Result<(), Error> {
    match filter {
        Filter::And { and: children } | Filter::Or { or: children } => {
            for child in children {
                validate(child, fields, completable)?;
            }
            Ok(())
        }
        Filter::Not { not } => validate(not, fields, completable),
        Filter::Leaf(leaf) => {
            let r = compile::reference(fields, completable, &leaf.field)
                .ok_or_else(|| compile::invalid(&leaf.field, leaf.op.name()))?;
            compile::validate_leaf(leaf, r)
        }
    }
}

fn evaluate(filter: &Filter, item: &IndexedItem, fields: &[Field]) -> Result<bool, Error> {
    match filter {
        Filter::And { and } => {
            for child in and {
                if !evaluate(child, item, fields)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        Filter::Or { or } => {
            for child in or {
                if evaluate(child, item, fields)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        Filter::Not { not } => Ok(!evaluate(not, item, fields)?),
        Filter::Leaf(leaf) => leaf_matches(leaf, item, fields),
    }
}

fn leaf_matches(leaf: &Leaf, item: &IndexedItem, fields: &[Field]) -> Result<bool, Error> {
    let actual = value(item, &leaf.field);
    let secret = fields
        .iter()
        .find(|f| f.key == leaf.field)
        .is_some_and(|f| f.secret);
    let present = if secret {
        actual
            .get("present")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    } else {
        !actual.is_null() && !actual.as_array().is_some_and(Vec::is_empty)
    };
    if leaf.op == Op::IsSet {
        return Ok(present);
    }
    if leaf.op == Op::IsEmpty {
        return Ok(!present);
    }
    if actual.is_null() {
        return Ok(false);
    }
    let mut operands = compile::operands(leaf)
        .into_iter()
        .cloned()
        .collect::<Vec<_>>();
    if leaf.field == "created" {
        for v in &mut operands {
            *v = Value::String(normalize_created(
                v.as_str()
                    .ok_or_else(|| compile::invalid(&leaf.field, leaf.op.name()))?,
            )?);
        }
    }
    let operand = operands.first().unwrap_or(&Value::Null);
    let equal = |v: &Value| scalar_cmp(&actual, v, false) == Ordering::Equal;
    Ok(match leaf.op {
        Op::Eq => equal(operand),
        Op::Ne => !equal(operand),
        Op::In => operands.iter().any(equal),
        Op::Lt => scalar_cmp(&actual, operand, false) == Ordering::Less,
        Op::Lte => scalar_cmp(&actual, operand, false) != Ordering::Greater,
        Op::Gt => scalar_cmp(&actual, operand, false) == Ordering::Greater,
        Op::Gte => scalar_cmp(&actual, operand, false) != Ordering::Less,
        Op::Contains | Op::StartsWith => {
            let haystack = actual
                .as_str()
                .unwrap_or("")
                .split('\0')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            let raw_needle = operand.as_str().unwrap_or("");
            let needle = raw_needle
                .split('\0')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            // SQLite LIKE stops at NUL, including before our appended wildcard.
            if raw_needle.contains('\0') {
                if leaf.op == Op::Contains {
                    haystack.ends_with(&needle)
                } else {
                    haystack == needle
                }
            } else if leaf.op == Op::Contains {
                haystack.contains(&needle)
            } else {
                haystack.starts_with(&needle)
            }
        }
        Op::Has | Op::HasAny => actual
            .as_array()
            .is_some_and(|a| operands.iter().any(|v| a.contains(v))),
        Op::HasAll => {
            let distinct = operands
                .iter()
                .filter_map(Value::as_str)
                .collect::<BTreeSet<_>>();
            actual.as_array().is_some_and(|a| {
                distinct
                    .iter()
                    .all(|s| a.iter().any(|v| v.as_str() == Some(s)))
            })
        }
        Op::IsSet | Op::IsEmpty => unreachable!(),
    })
}

pub(super) fn scalar_cmp(a: &Value, b: &Value, nocase: bool) -> Ordering {
    match (a, b) {
        (Value::Null, Value::Null) => Ordering::Equal,
        (Value::Null, _) => Ordering::Greater,
        (_, Value::Null) => Ordering::Less,
        (Value::String(a), Value::String(b)) if nocase => a
            .bytes()
            .take_while(|v| *v != 0)
            .map(|v| v.to_ascii_lowercase())
            .cmp(
                b.bytes()
                    .take_while(|v| *v != 0)
                    .map(|v| v.to_ascii_lowercase()),
            )
            // SQLite NOCASE stops at NUL, then breaks equal prefixes by byte length.
            .then_with(|| a.len().cmp(&b.len())),
        (Value::String(a), Value::String(b)) => a.cmp(b),
        (Value::Bool(a), Value::Bool(b)) => a.cmp(b),
        (Value::Number(a), Value::Number(b)) => a
            .as_f64()
            .unwrap_or_default()
            .partial_cmp(&b.as_f64().unwrap_or_default())
            .unwrap_or(Ordering::Equal),
        _ => Ordering::Equal,
    }
}

fn component(
    name: &str,
    dir: SortDir,
    group: bool,
    a: &IndexedItem,
    b: &IndexedItem,
    fields: &[Field],
) -> Ordering {
    let mut av = if group {
        group_value(
            a,
            &GroupBy {
                field: name.into(),
                dir,
            },
        )
    } else {
        value(a, name)
    };
    let mut bv = if group {
        group_value(
            b,
            &GroupBy {
                field: name.into(),
                dir,
            },
        )
    } else {
        value(b, name)
    };
    if av.is_null() || bv.is_null() {
        return scalar_cmp(&av, &bv, false);
    }
    let field = fields.iter().find(|f| f.key == name);
    let rank = if let Some(f) = field.filter(|f| f.field_type == FieldType::Select) {
        compile::choices(f)
            .ok()
            .flatten()
            .map_or(Ordering::Equal, |choices| {
                let position = |v: &Value| {
                    choices
                        .iter()
                        .position(|s| Some(*s) == v.as_str())
                        .unwrap_or(choices.len())
                };
                position(&av).cmp(&position(&bv))
            })
    } else {
        Ordering::Equal
    };
    let nocase = name == "title"
        || name == "parent"
        || field.is_some_and(|f| {
            matches!(
                f.field_type,
                FieldType::Text | FieldType::Url | FieldType::Select
            )
        });
    if nocase {
        for value in [&mut av, &mut bv] {
            if let Value::String(text) = value {
                text.truncate(super::text::prefix(text, 256).len());
            }
        }
    }
    let result = rank.then_with(|| scalar_cmp(&av, &bv, nocase));
    if dir == SortDir::Desc {
        result.reverse()
    } else {
        result
    }
}

/// Compare Items by Group, requested Sort, manual order, then identity.
///
/// Text compares its UTF-8-boundary 256-byte prefix with ASCII case folding;
/// absent is last in both directions. Callers
/// should validate the ordering through [`super::items`] before using it.
pub fn compare(
    sort: &[SortKey],
    group_by: Option<&GroupBy>,
    a: &IndexedItem,
    b: &IndexedItem,
    fields: &[Field],
) -> Ordering {
    if let Some(group) = group_by {
        let order = component(&group.field, group.dir, true, a, b, fields);
        if order != Ordering::Equal {
            return order;
        }
    }
    for sort in sort {
        let order = component(&sort.field, sort.dir, false, a, b, fields);
        if order != Ordering::Equal {
            return order;
        }
    }
    a.sort.cmp(&b.sort).then_with(|| a.id.cmp(&b.id))
}

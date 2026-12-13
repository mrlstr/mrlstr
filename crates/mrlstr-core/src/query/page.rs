//! Snapshot paging, Read refill, and whole-set Group counts.
use super::{
    Group, GroupsOmitted, QueryPage, QueryRequest, QueryRow, SortDir,
    compile::{Compiled, Schema},
    cursor, oracle,
};
use crate::{
    Actor, Error, Grant, IndexedItem, PathRule, Space, crud,
    index::{self, IndexReader},
};
use rusqlite::{Connection, params_from_iter, types::Value as SqlValue};
use serde_json::Value;
use std::cmp::Ordering;

/// Query one List using the Actor's bound Grant.
///
/// # Errors
/// Returns [`Error::Permission`] without a path for an unbound Grant,
/// [`Error::NotFound`] for a missing indexed List or Space,
/// [`Error::Validation`] for invalid requests or Cursors,
/// [`Error::Io`] when obtaining Cursor nonce entropy fails, and index errors.
#[expect(
    clippy::needless_pass_by_value,
    reason = "The public request is an owned API boundary for Agent clients."
)]
pub fn items(
    reader: &IndexReader,
    space: &Space,
    request: QueryRequest,
    actor: &Actor,
    grant: &Grant,
) -> Result<QueryPage, Error> {
    crud::bind(space, actor, grant)?;
    let space = grant.space_id().to_string();
    reader.read(|connection| {
        let schema = Schema::load(connection, &space, &request.list.to_string())?;
        let compiled = Compiled::new(connection, grant, &schema, &request, &space)?;
        let aad = cursor::aad(&space, &request)?;
        let mut anchor = if let Some(token) = &request.cursor {
            let values = cursor::open(reader.cursor_secret(), &aad, token)?;
            if values.len() != compiled.order.len() {
                return Err(cursor::invalid());
            }
            Some(values)
        } else {
            None
        };
        let (groups, groups_omitted) = groups(connection, &compiled, &schema, &request, grant)?;
        let limit = usize::try_from(request.limit.unwrap_or(100))
            .map_err(|_| Error::Validation("invalid limit".into()))?;
        let cap = limit.saturating_mul(20).clamp(500, 10_000);
        let mut rows = Vec::with_capacity(limit);
        let mut examined = 0;
        let mut exhausted = false;
        // A Cursor on an empty Page would reveal that hidden Items exist.
        while rows.len() < limit && (rows.is_empty() || examined < cap) {
            let mut batch = (limit - rows.len()).max(100);
            if !rows.is_empty() {
                batch = batch.min(cap - examined);
            }
            let fetched = fetch(connection, &compiled, anchor.as_deref(), batch + 1)?;
            if fetched.is_empty() {
                exhausted = true;
                break;
            }
            let fetched_len = fetched.len();
            let mut last = None;
            let mut consumed = 0;
            for item in fetched.into_iter().take(batch) {
                if rows.len() == limit || (!rows.is_empty() && examined >= cap) {
                    break;
                }
                examined += 1;
                consumed += 1;
                last = Some(item.id);
                if crud::readable(grant, &item.path)? {
                    let group_key = request
                        .group_by
                        .as_ref()
                        .map(|g| oracle::group_value(&item, g))
                        .filter(|v| !v.is_null());
                    rows.push(QueryRow { item, group_key });
                }
            }
            if let Some(id) = last {
                anchor = compiled.values(connection, &id.to_string())?;
            }
            if consumed == fetched_len && fetched_len <= batch {
                exhausted = true;
                break;
            }
        }
        let next_cursor = if exhausted {
            None
        } else {
            anchor
                .as_ref()
                .map(|values| cursor::seal(reader.cursor_secret(), &aad, values))
                .transpose()?
        };
        Ok(QueryPage {
            rows,
            next_cursor,
            groups,
            groups_omitted,
            state: index::state(connection, grant.space_id())?,
        })
    })
}

fn fetch(
    connection: &Connection,
    compiled: &Compiled,
    anchor: Option<&[Value]>,
    limit: usize,
) -> Result<Vec<IndexedItem>, Error> {
    let mut params = compiled.params.clone();
    let after = anchor
        .map(|values| compiled.after(values, &mut params))
        .transpose()?
        .unwrap_or_else(|| "1".into());
    params.push(SqlValue::Integer(
        i64::try_from(limit).map_err(|_| Error::Validation("invalid limit".into()))?,
    ));
    let sql = format!(
        "SELECT items.* FROM {} WHERE {} AND ({after}) ORDER BY {} LIMIT ?{}",
        compiled.from,
        compiled.filter,
        compiled.order_sql(),
        params.len()
    );
    index::item_rows(connection, &sql, params_from_iter(params))
}

fn groups(
    connection: &Connection,
    compiled: &Compiled,
    schema: &Schema,
    request: &QueryRequest,
    grant: &Grant,
) -> Result<(Option<Vec<Group>>, Option<GroupsOmitted>), Error> {
    let Some(group) = &request.group_by else {
        return Ok((None, Some(GroupsOmitted::NotRequested)));
    };
    let Some(expr) = &compiled.group else {
        return Ok((None, Some(GroupsOmitted::NotRequested)));
    };
    let default = grant.rules() == PathRule::defaults(grant.level())
        || grant.rules().len() == 1
            && grant.rules()[0].pattern == "**"
            && grant.rules()[0].level == crate::RuleLevel::Write;
    let mut counts = std::collections::BTreeMap::<String, (Value, u64)>::new();
    if default {
        let sql = format!(
            "SELECT {expr} AS value,count(*) AS count FROM {} WHERE {} GROUP BY {expr}",
            compiled.from, compiled.filter
        );
        for row in index::logical_query(
            connection,
            &sql,
            params_from_iter(&compiled.params[..compiled.group_params]),
        )? {
            let mut value = row.get("value").cloned().unwrap_or(Value::Null);
            let r = schema.field(&group.field, "group_by")?;
            if r.kind == crate::FieldType::Checkbox && !value.is_null() {
                value = Value::Bool(value.as_i64() == Some(1));
            }
            let count = row
                .get("count")
                .and_then(Value::as_u64)
                .ok_or_else(|| Error::Validation("invalid group count".into()))?;
            counts.insert(serde_json::to_string(&value)?, (value, count));
        }
    } else {
        let mut anchor = None;
        let mut examined = 0;
        loop {
            let rows = fetch(connection, compiled, anchor.as_deref(), 1_000)?;
            let fetched_len = rows.len();
            let mut last = None;
            for item in rows {
                examined += 1;
                last = Some(item.id);
                if crud::readable(grant, &item.path)? {
                    let value = oracle::group_value(&item, group);
                    let entry = counts
                        .entry(serde_json::to_string(&value)?)
                        .or_insert((value, 0));
                    entry.1 += 1;
                }
                // Omission must not reveal a wholly denied filtered set.
                if examined > 10_000 && !counts.is_empty() {
                    return Ok((None, Some(GroupsOmitted::ScanCapExceeded)));
                }
            }
            if fetched_len < 1_000 {
                break;
            }
            if let Some(id) = last {
                anchor = compiled.values(connection, &id.to_string())?;
            }
        }
    }
    let mut result = counts
        .into_values()
        .map(|(value, count)| Group {
            key: (!value.is_null()).then_some(value),
            count,
        })
        .collect::<Vec<_>>();
    let field = schema.fields.iter().find(|f| f.key == group.field);
    let choices = field.map(super::compile::choices).transpose()?.flatten();
    result.sort_by(|a, b| {
        let av = a.key.as_ref().unwrap_or(&Value::Null);
        let bv = b.key.as_ref().unwrap_or(&Value::Null);
        if av.is_null() || bv.is_null() {
            return oracle::scalar_cmp(av, bv, false);
        }
        let rank = choices.as_ref().map_or(Ordering::Equal, |choices| {
            oracle::choice_rank(choices, av).cmp(&oracle::choice_rank(choices, bv))
        });
        let order = rank.then_with(|| oracle::scalar_cmp(av, bv, true));
        if group.dir == SortDir::Desc {
            order.reverse()
        } else {
            order
        }
    });
    Ok((Some(result), None))
}

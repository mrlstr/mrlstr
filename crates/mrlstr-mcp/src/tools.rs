//! The read, write, Context, and digest tool bodies. Every body receives a
//! Space or List the dispatcher already resolved under the session's Grant
//! and shapes core's answer into the tool contract's payload.

use std::{collections::BTreeMap, time::Duration};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use mrlstr_core::{
    AgentSession, ChangeKind, ContextEntry, Error, FieldValue, HistoryQuery, Item, ItemInput,
    ItemPatch, Kind, List, ListInput, context, history, item, list, manifest::Field,
};
use rmcp::model::JsonObject;
use serde_json::{Map, Value, json};
use ulid::Ulid;

use crate::{
    dispatch::{
        Context, Reach, batch, field_json, item_json, list_json, optional_str, parse_ulid,
        refuse_secret_writes, required, required_str,
    },
    error::{Access, ToolError, map},
    onboarding,
};

/// `query_items` page size when none is given.
pub const PAGE_DEFAULT: usize = 100;
/// Largest `query_items` page.
pub const PAGE_MAX: usize = 500;
/// Longest Context value, in bytes.
pub const CONTEXT_VALUE_MAX: usize = 64 * 1024;
/// `context_list` preview length, in characters.
pub const PREVIEW_CHARS: usize = 200;
/// Default `get_digest` byte budget when `max_tokens` is absent.
const DIGEST_DEFAULT_BYTES: usize = 32 * 1024;
/// Bytes per token the digest budget assumes.
const BYTES_PER_TOKEN: usize = 4;
/// Commits examined per `get_digest` call.
const DIGEST_LOG_LIMIT: usize = 200;

fn read_error(error: &Error, reach: &Reach<'_>) -> ToolError {
    map(error, Access::Read, Some(reach.grant))
}

fn write_error(error: &Error, reach: &Reach<'_>) -> ToolError {
    map(error, Access::Write, Some(reach.grant))
}

/// `get_onboarding`: the `mrlstr:onboarding` text and its version.
pub fn get_onboarding() -> Value {
    json!({ "prompt": onboarding::PROMPT, "version": onboarding::VERSION })
}

/// `get_list`: the `list_lists` entry plus Item count and last Commit.
pub fn get_list(
    session: &AgentSession,
    reach: &Reach<'_>,
    list: &List,
) -> Result<Value, ToolError> {
    let items = item::all(&reach.space, list.manifest.id, session.actor(), reach.grant)
        .map_err(|error| read_error(&error, reach))?;
    let page = history::log(
        &reach.space,
        &HistoryQuery {
            list: Some(list.manifest.id),
            limit: 1,
            ..HistoryQuery::default()
        },
        session.actor(),
        reach.grant,
    )
    .map_err(|error| read_error(&error, reach))?;
    let mut object = object_of(list_json(list));
    object.insert("item_count".into(), items.len().into());
    object.insert(
        "last_commit".into(),
        page.entries.first().map_or(Value::Null, |entry| {
            json!({ "oid": entry.oid.as_str(), "when": entry.when, "subject": entry.subject })
        }),
    );
    Ok(Value::Object(object))
}

/// `get_item`.
pub fn get_item(
    session: &AgentSession,
    reach: &Reach<'_>,
    list: &List,
    id: Ulid,
) -> Result<Value, ToolError> {
    let item = item::get(
        &reach.space,
        list.manifest.id,
        id,
        session.actor(),
        reach.grant,
    )
    .map_err(|error| read_error(&error, reach))?;
    Ok(item_json(&item, list))
}

/// `query_items` over `item::all`, ordered by sort key then ULID, with an
/// opaque cursor. Filters and sorts arrive with the index-backed query.
pub fn query_items(
    session: &AgentSession,
    reach: &Reach<'_>,
    list: &List,
    args: &JsonObject,
) -> Result<Value, ToolError> {
    if args.get("filter").is_some_and(|v| !v.is_null())
        || args.get("sort").is_some_and(|v| !v.is_null())
    {
        return Err(
            ToolError::validation("filter and sort are not accepted yet")
                .hint("filters arrive in M2"),
        );
    }
    let limit = page_limit(args)?;
    let after = match optional_str(args, "cursor")? {
        Some(cursor) => Some(decode_cursor(cursor, list.manifest.id)?),
        None => None,
    };
    let mut items = item::all(&reach.space, list.manifest.id, session.actor(), reach.grant)
        .map_err(|error| read_error(&error, reach))?;
    items.sort_by(|a, b| a.sort.cmp(&b.sort).then(a.id.cmp(&b.id)));
    let start = after.map_or(0, |(sort, id)| {
        items.partition_point(|item| (item.sort.as_str(), item.id) <= (sort.as_str(), id))
    });
    let page: Vec<&Item> = items.iter().skip(start).take(limit).collect();
    let next = (start + page.len() < items.len())
        .then(|| {
            page.last()
                .map(|last| encode_cursor(list.manifest.id, &last.sort, last.id))
        })
        .flatten();
    Ok(json!({
        "items": page.iter().map(|item| item_json(item, list)).collect::<Vec<_>>(),
        "next_cursor": next,
    }))
}

fn page_limit(args: &JsonObject) -> Result<usize, ToolError> {
    match args.get("limit") {
        None | Some(Value::Null) => Ok(PAGE_DEFAULT),
        Some(value) => value
            .as_u64()
            .and_then(|limit| usize::try_from(limit).ok())
            .filter(|limit| (1..=PAGE_MAX).contains(limit))
            .ok_or_else(|| ToolError::validation(format!("limit must be 1 to {PAGE_MAX}"))),
    }
}

fn encode_cursor(list: Ulid, sort: &str, id: Ulid) -> String {
    URL_SAFE_NO_PAD.encode(format!("{list}\n{sort}\n{id}"))
}

/// A cursor names the List it came from; one from another List is rejected
/// instead of silently paging the wrong List.
fn decode_cursor(cursor: &str, list: Ulid) -> Result<(String, Ulid), ToolError> {
    let bad = || ToolError::validation("cursor is not valid for this List");
    let bytes = URL_SAFE_NO_PAD.decode(cursor).map_err(|_| bad())?;
    let text = String::from_utf8(bytes).map_err(|_| bad())?;
    let mut parts = text.split('\n');
    let (Some(list_part), Some(sort), Some(id), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(bad());
    };
    if Ulid::from_string(list_part).ok() != Some(list) {
        return Err(bad());
    }
    let id = Ulid::from_string(id).map_err(|_| bad())?;
    Ok((sort.to_owned(), id))
}

/// `add_items`.
pub fn add_items(
    session: &AgentSession,
    reach: &Reach<'_>,
    list: &List,
    args: &JsonObject,
) -> Result<Value, ToolError> {
    let mut inputs = Vec::new();
    for entry in batch(args, "items")? {
        let object = entry_object(entry)?;
        let fields = fields_object(object)?;
        if let Some(fields) = fields {
            refuse_secret_writes(list, fields)?;
        }
        inputs.push(ItemInput {
            title: object_str(object, "title")?
                .ok_or_else(|| ToolError::validation("title is required"))?
                .to_owned(),
            done: object_bool(object, "done")?,
            parent: object_str(object, "parent")?.map(parse_ulid).transpose()?,
            fields: fields
                .map(|fields| parse_fields(list, fields))
                .transpose()?
                .unwrap_or_default(),
            body: object_str(object, "body")?.unwrap_or_default().to_owned(),
        });
    }
    let result = item::add(
        &reach.space,
        list.manifest.id,
        inputs,
        session.actor(),
        reach.grant,
    )
    .map_err(|error| write_error(&error, reach))?;
    Ok(json!({
        "batch": result.batch.to_string(),
        "commit": last_commit(&result.commits),
        "items": result.value.iter().map(|item| json!({ "id": item.id.to_string(), "title": item.title })).collect::<Vec<_>>(),
    }))
}

/// `update_items`; `null` clears `done` or a Field.
pub fn update_items(
    session: &AgentSession,
    reach: &Reach<'_>,
    list: &List,
    args: &JsonObject,
) -> Result<Value, ToolError> {
    let mut patches = Vec::new();
    for entry in batch(args, "patches")? {
        let object = entry_object(entry)?;
        let mut patch = ItemPatch::new(parse_ulid(
            object_str(object, "id")?.ok_or_else(|| ToolError::validation("id is required"))?,
        )?);
        patch.title = object_str(object, "title")?.map(str::to_owned);
        patch.body = object_str(object, "body")?.map(str::to_owned);
        patch.sort = object_str(object, "sort")?.map(str::to_owned);
        patch.done = match object.get("done") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(Value::Bool(done)) => Some(Some(*done)),
            Some(_) => return Err(ToolError::validation("done must be a boolean or null")),
        };
        if let Some(fields) = fields_object(object)? {
            refuse_secret_writes(list, fields)?;
            for (key, value) in fields {
                let field = declared(list, key)?;
                let parsed = if value.is_null() {
                    None
                } else {
                    Some(parse_field(field, value.clone())?)
                };
                patch.fields.insert(key.clone(), parsed);
            }
        }
        patches.push(patch);
    }
    let result = item::update(
        &reach.space,
        list.manifest.id,
        patches,
        session.actor(),
        reach.grant,
    )
    .map_err(|error| write_error(&error, reach))?;
    Ok(json!({
        "batch": result.batch.to_string(),
        "commit": last_commit(&result.commits),
        "items": result.value.iter().map(|item| item_json(item, list)).collect::<Vec<_>>(),
    }))
}

/// `delete_items`; `CONFIRMATION_REQUIRED` comes from core's Writer.
pub fn delete_items(
    session: &AgentSession,
    reach: &Reach<'_>,
    list: &List,
    args: &JsonObject,
) -> Result<Value, ToolError> {
    let ids = batch(args, "ids")?
        .iter()
        .map(|id| parse_ulid(id.as_str().unwrap_or_default()))
        .collect::<Result<Vec<_>, _>>()?;
    let result = item::delete(
        &reach.space,
        list.manifest.id,
        &ids,
        session.actor(),
        reach.grant,
    )
    .map_err(|error| write_error(&error, reach))?;
    Ok(json!({
        "batch": result.batch.to_string(),
        "commit": last_commit(&result.commits),
        "deleted": ids.len(),
    }))
}

/// `create_list`.
pub fn create_list(
    session: &AgentSession,
    reach: &Reach<'_>,
    args: &JsonObject,
) -> Result<Value, ToolError> {
    let kind: Kind = serde_json::from_value(required(args, "kind")?.clone())
        .map_err(|_| ToolError::validation("kind must be checklist, table, kanban, or cards"))?;
    let fields: Vec<Field> = match args.get("fields") {
        None | Some(Value::Null) => Vec::new(),
        Some(value) => serde_json::from_value(value.clone())
            .map_err(|_| ToolError::validation("fields must be Field definitions"))?,
    };
    let input = ListInput {
        name: required_str(args, "name")?.to_owned(),
        kind,
        completable: object_bool(args, "completable")?.unwrap_or(false),
        fields,
        commit_template: None,
    };
    let result = list::create(&reach.space, input, session.actor(), reach.grant)
        .map_err(|error| write_error(&error, reach))?;
    Ok(json!({
        "batch": result.batch.to_string(),
        "commit": last_commit(&result.commits),
        "list": { "id": result.value.manifest.id.to_string(), "slug": result.value.slug },
    }))
}

/// `context_get`; absent or expired is `NOT_FOUND`.
pub fn context_get(
    session: &AgentSession,
    reach: &Reach<'_>,
    key: &str,
) -> Result<Value, ToolError> {
    let entry = context::get(&reach.space, key, session.actor(), reach.grant)
        .map_err(|error| read_error(&error, reach))?
        .ok_or_else(ToolError::not_found)?;
    Ok(entry_json(&entry, true))
}

/// `context_set` with a TTL of 1 to 90 days, default 7.
pub fn context_set(
    session: &AgentSession,
    reach: &Reach<'_>,
    args: &JsonObject,
) -> Result<Value, ToolError> {
    let key = required_str(args, "key")?;
    let value = required_str(args, "value")?;
    if value.len() > CONTEXT_VALUE_MAX {
        return Err(ToolError::validation("value must be at most 64 KiB"));
    }
    let ttl = match args.get("ttl_days") {
        None | Some(Value::Null) => None,
        Some(days) => Some(
            days.as_u64()
                .filter(|days| (1..=90).contains(days))
                .map(|days| Duration::from_secs(days * 24 * 60 * 60))
                .ok_or_else(|| ToolError::validation("ttl_days must be 1 to 90"))?,
        ),
    };
    let result = context::set(&reach.space, key, value, ttl, session.actor(), reach.grant)
        .map_err(|error| write_error(&error, reach))?;
    Ok(json!({
        "batch": result.batch.to_string(),
        "commit": last_commit(&result.commits),
        "entry": entry_json(&result.value, true),
    }))
}

/// `context_list`: every live Entry with a 200-character preview.
pub fn context_list(session: &AgentSession, reach: &Reach<'_>) -> Result<Value, ToolError> {
    let entries = context::all(&reach.space, session.actor(), reach.grant)
        .map_err(|error| read_error(&error, reach))?;
    Ok(json!({
        "entries": entries.iter().map(|entry| entry_json(entry, false)).collect::<Vec<_>>(),
    }))
}

/// `context_delete`; never asks for confirmation.
pub fn context_delete(
    session: &AgentSession,
    reach: &Reach<'_>,
    key: &str,
) -> Result<Value, ToolError> {
    let result = context::delete(&reach.space, &[key], session.actor(), reach.grant)
        .map_err(|error| write_error(&error, reach))?;
    Ok(json!({
        "batch": result.batch.to_string(),
        "commit": last_commit(&result.commits),
    }))
}

fn entry_json(entry: &ContextEntry, full: bool) -> Value {
    let mut object = Map::new();
    object.insert("key".into(), entry.key.as_str().into());
    if full {
        object.insert("value".into(), entry.value.clone().into());
    } else {
        let preview: String = entry.value.chars().take(PREVIEW_CHARS).collect();
        object.insert("preview".into(), preview.into());
    }
    object.insert("author".into(), entry.author.to_string().into());
    object.insert("updated".into(), entry.updated.to_string().into());
    if let Some(expires) = entry.expires {
        object.insert("expires".into(), expires.to_string().into());
    }
    Value::Object(object)
}

/// Parsed `get_digest` arguments.
struct DigestArgs {
    since: Option<jiff::Timestamp>,
    budget: usize,
    /// Page `before` this Commit (`None` for the newest page), skipping the
    /// first `skip` changes of the page's first Commit: both halves of a
    /// `cursor`.
    before: Option<mrlstr_core::Oid>,
    skip: usize,
}

fn digest_args(args: &JsonObject) -> Result<DigestArgs, ToolError> {
    let since = match optional_str(args, "since")? {
        Some(text) => Some(
            text.parse::<jiff::Timestamp>()
                .map_err(|_| ToolError::validation("since must be an RFC 3339 timestamp"))?,
        ),
        None => None,
    };
    let budget = match args.get("max_tokens") {
        None | Some(Value::Null) => DIGEST_DEFAULT_BYTES,
        Some(value) => value
            .as_u64()
            .filter(|tokens| *tokens >= 1)
            .and_then(|tokens| usize::try_from(tokens).ok())
            .map(|tokens| tokens.saturating_mul(BYTES_PER_TOKEN))
            .ok_or_else(|| ToolError::validation("max_tokens must be a positive integer"))?,
    };
    let (before, skip) = match optional_str(args, "cursor")? {
        Some(cursor) => {
            let bad = || ToolError::validation("cursor is not a digest cursor");
            let (oid, skip) = cursor.split_once(':').ok_or_else(bad)?;
            let before = if oid.is_empty() {
                None
            } else {
                Some(mrlstr_core::Oid::parse(oid).map_err(|_| bad())?)
            };
            (before, skip.parse::<usize>().map_err(|_| bad())?)
        }
        None => (None, 0),
    };
    Ok(DigestArgs {
        since,
        budget,
        before,
        skip,
    })
}

/// `changed` entries within the byte budget, whether they were cut short,
/// and the cursor to continue from.
struct Changes {
    entries: Vec<Value>,
    truncated: bool,
    cursor: Option<String>,
}

fn digest_changes(
    session: &AgentSession,
    reach: &Reach<'_>,
    lists: &[List],
    args: &DigestArgs,
) -> Result<Changes, ToolError> {
    let page = history::log(
        &reach.space,
        &HistoryQuery {
            limit: DIGEST_LOG_LIMIT,
            before: args.before.clone(),
            ..HistoryQuery::default()
        },
        session.actor(),
        reach.grant,
    )
    .map_err(|error| match error {
        // A well-formed cursor naming no Commit is still a bad cursor.
        Error::NotFound if args.before.is_some() => {
            ToolError::validation("cursor is not a digest cursor")
        }
        other => read_error(&other, reach),
    })?;
    let mut changes = Changes {
        entries: Vec::new(),
        truncated: false,
        cursor: None,
    };
    let mut used = 0usize;
    let mut skip = args.skip;
    // The `before` that makes a page start at the current Commit: the
    // previous entry, or this page's own `before` for its first entry.
    let mut before_current = args.before.clone();
    for entry in &page.entries {
        // Author times need not decrease along first parents, so an entry
        // older than `since` is skipped, not treated as the end.
        let too_old = args.since.is_some_and(|since| {
            entry
                .when
                .parse::<jiff::Timestamp>()
                .is_ok_and(|when| when < since)
        });
        let mut emitted = 0usize;
        for path in &entry.paths {
            if too_old {
                break;
            }
            let Some((list, item)) = item_ref(lists, &path.path) else {
                continue;
            };
            if skip > 0 {
                skip -= 1;
                emitted += 1;
                continue;
            }
            let change = change_json(session, reach, list, item, path, entry);
            let size = change.to_string().len();
            if used + size > args.budget {
                if changes.entries.is_empty() {
                    return Err(ToolError::validation(
                        "max_tokens is too small for one change",
                    ));
                }
                changes.truncated = true;
                changes.cursor = Some(cursor_text(before_current.as_ref(), emitted));
                return Ok(changes);
            }
            used += size;
            emitted += 1;
            changes.entries.push(change);
        }
        skip = 0;
        before_current = Some(entry.oid.clone());
    }
    if let Some(next) = page.next_before {
        changes.truncated = true;
        changes.cursor = Some(cursor_text(Some(&next), 0));
    }
    Ok(changes)
}

fn cursor_text(before: Option<&mrlstr_core::Oid>, skip: usize) -> String {
    format!("{}:{skip}", before.map_or("", mrlstr_core::Oid::as_str))
}
fn change_json(
    session: &AgentSession,
    reach: &Reach<'_>,
    list: &List,
    item: Ulid,
    path: &mrlstr_core::PathChange,
    entry: &mrlstr_core::HistoryEntry,
) -> Value {
    let op = match path.kind {
        ChangeKind::Added => "add",
        ChangeKind::Deleted => "delete",
        ChangeKind::Modified | ChangeKind::Renamed { .. } => "update",
    };
    let title = (path.kind != ChangeKind::Deleted)
        .then(|| {
            item::get(
                &reach.space,
                list.manifest.id,
                item,
                session.actor(),
                reach.grant,
            )
            .ok()
        })
        .flatten()
        .map(|item| item.title);
    let mut change = Map::new();
    change.insert("list".into(), list.manifest.id.to_string().into());
    change.insert("item".into(), item.to_string().into());
    if let Some(title) = title {
        change.insert("title".into(), title.into());
    }
    change.insert("op".into(), op.into());
    change.insert("when".into(), entry.when.clone().into());
    change.insert(
        "actor".into(),
        entry.actor.map_or(
            Value::Null,
            |actor| json!({ "kind": actor.kind().to_string(), "id": actor.ulid().to_string() }),
        ),
    );
    Value::Object(change)
}

/// `get_digest`: readable Lists with counts, recent changes under the
/// Grant, live Context keys, and a byte budget derived from `max_tokens`.
pub fn get_digest(
    session: &AgentSession,
    reach: &Reach<'_>,
    args: &JsonObject,
) -> Result<Value, ToolError> {
    let args = digest_args(args)?;
    let lists = list::all(&reach.space, session.actor(), reach.grant)
        .map_err(|error| read_error(&error, reach))?;
    let mut list_entries = Vec::new();
    for list in &lists {
        let count = item::all(&reach.space, list.manifest.id, session.actor(), reach.grant)
            .map_err(|error| read_error(&error, reach))?
            .len();
        list_entries.push(json!({
            "id": list.manifest.id.to_string(),
            "name": list.manifest.name,
            "item_count": count,
        }));
    }
    let changes = digest_changes(session, reach, &lists, &args)?;
    let context = context::all(&reach.space, session.actor(), reach.grant)
        .map_err(|error| read_error(&error, reach))?;
    let mut object = Map::new();
    object.insert("lists".into(), list_entries.into());
    object.insert("changed".into(), changes.entries.into());
    object.insert(
        "context".into(),
        context
            .iter()
            .map(|entry| {
                json!({ "key": entry.key.as_str(), "expires": entry.expires.map(|e| e.to_string()) })
            })
            .collect::<Vec<_>>()
            .into(),
    );
    object.insert("open_proposals".into(), 0.into());
    object.insert("truncated".into(), changes.truncated.into());
    if let Some(cursor) = changes.cursor {
        object.insert("cursor".into(), cursor.into());
    }
    Ok(Value::Object(object))
}

/// The List and Item a `lists/<slug>/items/<ulid>.md` path names, when the
/// List is one the Agent may see.
fn item_ref<'a>(lists: &'a [List], path: &str) -> Option<(&'a List, Ulid)> {
    let rest = path.strip_prefix("lists/")?;
    let (slug, rest) = rest.split_once("/items/")?;
    let id = Ulid::from_string(rest.strip_suffix(".md")?).ok()?;
    lists
        .iter()
        .find(|list| list.slug == slug)
        .map(|list| (list, id))
}

/// The schema part of `get_list`, for `mrlstr://list/{id}/schema`.
pub fn list_schema(list: &List) -> Value {
    json!({
        "id": list.manifest.id.to_string(),
        "name": list.manifest.name,
        "kind": serde_json::to_value(list.manifest.kind).unwrap_or(Value::Null),
        "completable": list.manifest.completable || list.manifest.kind == Kind::Checklist,
        "fields": list.manifest.fields.iter().map(field_json).collect::<Vec<_>>(),
    })
}

fn last_commit(commits: &[mrlstr_core::Oid]) -> Value {
    commits
        .last()
        .map_or(Value::Null, |oid| oid.as_str().into())
}

fn object_of(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(object) => object,
        _ => Map::new(),
    }
}

/// `fields` must be an object when present; anything else is refused
/// before any Item is built, so a malformed entry writes nothing.
fn fields_object(object: &JsonObject) -> Result<Option<&JsonObject>, ToolError> {
    match object.get("fields") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(fields)) => Ok(Some(fields)),
        Some(_) => Err(ToolError::validation("fields must be an object")),
    }
}

fn entry_object(entry: &Value) -> Result<&JsonObject, ToolError> {
    entry
        .as_object()
        .ok_or_else(|| ToolError::validation("each entry must be an object"))
}

fn object_str<'a>(object: &'a JsonObject, key: &str) -> Result<Option<&'a str>, ToolError> {
    optional_str(object, key)
}

fn object_bool(object: &JsonObject, key: &str) -> Result<Option<bool>, ToolError> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(flag)) => Ok(Some(*flag)),
        Some(_) => Err(ToolError::validation(format!("{key} must be a boolean"))),
    }
}

fn declared<'a>(list: &'a List, key: &str) -> Result<&'a Field, ToolError> {
    list.manifest
        .fields
        .iter()
        .find(|field| field.key == key)
        .ok_or_else(|| ToolError::validation(format!("unknown Field {key:?}")))
}

fn parse_field(field: &Field, value: Value) -> Result<FieldValue, ToolError> {
    FieldValue::from_json(value, field).map_err(|error| map(&error, Access::Write, None))
}

fn parse_fields(
    list: &List,
    fields: &JsonObject,
) -> Result<BTreeMap<String, FieldValue>, ToolError> {
    let mut parsed = BTreeMap::new();
    for (key, value) in fields {
        if value.is_null() {
            continue;
        }
        parsed.insert(
            key.clone(),
            parse_field(declared(list, key)?, value.clone())?,
        );
    }
    Ok(parsed)
}

/// `{space, list}` for a `mrlstr://...` URI's payload, so a resource read
/// shares the tool bodies exactly.
pub fn resource(context: &Context, session: &AgentSession, uri: &str) -> Result<Value, ToolError> {
    let Some(rest) = uri.strip_prefix("mrlstr://") else {
        return Err(ToolError::not_found());
    };
    let parts: Vec<&str> = rest.split('/').collect();
    match parts.as_slice() {
        ["spaces"] => context.list_spaces(session),
        ["space", id, "lists"] => {
            let reach = context.reach(session, &json!(id))?;
            let lists = list::all(&reach.space, session.actor(), reach.grant)
                .map_err(|error| read_error(&error, &reach))?;
            Ok(json!({ "lists": lists.iter().map(list_json).collect::<Vec<_>>() }))
        }
        ["list", id, "schema"] => {
            let (_, list) = context.locate(session, &json!(id))?;
            Ok(list_schema(&list))
        }
        ["space", id, "context"] => {
            let reach = context.reach(session, &json!(id))?;
            context_list(session, &reach)
        }
        ["space", id, "digest"] => {
            let reach = context.reach(session, &json!(id))?;
            get_digest(session, &reach, &JsonObject::new())
        }
        _ => Err(ToolError::not_found()),
    }
}

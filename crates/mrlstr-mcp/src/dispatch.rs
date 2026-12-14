//! The tool dispatch boundary: session to Actor and Grants, Space and List
//! addressing, deny-only pre-checks, error mapping, and output shaping.
//!
//! Everything here is a client of core. The dispatcher never constructs a
//! `Grant`, never opens `grants.db`, and never passes `None` to
//! `space::open`: every Space reach goes through `session.grant_for(id)`.

use std::sync::Arc;

use mrlstr_core::{
    Actor, AgentSession, AuditEvent, Error, Field, FieldValue, Grant, GrantLevel, Item, List,
    RuleLevel, Space, SpaceSummary,
    agents::{AgentInput, Agents},
    list,
    profile::Profile,
    space,
};
use rmcp::model::JsonObject;
use serde_json::{Map, Value, json};
use ulid::Ulid;

use crate::{
    error::{Access, ToolError, map},
    tools,
};

/// Largest `items`, `patches`, or `ids` batch one call may carry.
pub const BATCH_MAX: usize = 500;

/// Tools that need no session.
pub const PAIRING_TOOLS: [&str; 2] = ["pair_request", "pair_complete"];

/// What the handlers share: the Profile, the Agent store, the profile
/// directory name `pair_complete` and `whoami` return, and the instance
/// lock, so a blocking tool body still running after the server stops keeps
/// a second server from starting under it.
#[derive(Debug)]
pub struct Context {
    /// The Profile every Space is opened through.
    pub profile: Arc<Profile>,
    /// The Agent store, for pairing, liveness, and Audit Events.
    pub agents: Arc<Agents>,
    /// The Profile directory name; never a path.
    pub profile_name: String,
    /// `mcp.lock`; `None` only for a server that took no lock (stdio).
    pub lock: Option<Arc<std::fs::File>>,
}

/// The outcome of a tool call: a JSON payload or a mapped error.
pub type ToolResult = Result<Value, ToolError>;

/// A Space the session may reach, with the Grant that reaches it.
#[derive(Debug)]
pub struct Reach<'a> {
    /// The opened Space.
    pub space: Space,
    /// The session's Grant for it; `space` was opened with this Grant.
    pub grant: &'a Grant,
    /// The Space's display name, for messages the Agent may already know.
    pub summary: SpaceSummary,
}

impl Context {
    /// Dispatch one tool call for `session`, or for no session when the tool
    /// is a pairing tool. The tool name has already been matched against the
    /// registry; an unknown name is a protocol error, not a tool error.
    pub fn call(
        &self,
        tool: &str,
        session: Option<&AgentSession>,
        args: &JsonObject,
    ) -> ToolResult {
        if PAIRING_TOOLS.contains(&tool) {
            return self.pairing(tool, args);
        }
        let Some(session) = session else {
            return Err(ToolError::new("NOT_PAIRED", "not paired"));
        };
        // Paused and revoked are rechecked right before any core call.
        let result = self
            .agents
            .ensure_live(session)
            .map_err(|error| map(&error, Access::Read, None))
            .and_then(|()| self.dispatch(tool, session, args));
        if let Err(error) = &result {
            let event = AuditEvent {
                agent: Some(session.agent_id()),
                tool: Some(tool.to_owned()),
                ..AuditEvent::now(error.code)
            };
            // An Audit write failure must not change the Agent's answer.
            let _ = self.agents.record(event);
        }
        result
    }

    fn dispatch(&self, tool: &str, session: &AgentSession, args: &JsonObject) -> ToolResult {
        match tool {
            "whoami" => Ok(self.whoami(session)),
            "get_onboarding" => Ok(tools::get_onboarding()),
            "list_spaces" => self.list_spaces(session),
            "list_lists" => {
                let reach = self.reach(session, required(args, "space")?)?;
                let lists = list::all(&reach.space, session.actor(), reach.grant)
                    .map_err(|error| map(&error, Access::Read, Some(reach.grant)))?;
                Ok(json!({ "lists": lists.iter().map(list_json).collect::<Vec<_>>() }))
            }
            "get_list" => {
                let (reach, list) = self.locate(session, required(args, "list")?)?;
                tools::get_list(session, &reach, &list)
            }
            "query_items" => {
                let (reach, list) = self.locate(session, required(args, "list")?)?;
                tools::query_items(session, &reach, &list, args)
            }
            "get_item" => {
                let (reach, list) = self.locate(session, required(args, "list")?)?;
                let id = parse_ulid(required_str(args, "id")?)?;
                tools::get_item(session, &reach, &list, id)
            }
            "add_items" => {
                let (reach, list) = self.locate_writable(session, required(args, "list")?)?;
                tools::add_items(session, &reach, &list, args)
            }
            "update_items" => {
                let (reach, list) = self.locate_writable(session, required(args, "list")?)?;
                tools::update_items(session, &reach, &list, args)
            }
            "delete_items" => {
                let (reach, list) = self.locate_writable(session, required(args, "list")?)?;
                tools::delete_items(session, &reach, &list, args)
            }
            "create_list" => {
                let reach = self.reach_writable(session, required(args, "space")?)?;
                required_str(args, "name")?;
                required_str(args, "kind")?;
                tools::create_list(session, &reach, args)
            }
            "get_digest" => {
                let reach = self.reach(session, required(args, "space")?)?;
                tools::get_digest(session, &reach, args)
            }
            "context_list" => {
                let reach = self.reach(session, required(args, "space")?)?;
                tools::context_list(session, &reach)
            }
            "context_get" => {
                let reach = self.reach(session, required(args, "space")?)?;
                let key = required_str(args, "key")?;
                context_key(key)?;
                tools::context_get(session, &reach, key)
            }
            "context_set" => {
                let reach = self.reach_writable(session, required(args, "space")?)?;
                context_key(required_str(args, "key")?)?;
                tools::context_set(session, &reach, args)
            }
            "context_delete" => {
                let reach = self.reach_writable(session, required(args, "space")?)?;
                let key = required_str(args, "key")?;
                context_key(key)?;
                tools::context_delete(session, &reach, key)
            }
            _ => Err(ToolError::internal()),
        }
    }

    /// Resolve a `mrlstr://` resource URI through the same addressing and
    /// Grant checks as the tools; unknown URIs are `NOT_FOUND`.
    pub fn read_resource(&self, session: Option<&AgentSession>, uri: &str) -> ToolResult {
        let Some(session) = session else {
            return Err(ToolError::new("NOT_PAIRED", "not paired"));
        };
        self.agents
            .ensure_live(session)
            .map_err(|error| map(&error, Access::Read, None))?;
        tools::resource(self, session, uri)
    }

    /// [`Self::reach`] for a write tool: the Grant must be Write before core
    /// runs. The Space resolves first, so an ungranted Space is still
    /// `FORBIDDEN_SPACE`; a Propose Grant gets the M4 hint.
    fn reach_writable<'a>(
        &self,
        session: &'a AgentSession,
        space: &Value,
    ) -> Result<Reach<'a>, ToolError> {
        let reach = self.reach(session, space)?;
        refuse_below_write(reach.grant.level())?;
        Ok(reach)
    }

    /// [`Self::locate`] for a write tool; see [`Self::reach_writable`].
    fn locate_writable<'a>(
        &self,
        session: &'a AgentSession,
        list: &Value,
    ) -> Result<(Reach<'a>, List), ToolError> {
        let located = self.locate(session, list)?;
        refuse_below_write(located.0.grant.level())?;
        Ok(located)
    }
    fn pairing(&self, tool: &str, args: &JsonObject) -> ToolResult {
        match tool {
            "pair_request" => {
                let name = required_str(args, "name")?.to_owned();
                let instance = optional_str(args, "instance")?.map(str::to_owned);
                let client_hint = optional_str(args, "client_hint")?.map(str::to_owned);
                let ticket = self
                    .agents
                    .pair_request(AgentInput {
                        name,
                        instance,
                        client_hint,
                    })
                    .map_err(|error| map(&error, Access::Read, None))?;
                Ok(json!({
                    "request_id": ticket.request_id,
                    "expires_in": ticket.expires_in.as_secs(),
                }))
            }
            "pair_complete" => {
                let request = required_str(args, "request_id")?;
                let code = required_str(args, "code")?;
                let (issued, session) = self
                    .agents
                    .pair_complete(request, code)
                    .map_err(|error| map(&error, Access::Read, None))?;
                let grants = self.grant_summaries(&session);
                Ok(json!({
                    "token": issued.expose(),
                    "agent_id": issued.agent_id.to_string(),
                    "profile": self.profile_name,
                    "grants": grants,
                }))
            }
            _ => Err(ToolError::internal()),
        }
    }

    fn whoami(&self, session: &AgentSession) -> Value {
        let name = match session.actor() {
            Actor::Agent { name, .. } => name.clone(),
            Actor::Human { .. } => String::new(),
        };
        json!({
            "agent_id": session.agent_id().to_string(),
            "name": name,
            "instance": session.instance(),
            "profile": self.profile_name,
            "grants": self.grant_summaries(session),
            "server_version": env!("CARGO_PKG_VERSION"),
        })
    }

    /// `{space_id, space_name, level}` per Grant; the name comes from the
    /// Profile's granted Space list, so a Space that no longer exists is
    /// still named only by the id the Agent already holds.
    fn grant_summaries(&self, session: &AgentSession) -> Vec<Value> {
        let names =
            space::list(&self.profile, session.actor(), session.grants()).unwrap_or_default();
        session
            .grants()
            .iter()
            .map(|grant| {
                let name = names
                    .iter()
                    .find(|summary| summary.id == grant.space_id())
                    .map(|summary| summary.name.clone());
                json!({
                    "space_id": grant.space_id().to_string(),
                    "space_name": name,
                    "level": level_name(grant.level()),
                })
            })
            .collect()
    }

    pub(crate) fn list_spaces(&self, session: &AgentSession) -> ToolResult {
        let spaces = space::list(&self.profile, session.actor(), session.grants())
            .map_err(|error| map(&error, Access::Read, None))?;
        let spaces: Vec<Value> = spaces
            .iter()
            .filter_map(|summary| {
                let grant = session.grant_for(summary.id)?;
                Some(json!({
                    "id": summary.id.to_string(),
                    "name": summary.name,
                    "slug": summary.slug,
                    "level": level_name(grant.level()),
                    "read_only": summary.read_only,
                }))
            })
            .collect();
        Ok(json!({ "spaces": spaces }))
    }

    /// Resolve a `space` argument (ULID, slug, or name) among granted Spaces
    /// and open it with the Grant. Anything not resolvable is
    /// `FORBIDDEN_SPACE`, including a granted Space missing on disk.
    pub fn reach<'a>(
        &self,
        session: &'a AgentSession,
        space: &Value,
    ) -> Result<Reach<'a>, ToolError> {
        let text = space
            .as_str()
            .ok_or_else(|| ToolError::validation("space must be a string"))?;
        let (space_part, rest) = split_path(text);
        if rest.is_some() {
            return Err(ToolError::validation("space must be an id, slug, or name"));
        }
        let summary = pick(
            self.granted_spaces(session)?,
            space_part,
            |summary| summary.id,
            |summary| &summary.slug,
            |summary| &summary.name,
        )?
        .ok_or_else(ToolError::forbidden_space)?;
        self.open_granted(session, summary)
    }

    /// Resolve a `list` argument: a List ULID searched across granted
    /// Spaces, or `Space/List` by slug or name. The List must be readable
    /// under the Grant; otherwise it is `NOT_FOUND`. A ULID found in two
    /// granted Spaces is ambiguous rather than silently the first.
    pub fn locate<'a>(
        &self,
        session: &'a AgentSession,
        list: &Value,
    ) -> Result<(Reach<'a>, List), ToolError> {
        let text = list
            .as_str()
            .ok_or_else(|| ToolError::validation("list must be a string"))?;
        if let Ok(id) = Ulid::from_string(text) {
            let summaries = self.granted_spaces(session)?;
            let mut found = None;
            for summary in summaries {
                let Ok(reach) = self.open_granted(session, summary) else {
                    // A granted Space that cannot be opened holds no List
                    // the Agent can reach; the Space tools report it.
                    continue;
                };
                match list::get(&reach.space, id, session.actor(), reach.grant) {
                    Ok(list) if found.is_some() => {
                        drop(list);
                        return Err(ToolError::validation("ambiguous; use Space/List"));
                    }
                    Ok(list) => found = Some((reach, list)),
                    Err(Error::NotFound | Error::Permission { .. }) => {}
                    Err(error) => return Err(map(&error, Access::Read, Some(reach.grant))),
                }
            }
            return found.ok_or_else(ToolError::not_found);
        }
        let (space_part, list_part) = split_path(text);
        let Some(list_part) = list_part else {
            return Err(ToolError::validation("list must be an id or Space/List"));
        };
        let reach = self.reach(session, &json!(space_part))?;
        let lists = list::all(&reach.space, session.actor(), reach.grant)
            .map_err(|error| map(&error, Access::Read, Some(reach.grant)))?;
        let found = pick(
            lists,
            list_part,
            |list| list.manifest.id,
            |list| &list.slug,
            |list| &list.manifest.name,
        )?
        .ok_or_else(ToolError::not_found)?;
        Ok((reach, found))
    }

    /// The Spaces the session's Grants reach, from one Profile scan.
    fn granted_spaces(&self, session: &AgentSession) -> Result<Vec<SpaceSummary>, ToolError> {
        space::list(&self.profile, session.actor(), session.grants())
            .map_err(|error| map(&error, Access::Read, None))
    }

    /// Open one granted Space with its Grant; see [`Self::reach`] for how
    /// failures are reported.
    fn open_granted<'a>(
        &self,
        session: &'a AgentSession,
        summary: SpaceSummary,
    ) -> Result<Reach<'a>, ToolError> {
        let grant = session
            .grant_for(summary.id)
            .ok_or_else(ToolError::forbidden_space)?;
        let opened = space::open(&self.profile, summary.id, session.actor(), Some(grant)).map_err(
            |error| match error {
                Error::NotFound | Error::Permission { .. } => ToolError::forbidden_space(),
                other => map(&other, Access::Read, Some(grant)),
            },
        )?;
        Ok(Reach {
            space: opened,
            grant,
            summary,
        })
    }
}

/// A write under a Grant below Write is `LEVEL_TOO_LOW` before core runs;
/// Propose gets the M4 hint.
fn refuse_below_write(level: GrantLevel) -> Result<(), ToolError> {
    match level {
        GrantLevel::Write => Ok(()),
        GrantLevel::Propose => Err(ToolError::propose_only()),
        GrantLevel::Read => Err(ToolError::new("LEVEL_TOO_LOW", "this Grant cannot write")),
    }
}

/// A Context key argument, validated with core's grammar so a path never
/// travels further than the argument parser.
fn context_key(key: &str) -> Result<(), ToolError> {
    mrlstr_core::ContextKey::parse(key)
        .map(|_| ())
        .map_err(|_| ToolError::validation("key must be lowercase words joined by hyphens"))
}

/// Exact ULID, then exact slug, then exact name; two name matches are
/// `VALIDATION`.
fn pick<T>(
    candidates: Vec<T>,
    wanted: &str,
    id: impl Fn(&T) -> Ulid,
    slug: impl Fn(&T) -> &str,
    name: impl Fn(&T) -> &str,
) -> Result<Option<T>, ToolError> {
    if let Ok(ulid) = Ulid::from_string(wanted) {
        return Ok(candidates
            .into_iter()
            .find(|candidate| id(candidate) == ulid));
    }
    let mut candidates = candidates;
    if let Some(index) = candidates
        .iter()
        .position(|candidate| slug(candidate) == wanted)
    {
        return Ok(Some(candidates.swap_remove(index)));
    }
    let mut by_name = candidates
        .into_iter()
        .filter(|candidate| name(candidate) == wanted);
    let first = by_name.next();
    if first.is_some() && by_name.next().is_some() {
        return Err(ToolError::validation("ambiguous; use the slug or id"));
    }
    Ok(first)
}

/// `"Work/Bugs"` into `("Work", Some("Bugs"))`; a lone segment has no List.
fn split_path(text: &str) -> (&str, Option<&str>) {
    match text.split_once('/') {
        Some((space, list)) => (space, Some(list)),
        None => (text, None),
    }
}

fn level_name(level: GrantLevel) -> &'static str {
    match level {
        GrantLevel::Read => "read",
        GrantLevel::Propose => "propose",
        GrantLevel::Write => "write",
    }
}

/// A required argument of any JSON type.
pub fn required<'a>(args: &'a JsonObject, key: &str) -> Result<&'a Value, ToolError> {
    args.get(key)
        .filter(|value| !value.is_null())
        .ok_or_else(|| ToolError::validation(format!("{key} is required")))
}

/// A required string argument.
pub fn required_str<'a>(args: &'a JsonObject, key: &str) -> Result<&'a str, ToolError> {
    required(args, key)?
        .as_str()
        .ok_or_else(|| ToolError::validation(format!("{key} must be a string")))
}

/// An optional string argument; present but not a string is `VALIDATION`.
pub fn optional_str<'a>(args: &'a JsonObject, key: &str) -> Result<Option<&'a str>, ToolError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(_) => Err(ToolError::validation(format!("{key} must be a string"))),
    }
}

/// A batch argument's length check: 1 to [`BATCH_MAX`] entries.
pub fn batch<'a>(args: &'a JsonObject, key: &str) -> Result<&'a [Value], ToolError> {
    let entries = required(args, key)?
        .as_array()
        .ok_or_else(|| ToolError::validation(format!("{key} must be an array")))?;
    if entries.is_empty() || entries.len() > BATCH_MAX {
        return Err(ToolError::validation(format!(
            "{key} must have 1 to {BATCH_MAX} entries"
        )));
    }
    Ok(entries)
}

/// A ULID argument; anything else is `VALIDATION` without echoing it.
pub fn parse_ulid(text: &str) -> Result<Ulid, ToolError> {
    Ulid::from_string(text).map_err(|_| ToolError::validation("id must be a ULID"))
}

/// Whether a path may be named to this Agent.
pub fn readable(grant: &Grant, path: &str) -> bool {
    grant
        .level_for(path)
        .is_ok_and(|level| level >= RuleLevel::Read)
}

/// `{key, name, type, options, secret}` for one Field.
pub fn field_json(field: &Field) -> Value {
    json!({
        "key": field.key,
        "name": field.name,
        "type": serde_json::to_value(field.field_type).unwrap_or(Value::Null),
        "options": field.options.as_ref().map(|table| {
            serde_json::to_value(table).unwrap_or(Value::Null)
        }),
        "secret": field.secret,
    })
}

/// One `list_lists` entry.
pub fn list_json(list: &List) -> Value {
    json!({
        "id": list.manifest.id.to_string(),
        "name": list.manifest.name,
        "slug": list.slug,
        "kind": serde_json::to_value(list.manifest.kind).unwrap_or(Value::Null),
        "completable": list.manifest.completable || list.manifest.kind == mrlstr_core::Kind::Checklist,
        "fields": list.manifest.fields.iter().map(field_json).collect::<Vec<_>>(),
    })
}

/// An Item payload with every Secret Field's key and value omitted (D26).
pub fn item_json(item: &Item, list: &List) -> Value {
    let mut fields = Map::new();
    for (key, value) in &item.fields {
        let secret = list
            .manifest
            .fields
            .iter()
            .any(|field| field.key == *key && field.secret);
        if secret || matches!(value, FieldValue::SecretEnvelope(_)) {
            continue;
        }
        fields.insert(key.clone(), field_value_json(value));
    }
    let mut object = Map::new();
    object.insert("id".into(), item.id.to_string().into());
    object.insert("title".into(), item.title.clone().into());
    if let Some(done) = item.done {
        object.insert("done".into(), done.into());
    }
    object.insert("sort".into(), item.sort.clone().into());
    object.insert("created".into(), item.created.clone().into());
    if let Some(parent) = item.parent {
        object.insert("parent".into(), parent.to_string().into());
    }
    object.insert("fields".into(), Value::Object(fields));
    object.insert("body".into(), item.body.clone().into());
    Value::Object(object)
}

fn field_value_json(value: &FieldValue) -> Value {
    match value {
        FieldValue::Text(text)
        | FieldValue::Date(text)
        | FieldValue::Select(text)
        | FieldValue::Url(text) => Value::String(text.clone()),
        FieldValue::Number(number) | FieldValue::Rating(number) => Value::Number(number.clone()),
        FieldValue::Checkbox(flag) => Value::Bool(*flag),
        FieldValue::Multiselect(values) => {
            Value::Array(values.iter().cloned().map(Value::String).collect())
        }
        FieldValue::Relation(ids) => {
            Value::Array(ids.iter().map(|id| Value::String(id.to_string())).collect())
        }
        // Never reached: callers skip Secret Fields before shaping.
        FieldValue::SecretEnvelope(_) => Value::Null,
    }
}

/// Refuse a write that sets or clears a Secret Field, before core is called.
pub fn refuse_secret_writes(list: &List, fields: &Map<String, Value>) -> Result<(), ToolError> {
    for field in &list.manifest.fields {
        if field.secret && fields.contains_key(&field.key) {
            return Err(ToolError::validation("secret Fields cannot be written")
                .hint("secret writes arrive with encryption (M9)"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_split_and_pick_rules() {
        assert_eq!(split_path("Work/Bugs"), ("Work", Some("Bugs")));
        assert_eq!(split_path("Work"), ("Work", None));
        let items = vec![("a", "Alpha"), ("b", "Same"), ("c", "Same")];
        let pick_in = |wanted: &str| {
            pick(
                items.clone(),
                wanted,
                |_| Ulid::nil(),
                |item| item.0,
                |item| item.1,
            )
        };
        assert_eq!(pick_in("a").ok(), Some(Some(("a", "Alpha"))));
        assert_eq!(pick_in("Alpha").ok(), Some(Some(("a", "Alpha"))));
        assert_eq!(pick_in("nope").ok(), Some(None));
        assert_eq!(pick_in("Same").err().map(|e| e.code), Some("VALIDATION"));
    }
}

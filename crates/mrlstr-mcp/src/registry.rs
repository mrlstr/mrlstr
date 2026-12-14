//! The 18 M3 tools with their input schemas, and the resource list.
//!
//! Names match `mrlstr_core::agents::TOOLS` exactly; a compile-time check
//! below keeps the two lists in step.

use mrlstr_core::GrantLevel;
use rmcp::model::{JsonObject, Prompt, Resource, ResourceTemplate, Tool};
use serde_json::{Value, json};

/// Registry entry recording the minimum Grant a tool needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolRegistration {
    /// Stable MCP tool name.
    pub name: &'static str,
    /// Minimum Grant level. Core, not the registry, enforces it; `None` means
    /// the tool needs no Grant at all (pairing, `whoami`, `list_spaces`).
    pub minimum_grant: Option<GrantLevel>,
    /// One-line description shown to clients.
    pub description: &'static str,
}

const fn tool(
    name: &'static str,
    minimum_grant: Option<GrantLevel>,
    description: &'static str,
) -> ToolRegistration {
    ToolRegistration {
        name,
        minimum_grant,
        description,
    }
}

/// Every M3 tool, in `mrlstr_core::agents::TOOLS` order.
pub const TOOLS: &[ToolRegistration] = &[
    tool(
        "pair_request",
        None,
        "Ask the user to pair this client with Mr. Lister",
    ),
    tool(
        "pair_complete",
        None,
        "Finish pairing with the code the user read out",
    ),
    tool("whoami", None, "This Agent's identity and Grants"),
    tool(
        "get_onboarding",
        None,
        "How to work with Mr. Lister, for clients without prompts",
    ),
    tool("list_spaces", None, "Spaces this Agent may reach"),
    tool(
        "list_lists",
        Some(GrantLevel::Read),
        "Lists in a Space with their Fields",
    ),
    tool(
        "get_list",
        Some(GrantLevel::Read),
        "One List with its Item count and last Commit",
    ),
    tool("get_item", Some(GrantLevel::Read), "One Item"),
    tool(
        "query_items",
        Some(GrantLevel::Read),
        "Items in a List, paged",
    ),
    tool(
        "add_items",
        Some(GrantLevel::Write),
        "Add up to 500 Items to a List",
    ),
    tool(
        "update_items",
        Some(GrantLevel::Write),
        "Patch up to 500 Items",
    ),
    tool(
        "delete_items",
        Some(GrantLevel::Write),
        "Delete up to 500 Items",
    ),
    tool(
        "create_list",
        Some(GrantLevel::Write),
        "Create a List in a Space",
    ),
    tool(
        "get_digest",
        Some(GrantLevel::Read),
        "What changed in a Space since a time",
    ),
    tool(
        "context_get",
        Some(GrantLevel::Read),
        "Read one Context Entry",
    ),
    tool(
        "context_set",
        Some(GrantLevel::Write),
        "Write a Context Entry with a TTL",
    ),
    tool(
        "context_list",
        Some(GrantLevel::Read),
        "Context Entries in a Space",
    ),
    tool(
        "context_delete",
        Some(GrantLevel::Write),
        "Delete a Context Entry",
    ),
];

const _: () = {
    assert!(TOOLS.len() == mrlstr_core::agents::TOOLS.len());
    let mut index = 0;
    while index < TOOLS.len() {
        assert!(
            const_eq(TOOLS[index].name, mrlstr_core::agents::TOOLS[index]),
            "registry and core tool lists differ"
        );
        index += 1;
    }
};

const fn const_eq(left: &str, right: &str) -> bool {
    let (left, right) = (left.as_bytes(), right.as_bytes());
    if left.len() != right.len() {
        return false;
    }
    let mut index = 0;
    while index < left.len() {
        if left[index] != right[index] {
            return false;
        }
        index += 1;
    }
    true
}

/// The registry entry for a tool name.
pub fn find(name: &str) -> Option<&'static ToolRegistration> {
    TOOLS.iter().find(|registration| registration.name == name)
}

/// Tool definitions with input schemas.
pub fn tools() -> Vec<Tool> {
    TOOLS
        .iter()
        .map(|registration| {
            Tool::new(
                registration.name,
                registration.description,
                object_schema(schema(registration.name)),
            )
        })
        .collect()
}

fn object_schema(value: Value) -> JsonObject {
    match value {
        Value::Object(object) => object,
        _ => JsonObject::new(),
    }
}

const SPACE: &str = "Space ULID, slug, or name";
const LIST: &str = "List ULID, or Space/List by slug or name";
const ULID: &str = "26-character ULID";

/// The JSON Schema for one tool's arguments; a tool with no arguments gets
/// an empty object schema.
fn schema(name: &str) -> Value {
    item_schema(name).unwrap_or_else(|| {
        json!({"type": "object", "properties": {}, "required": [], "additionalProperties": false})
    })
}

/// Schemas for the Item tools, which share the `fields` shape.
#[allow(clippy::too_many_lines)]
fn item_schema(name: &str) -> Option<Value> {
    let string = |description: &str| json!({"type": "string", "description": description});
    let object = |properties: Value, required: &[&str]| {
        json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        })
    };
    let item_fields = json!({
        "type": "object",
        "description": "Custom Field values by key; Secret Fields cannot be written",
        "additionalProperties": true,
    });
    let field_schema = json!({
        "type": "object",
        "properties": {
            "key": string("ASCII Field key"),
            "name": string("Display name"),
            "type": {"type": "string", "enum": ["text", "number", "date", "select", "multiselect", "checkbox", "url", "rating", "relation"]},
            "options": {"type": "object", "additionalProperties": true},
            "secret": {"type": "boolean"},
        },
        "required": ["key", "name", "type"],
        "additionalProperties": false,
    });
    let schema = match name {
        "pair_request" => object(
            json!({
                "name": string("Product name, 1 to 64 characters"),
                "instance": string("Instance label, 1 to 64 characters"),
                "client_hint": string("Client description, up to 128 characters"),
            }),
            &["name"],
        ),
        "pair_complete" => object(
            json!({
                "request_id": string("From pair_request"),
                "code": string("Six digits the user read out; one space allowed"),
            }),
            &["request_id", "code"],
        ),
        "list_lists" | "context_list" => object(json!({"space": string(SPACE)}), &["space"]),
        "get_list" => object(json!({"list": string(LIST)}), &["list"]),
        "get_item" => object(
            json!({"list": string(LIST), "id": string(ULID)}),
            &["list", "id"],
        ),
        "query_items" => object(
            json!({
                "list": string(LIST),
                "filter": {"description": "Arrives in M2"},
                "sort": {"description": "Arrives in M2"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 500, "default": 100},
                "cursor": string("Opaque cursor from a previous page"),
            }),
            &["list"],
        ),
        "add_items" => object(
            json!({
                "list": string(LIST),
                "items": {
                    "type": "array", "minItems": 1, "maxItems": 500,
                    "items": {
                        "type": "object",
                        "properties": {
                            "title": string("Nonblank title"),
                            "done": {"type": "boolean"},
                            "parent": string(ULID),
                            "fields": item_fields,
                            "body": string("Markdown notes"),
                        },
                        "required": ["title"],
                        "additionalProperties": false,
                    },
                },
            }),
            &["list", "items"],
        ),
        "update_items" => object(
            json!({
                "list": string(LIST),
                "patches": {
                    "type": "array", "minItems": 1, "maxItems": 500,
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": string(ULID),
                            "title": string("New title"),
                            "done": {"type": ["boolean", "null"], "description": "null clears"},
                            "sort": string("Fractional sort key"),
                            "body": string("Markdown notes"),
                            "fields": item_fields,
                        },
                        "required": ["id"],
                        "additionalProperties": false,
                    },
                },
            }),
            &["list", "patches"],
        ),
        "delete_items" => object(
            json!({
                "list": string(LIST),
                "ids": {"type": "array", "minItems": 1, "maxItems": 500, "items": string(ULID)},
            }),
            &["list", "ids"],
        ),
        "create_list" => object(
            json!({
                "space": string(SPACE),
                "name": string("List name"),
                "kind": {"type": "string", "enum": ["checklist", "table", "kanban", "cards"]},
                "completable": {"type": "boolean"},
                "fields": {"type": "array", "items": field_schema},
            }),
            &["space", "name", "kind"],
        ),
        "get_digest" => object(
            json!({
                "space": string(SPACE),
                "since": string("RFC 3339 timestamp"),
                "max_tokens": {"type": "integer", "minimum": 1},
                "cursor": string("Opaque cursor from a previous page"),
            }),
            &["space"],
        ),
        "context_get" | "context_delete" => object(
            json!({"space": string(SPACE), "key": string("Context key")}),
            &["space", "key"],
        ),
        "context_set" => object(
            json!({
                "space": string(SPACE),
                "key": string("Context key"),
                "value": string("Up to 64 KiB"),
                "ttl_days": {"type": "integer", "minimum": 1, "maximum": 90, "default": 7},
            }),
            &["space", "key", "value"],
        ),
        _ => return None,
    };
    Some(schema)
}

/// The `mrlstr:onboarding` prompt name.
pub const ONBOARDING_PROMPT: &str = "mrlstr:onboarding";

/// The one fixed resource; the rest are templates.
pub fn resources() -> Vec<Resource> {
    let mut spaces = Resource::new("mrlstr://spaces", "spaces");
    spaces.description = Some("Spaces this Agent may reach".into());
    spaces.mime_type = Some("application/json".into());
    vec![spaces]
}

/// Resource templates over Spaces and Lists; each reads as the matching
/// tool's payload under the same Grant.
pub fn resource_templates() -> Vec<ResourceTemplate> {
    [
        (
            "mrlstr://space/{id}/lists",
            "lists",
            "Lists in a Space with their Fields",
        ),
        ("mrlstr://list/{id}/schema", "schema", "One List's Fields"),
        (
            "mrlstr://space/{id}/context",
            "context",
            "Context Entries in a Space",
        ),
        (
            "mrlstr://space/{id}/digest",
            "digest",
            "What changed in a Space",
        ),
    ]
    .into_iter()
    .map(|(uri, name, description)| {
        let mut template = ResourceTemplate::new(uri, name);
        template.description = Some(description.into());
        template.mime_type = Some("application/json".into());
        template
    })
    .collect()
}

/// The prompt list: `mrlstr:onboarding` only.
pub fn prompts() -> Vec<Prompt> {
    vec![Prompt::new(
        ONBOARDING_PROMPT,
        Some("How to work with Mr. Lister"),
        None,
    )]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tool_has_an_object_schema() {
        for tool in tools() {
            assert_eq!(
                tool.input_schema.get("type").and_then(Value::as_str),
                Some("object"),
                "{}",
                tool.name
            );
        }
    }
}

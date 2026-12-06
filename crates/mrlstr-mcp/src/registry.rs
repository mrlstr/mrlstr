//! Tool and resource names reserved for M3 and M4.

use mrlstr_core::GrantLevel;
use rmcp::model::{JsonObject, Resource, Tool};

/// Registry entry recording the minimum domain grant for a future handler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolRegistration {
    /// Stable MCP tool name.
    pub name: &'static str,
    /// Minimum grant level. The core, not the registry, will enforce this.
    pub minimum_grant: GrantLevel,
}

/// The initial tool registry; schemas and handlers arrive in M3.
pub const TOOLS: &[ToolRegistration] = &[
    ToolRegistration {
        name: "whoami",
        minimum_grant: GrantLevel::Read,
    },
    ToolRegistration {
        name: "list_spaces",
        minimum_grant: GrantLevel::Read,
    },
    ToolRegistration {
        name: "list_lists",
        minimum_grant: GrantLevel::Read,
    },
    ToolRegistration {
        name: "get_list",
        minimum_grant: GrantLevel::Read,
    },
    ToolRegistration {
        name: "query_items",
        minimum_grant: GrantLevel::Read,
    },
    ToolRegistration {
        name: "add_items",
        minimum_grant: GrantLevel::Propose,
    },
    ToolRegistration {
        name: "update_items",
        minimum_grant: GrantLevel::Propose,
    },
    ToolRegistration {
        name: "delete_items",
        minimum_grant: GrantLevel::Propose,
    },
    ToolRegistration {
        name: "create_list",
        minimum_grant: GrantLevel::Propose,
    },
];

/// Return placeholder protocol definitions, explicitly marked unimplemented.
pub fn tools() -> Vec<Tool> {
    // TODO(M3-SCHEMAS): replace generic object schemas with validated per-tool inputs.
    TOOLS
        .iter()
        .map(|registration| {
            let mut schema = JsonObject::new();
            schema.insert("type".into(), "object".into());
            Tool::new(registration.name, "M3-HANDLERS: not implemented", schema)
        })
        .collect()
}

/// Return the M3 resource registry; no resource exposes user data in M0.
pub fn resources() -> Vec<Resource> {
    // TODO(M3-RESOURCES): add granted space, list, item, and context resource templates.
    Vec::new()
}

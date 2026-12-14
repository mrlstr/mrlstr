/// The twelve Agents page commands, in the spec's order. `build.rs` declares
/// exactly these in the app manifest and `capabilities/default.json` allows
/// exactly their `allow-*` permissions.
pub const COMMANDS: &[&str] = &[
    "agents_list",
    "pairing_requests_list",
    "spaces_list",
    "pairing_approve",
    "pairing_deny",
    "pairing_deny_all",
    "agent_create",
    "agent_revoke",
    "agent_set_grants",
    "agents_pause",
    "audit_recent",
    "server_status",
];

/// The seven commands a window that does not hold `mcp.lock` refuses.
pub const MUTATING: &[&str] = &[
    "pairing_approve",
    "pairing_deny",
    "pairing_deny_all",
    "agent_create",
    "agent_revoke",
    "agent_set_grants",
    "agents_pause",
];

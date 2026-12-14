//! Core `Error` to `{code, message, hint}` mapping (m3-mcp.md "Error model").
//!
//! Message text never comes from a core `Display` string. `Validation`
//! messages pass through only from a fixed allowlist of messages that name
//! no repository or filesystem path; everything else is "invalid request".

use mrlstr_core::{Error, Grant, PairingFailure, RuleLevel};
use serde_json::{Value, json};

/// The fixed `INTERNAL` message; it never carries a path or a Space name.
pub const INTERNAL_MESSAGE: &str = "Mr. Lister could not complete the request";

/// A tool failure in wire form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolError {
    /// Short uppercase code, also the Audit Event code.
    pub code: &'static str,
    /// Human-readable text from the mapping table, never a core `Display`.
    pub message: String,
    /// What the Agent or its user can do about it.
    pub hint: Option<&'static str>,
    /// Extra fields merged into the structured content.
    pub data: Vec<(&'static str, Value)>,
}

impl ToolError {
    /// An error with only a code and a message.
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            hint: None,
            data: vec![],
        }
    }

    /// Attach a hint.
    #[must_use]
    pub fn hint(mut self, hint: &'static str) -> Self {
        self.hint = Some(hint);
        self
    }

    /// Attach a data field.
    #[must_use]
    pub fn with(mut self, key: &'static str, value: Value) -> Self {
        self.data.push((key, value));
        self
    }

    /// `VALIDATION` with a message the dispatcher wrote itself.
    pub fn validation(message: impl Into<String>) -> Self {
        Self::new("VALIDATION", message)
    }

    /// `FORBIDDEN_SPACE`: ungranted and nonexistent look the same.
    pub fn forbidden_space() -> Self {
        Self::new("FORBIDDEN_SPACE", "no such Space in this Agent's Grants")
    }

    /// `NOT_FOUND`: unreadable and absent look the same.
    pub fn not_found() -> Self {
        Self::new("NOT_FOUND", "not found")
    }

    /// `LEVEL_TOO_LOW` for a write under a Propose Grant, before core runs.
    pub fn propose_only() -> Self {
        Self::new("LEVEL_TOO_LOW", "this Grant cannot write").hint("Proposals arrive in M4")
    }

    /// `INTERNAL` with the fixed message.
    pub fn internal() -> Self {
        Self::new("INTERNAL", INTERNAL_MESSAGE)
    }

    /// The structured content object.
    pub fn to_value(&self) -> Value {
        let mut object = serde_json::Map::new();
        object.insert("code".into(), self.code.into());
        object.insert("message".into(), self.message.clone().into());
        if let Some(hint) = self.hint {
            object.insert("hint".into(), hint.into());
        }
        for (key, value) in &self.data {
            object.insert((*key).into(), value.clone());
        }
        Value::Object(object)
    }
}

/// Whether the call that failed was a read, which turns an unreadable path
/// into `NOT_FOUND` instead of `LEVEL_TOO_LOW`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// A read tool.
    Read,
    /// A write tool.
    Write,
}

/// Map a core error that came out of a call made with `grant`.
///
/// `grant` is `None` only for the pairing tools and `list_spaces`, which hold
/// no single Space Grant; a path can then never be named.
pub fn map(error: &Error, access: Access, grant: Option<&Grant>) -> ToolError {
    let readable = |path: &str| -> bool {
        grant.is_some_and(|grant| {
            grant
                .level_for(path)
                .is_ok_and(|level| level >= RuleLevel::Read)
        })
    };
    let named = |paths: &[String]| -> Value {
        paths
            .iter()
            .filter(|path| readable(path))
            .cloned()
            .collect::<Vec<_>>()
            .into()
    };
    match error {
        Error::Permission { path, .. } if path.is_empty() => ToolError::forbidden_space(),
        Error::Permission { path, level } => {
            if access == Access::Read && !readable(path) {
                return ToolError::not_found();
            }
            let mut mapped = ToolError::new("LEVEL_TOO_LOW", "this Grant cannot write here");
            if *level == RuleLevel::Propose {
                mapped = mapped.hint("Proposals arrive in M4");
            }
            if readable(path) {
                mapped = mapped.with("path", path.clone().into());
            }
            mapped
        }
        Error::ConfirmationRequired { paths } => ToolError::new(
            "CONFIRMATION_REQUIRED",
            "deletion needs the user's confirmation",
        )
        .hint("the user must delete these in Mr. Lister")
        .with("paths", named(paths)),
        Error::Conflict { items, paths } => ToolError::new("CONFLICT", "the change conflicts")
            .with(
                "items",
                items
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .into(),
            )
            .with("paths", named(paths)),
        Error::HeadMoved { .. } => {
            ToolError::new("RETRY", "the Space changed while writing").hint("retry once")
        }
        Error::Published { oid, batch, .. } => ToolError::new(
            "PARTIAL",
            "the Commit is published but the Space was not updated",
        )
        .hint("the change is saved; tell the user")
        .with("commit", oid.as_str().into())
        .with("batch", batch.to_string().into()),
        Error::Format { .. } => {
            ToolError::new("READ_ONLY_FORMAT", "this Space needs a newer Mr. Lister")
                .hint("update Mr. Lister")
        }
        Error::DirtyWorktree => ToolError::new("SPACE_DIRTY", "the Space has unsaved edits")
            .hint("the user has unsaved external edits"),
        Error::NotFound => ToolError::not_found(),
        Error::Validation(message) => ToolError::validation(passthrough(message)),
        Error::NotPaired => ToolError::new("NOT_PAIRED", "not paired"),
        Error::Paused => ToolError::new("PAUSED", "Mr. Lister has paused Agents")
            .hint("ask the user to resume Agents in Mr. Lister"),
        Error::RateLimited { retry_after } => ToolError::new("RATE_LIMITED", "too many requests")
            .with(
                "retry_after_ms",
                u64::try_from(retry_after.as_millis())
                    .unwrap_or(u64::MAX)
                    .into(),
            ),
        Error::Pairing { reason } => match reason {
            PairingFailure::Expired => {
                ToolError::new("PAIRING_EXPIRED", "the Pairing Request is not open")
                    .hint("call pair_request again")
            }
            PairingFailure::Locked => ToolError::new("PAIRING_LOCKED", "too many wrong codes")
                .hint("call pair_request again"),
            PairingFailure::WrongCode { attempts_left } => {
                ToolError::validation("wrong Pairing Code")
                    .with("attempts_left", json!(attempts_left))
            }
            PairingFailure::NotApproved => ToolError::validation("the user has not approved yet")
                .hint("ask the user to approve in Mr. Lister, then retry"),
        },
        Error::Io(_)
        | Error::Repository(_)
        | Error::Parse(_)
        | Error::Serialize(_)
        | Error::Index(_)
        | Error::IndexJson(_)
        | Error::IndexParse { .. } => ToolError::internal(),
    }
}

/// Core `Validation` messages that may reach an Agent verbatim. Every entry
/// is a fixed string with no path, file name, Space name, or user content.
const PASSTHROUGH: &[&str] = &[
    "Pairing Code must be six digits",
    "commit request exceeds 16 MiB",
    "context TTL must be positive and at most 90 days",
    "context body exceeds 64 KiB",
    "context files exceed 2 MiB",
    "cursor does not match this query; restart the query",
    "duplicate Context key in delete",
    "duplicate Item ULID in move",
    "duplicate Item ULID in update",
    "file change exceeds 1 MiB",
    "filter depth exceeds 8",
    "filter exceeds 64 leaves",
    "invalid limit",
    "limit must be 1 to 500",
    "no changes to commit",
    "sort exceeds three Fields",
    "sort must be a base-62 fractional key",
    "unknown custom Field key",
];

/// Core `Validation` message prefixes that may pass through; the remainder
/// of such a message is a Field key or name the Agent supplied itself.
const PASSTHROUGH_PREFIXES: &[&str] = &[
    "duplicate Field key ",
    "invalid or reserved Field key ",
    "missing ",
];

/// The message for a core `Validation`, from the allowlist or the generic
/// "invalid request".
pub fn passthrough(message: &str) -> &str {
    let allowed = PASSTHROUGH.contains(&message)
        || PASSTHROUGH_PREFIXES
            .iter()
            .any(|prefix| message.starts_with(prefix));
    if allowed && !looks_like_path(message) {
        message
    } else {
        "invalid request"
    }
}

/// A guard behind the allowlist: nothing with a separator, a drive letter,
/// or a home marker passes even if a future core message is added by
/// mistake.
fn looks_like_path(message: &str) -> bool {
    message.contains('/')
        || message.contains('\\')
        || message.contains(":\\")
        || message.contains('~')
        || message.to_ascii_lowercase().ends_with(".md")
        || message.to_ascii_lowercase().ends_with(".toml")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_validation_messages_are_generic() {
        assert_eq!(
            passthrough("invalid Space path \"lists/x\""),
            "invalid request"
        );
        assert_eq!(passthrough("no changes to commit"), "no changes to commit");
        assert_eq!(passthrough("missing title"), "missing title");
        assert_eq!(passthrough("missing lists/a/items/x.md"), "invalid request");
    }

    #[test]
    fn allowlist_carries_no_paths() {
        for message in PASSTHROUGH.iter().chain(PASSTHROUGH_PREFIXES) {
            assert!(!looks_like_path(message), "{message}");
        }
    }
}

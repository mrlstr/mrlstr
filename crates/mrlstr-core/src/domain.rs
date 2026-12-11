//! Shared domain vocabulary; manifest validation lives in `manifest`.

use ulid::Ulid;

/// A collection of lists and context with an independent security boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Space {
    /// Human-readable space name.
    pub name: String,
    /// Decorative icon name.
    pub icon: String,
    /// Decorative color token.
    pub color: String,
    /// Require review of agent deletions even with a write grant.
    pub confirm_deletes: bool,
}

/// A named collection of items inside one space.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct List {
    /// Human-readable list name.
    pub name: String,
    /// Default presentation of this list.
    pub kind: Kind,
}

/// A list's presentation kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// A sequence of checkable items.
    Checklist,
    /// Items displayed as rows and fields.
    Table,
    /// Items grouped into workflow columns.
    Kanban,
    /// Items displayed as cards.
    Cards,
}

/// An independently editable entry inside a list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// Stable offline-safe item identifier.
    pub id: Ulid,
    /// Human-readable item title.
    pub title: String,
    /// Whether the item is complete.
    pub done: bool,
    /// Fractional ordering key.
    pub sort: String,
    /// Markdown notes.
    pub body: String,
}

/// An agent's permitted level of access to one space.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    /// Paired agent identifier, not a bearer token.
    pub agent_id: Ulid,
    /// Space covered by this grant.
    pub space: String,
    /// Maximum permitted access level.
    pub level: GrantLevel,
}

/// Access levels; enforcement is deliberately not implemented in M0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrantLevel {
    /// Read only the granted space.
    Read,
    /// Read and submit proposed changes for review.
    Propose,
    /// Read and write, subject to deletion confirmation.
    Write,
}

//! Strict snapshot queries with permission-aware Pages and sealed Cursors.
mod ast;
mod compile;
mod cursor;
mod oracle;
mod page;
mod text;

pub(crate) use text::register as register_functions;

pub use ast::{Cursor, Filter, GroupBy, Leaf, Op, QueryRequest, SortDir, SortKey};
pub(crate) use compile::choices;
pub use compile::validate_view;
pub use oracle::{compare, matches};
pub use page::items;

use crate::{IndexedItem, index::IndexState};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One readable Item and its optional Group value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueryRow {
    /// Presence-only indexed Item.
    pub item: IndexedItem,
    /// Null for the absent Group or when ungrouped.
    pub group_key: Option<Value>,
}

/// Whole filtered-set count for a Group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Group {
    /// Null is the absent Group.
    pub key: Option<Value>,
    /// Number of readable Items.
    pub count: u64,
}

/// Why whole-set Group counts are unavailable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GroupsOmitted {
    /// No Group was requested.
    NotRequested,
    /// Explicit path rules required examination beyond 10,000 Items.
    ScanCapExceeded,
}

/// One bounded Page from an atomic index snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueryPage {
    /// Readable Items in total order.
    pub rows: Vec<QueryRow>,
    /// Continuation after the last examined Item, absent when exhausted.
    pub next_cursor: Option<Cursor>,
    /// Whole filtered-set readable Group counts.
    pub groups: Option<Vec<Group>>,
    /// Reason counts are absent.
    pub groups_omitted: Option<GroupsOmitted>,
    /// What the Space's index is showing.
    pub state: IndexState,
}

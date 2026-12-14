//! Shared local domain and storage foundation for Mr. Lister.
//!
//! Profiles, Spaces, List/Field/Item CRUD, and moves use attributed Commits
//! with tree-diff permission checks. Disposable index projection is available,
//! and Context Entries provide shared memory with TTL. History operations
//! (log, revert, undo Batch, restore List) publish through the same Writer.
//! The non-default `test-seams` feature exposes Agents test clocks and cache inspection.

#![forbid(unsafe_code)]

pub mod actor;
pub mod agents;
pub mod commit;
pub mod context;
mod crud;
pub mod document;
pub mod domain;
pub mod error;
pub mod format;
pub mod fractional;
pub mod history;
pub mod index;
pub mod item;
pub mod list;
pub mod manifest;
pub mod oid;
pub mod permission;
pub mod profile;
pub mod query;
pub mod repository;
pub mod slug;
pub mod space;
pub mod subject;
pub mod view;

pub use actor::{Actor, ActorId, ActorKind, Clock};
pub use agents::{
    AgentInput, AgentSession, AgentSummary, Agents, AuditEvent, GrantChoice, IssuedToken,
    PairingCode, PairingRequestSummary, PairingState, PairingTicket, authenticate,
    authenticate_cached,
};
pub use commit::{
    Batch, CommitMeta, CommitRequest, FileChange, ObjectCategory, Op, WriteResult, Writer,
};
pub use context::{ContextEntry, ContextKey};
pub use document::{ContextEntryDocument, FieldValue, ItemDocument};
pub use domain::{GrantLevel, Kind};
pub use error::{Error, PairingFailure};
pub use format::FormatState;
pub use history::{
    HistoryAuthor, HistoryEntry, HistoryOptions, HistoryPage, HistoryQuery, UndoResult, log,
    restore_list, revert_commit, undo_batch,
};
pub use index::{
    INDEX_FORMAT, Index, IndexedItem, LogicalRow, LogicalSnapshot, SyncMode, SyncReport,
};
pub use item::{Item, ItemInput, ItemPatch, ListRef, MoveResult};
pub use list::{List, ListInput, ListSchema};
pub use manifest::{
    Author, CommitTemplate, FORMAT, Field, FieldType, ListManifest, ProfileManifest, SpaceManifest,
    SpaceReference,
};
pub use oid::Oid;
pub use permission::{ChangeKind, Grant, PathChange, PathRule, RuleLevel};
pub use profile::{Profile, ProfileLock};
pub use query::{
    Cursor, Filter, Group, GroupBy, GroupsOmitted, Leaf, Op as FilterOp, QueryPage, QueryRequest,
    QueryRow, SortDir, SortKey,
};
pub use space::{Space, SpaceInput, SpaceSummary, SpaceWriteLock};
pub use subject::{SubjectContext, render_subject};
pub use view::{View, ViewEntry, ViewInput};

pub mod watcher;
pub use watcher::{Watcher, WatcherConfig, WatcherEvent};

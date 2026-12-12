//! Typed core failures, including the forward-format write barrier.

use ulid::Ulid;

use crate::RuleLevel;

/// A recoverable domain or storage failure.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The Actor's Grant does not give Write on a changed path.
    ///
    /// `path` is the first denied repository-relative path (empty when the
    /// Grant covers another Space) and `level` is the level the Grant gives it,
    /// so a later Proposal flow can tell Propose from None.
    #[error("permission denied: {path:?} has {level} access")]
    Permission {
        /// Denied repository-relative path.
        path: String,
        /// Level the Grant gives this path.
        level: RuleLevel,
    },
    /// An Agent deletion in a Space with `confirm_deletes` lacks human
    /// confirmation; nothing was written.
    #[error("deletion requires human confirmation")]
    ConfirmationRequired {
        /// Deleted repository-relative paths awaiting confirmation.
        paths: Vec<String>,
    },
    /// Conflicting Item identities; empty for a non-Item conflict.
    #[error("conflicting items: {items:?}")]
    Conflict {
        /// Conflicting Item ULIDs.
        items: Vec<Ulid>,
    },
    /// An unsupported on-disk format cannot be written or migrated.
    #[error("unsupported format {found}; supported format is {supported}")]
    Format {
        /// Format encountered on disk.
        found: u32,
        /// Highest supported format.
        supported: u32,
    },
    /// External changes must be resolved before writing.
    #[error("dirty worktree")]
    DirtyWorktree,
    /// The requested object does not exist.
    #[error("not found")]
    NotFound,
    /// Invalid manifest or operation input.
    #[error("validation failed: {0}")]
    Validation(String),
    /// An underlying filesystem operation failed.
    #[error("filesystem operation failed: {0}")]
    Io(#[from] std::io::Error),
    /// An underlying repository operation failed.
    #[error("repository operation failed: {0}")]
    Repository(#[from] git2::Error),
    /// TOML syntax or typed deserialization failed.
    #[error("invalid manifest TOML: {0}")]
    Parse(#[from] toml::de::Error),
    /// A value cannot be represented in TOML.
    #[error("cannot serialize manifest: {0}")]
    Serialize(#[from] toml::ser::Error),
}

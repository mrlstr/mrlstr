//! Typed core failures, including the forward-format write barrier.

use ulid::Ulid;

/// A recoverable domain or storage failure.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The Actor cannot perform this operation.
    #[error("permission denied")]
    Permission,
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

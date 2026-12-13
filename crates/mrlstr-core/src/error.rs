//! Typed core failures, including the forward-format write barrier.

use std::{fmt, time::Duration};

use ulid::Ulid;

use crate::{Oid, RuleLevel, commit::Batch};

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
    /// The Commit `oid` is published and HEAD points at it, but updating the
    /// worktree or index failed; the worktree must be reconciled with HEAD
    /// before the next write.
    #[error("commit {oid} is published but the worktree or index was not updated")]
    Published {
        /// The published Commit.
        oid: Oid,
        /// Batch of the published Commit.
        batch: Batch,
        /// The worktree or index failure.
        #[source]
        source: Box<Self>,
    },
    /// A change conflicts with the current state; nothing was written.
    ///
    /// `items` holds only Item ULIDs and is empty when no Item conflicts, for
    /// example for a List manifest or a Context Entry; `paths` holds every
    /// conflicting repository-relative path.
    #[error("conflicting items {items:?} at paths {paths:?}")]
    Conflict {
        /// Conflicting Item ULIDs.
        items: Vec<Ulid>,
        /// Conflicting repository-relative paths, Items included.
        paths: Vec<String>,
    },
    /// HEAD's branch no longer pointed at the Commit the Writer prepared
    /// against when it tried to publish, so nothing was published. Objects
    /// already written are unreachable; HEAD, the index, and the worktree are
    /// unchanged by this write. `None` is an unborn branch.
    #[error("HEAD moved during the write: expected {expected:?}, found {actual:?}")]
    HeadMoved {
        /// The branch tip read before publication.
        expected: Option<Oid>,
        /// The branch tip found at publication.
        actual: Option<Oid>,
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
    /// A disposable index operation failed.
    #[error("index operation failed: {0}")]
    Index(#[from] rusqlite::Error),
    /// A logical index value could not be encoded.
    #[error("index JSON failed: {0}")]
    IndexJson(#[from] serde_json::Error),
    /// The presented Agent Token is missing, malformed, unknown, or revoked.
    #[error("not paired")]
    NotPaired,
    /// The Profile is Paused; every Agent call is refused.
    #[error("paused")]
    Paused,
    /// A fixed limit was exceeded; retry after the delay.
    #[error("rate limited; retry after {retry_after:?}")]
    RateLimited {
        /// How long the caller should wait before retrying.
        retry_after: Duration,
    },
    /// A Pairing Request cannot proceed.
    #[error("pairing failed: {reason}")]
    Pairing {
        /// Why the Pairing Request cannot proceed.
        reason: PairingFailure,
    },
    /// An authoritative file could not be projected; the previous index is intact.
    #[error("cannot index {path}: {source}")]
    IndexParse {
        /// Repository-relative file that failed.
        path: String,
        /// Original parser or validation failure.
        #[source]
        source: Box<Self>,
    },
}

/// Why a Pairing Request cannot proceed.
///
/// `Expired` also covers unknown, denied, and completed requests, so those
/// cannot be told apart by a caller probing request ids.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairingFailure {
    /// The request is unknown, denied, expired, or already completed.
    Expired,
    /// Too many wrong Pairing Codes; the request is locked.
    Locked,
    /// The Pairing Code is wrong; `attempts_left` more tries remain.
    WrongCode {
        /// Remaining attempts before the request locks.
        attempts_left: u8,
    },
    /// A human has not approved the request yet.
    NotApproved,
}

impl fmt::Display for PairingFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Expired => formatter.write_str("request expired"),
            Self::Locked => formatter.write_str("request locked"),
            Self::WrongCode { attempts_left } => {
                write!(formatter, "wrong code, {attempts_left} attempts left")
            }
            Self::NotApproved => formatter.write_str("request not approved"),
        }
    }
}

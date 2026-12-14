//! The write seam: attributed Commits of prepared trees, checked against the
//! actual tree diff.
//!
//! [`Writer::commit`] runs these steps in order. Every step before (h) fails
//! without touching HEAD, the Git index, or the worktree; every step before (d)
//! also leaves the object database unchanged, and objects written by (d) for a
//! request that later fails are unreachable. A request with more than 64
//! changes keeps its new objects in memory and writes them as one indexed
//! packfile after the Commit object is created and before HEAD moves, so a
//! failure before then writes nothing, and a lost race in (h) leaves at most one
//! unreferenced packfile, which `git gc` removes.
//!
//! - (a) Format gate: a read-only Space returns [`Error::Format`]. The
//!   reread `_space.toml` must keep the `id` read at open, else
//!   [`Error::Validation`]: a Space `id` is immutable and Grants are checked
//!   against the cached one.
//! - (a2) Input preflight: a Grant for another Space or another Actor returns
//!   [`Error::Permission`] with an empty path; an invalid subject or Actor
//!   signature returns [`Error::Validation`]; a detached HEAD is rejected;
//!   a HEAD other than the one set by [`Writer::with_expected_head`], or any
//!   Commit after [`Writer::with_expected_unborn`], returns
//!   [`Error::HeadMoved`].
//!   Each [`FileChange`] may carry at most 1 MiB ([`MAX_CHANGE_BYTES`]) and a
//!   request at most 16 MiB ([`MAX_REQUEST_BYTES`]), so a denied or faulty
//!   caller cannot fill the object database.
//! - (b) Dirty-worktree rule: tracked worktree and index must equal HEAD, no
//!   operation (merge, rebase) may be in progress, and no untracked file may
//!   exist under `lists/`, `context/`, or at `_space.toml`, else
//!   [`Error::DirtyWorktree`]. These prefixes compare ASCII-case-insensitively
//!   on every platform, because case-insensitive filesystems alias `Lists/`
//!   to `lists/`. Untracked files elsewhere are left alone. Before the first
//!   Commit only, an untracked `_space.toml` whose bytes equal the prepared
//!   write is accepted, because a Space cannot be opened without it on disk.
//! - (c) Path validation: each path must be `_space.toml`,
//!   `lists/<slug>/_list.toml`, `lists/<slug>/items/<ULID>.md`, or
//!   `context/<key>.md`; no path may repeat; deleted and renamed sources must
//!   exist in HEAD; no path may differ only by case from a path in HEAD; no
//!   existing worktree component may be a symlink. A written `_space.toml`
//!   must parse as the supported format with the current `id`, and
//!   `_space.toml` cannot be deleted or renamed away.
//! - (c2) Permission pre-check: the Grant is checked against the changes the
//!   request implies (a write of bytes identical to HEAD implies none), before
//!   any object is written. Every path of the actual diff comes from this set,
//!   so a denial here is one (g) would also make. An Agent deletion in a Space
//!   with `confirm_deletes = true` and no [`CommitRequest::deletes_confirmed`]
//!   returns [`Error::ConfirmationRequired`] here too.
//! - (d) Candidate tree: an in-memory SHA-256 index is loaded from the HEAD
//!   tree, blobs are written from the prepared bytes, and the tree is written to
//!   the object database (in memory for a request above the pack threshold).
//!   The repository's index file and worktree are not used,
//!   so worktree line endings and filters cannot affect the Commit.
//! - (e) Actual diff: HEAD tree to candidate tree with rename detection.
//! - (f) An empty diff returns [`Error::Validation`]; there are no empty Commits.
//! - (g) Permission: the Grant is checked against the actual diff, never the
//!   caller's claimed paths; this check is authoritative. The deletion
//!   confirmation rule is checked again on the actual diff: every `Deleted`
//!   path counts, including Context Entries; renames do not.
//! - (h) Commit: author and committer are the Actor; the message is the subject,
//!   one blank line, and the three trailers. The Commit object is written
//!   first; HEAD's branch is then moved by a compare-and-swap against the
//!   parent read in (a2) (an unborn branch must still be unborn). A lost race
//!   returns [`Error::HeadMoved`] and leaves HEAD, index, and worktree
//!   untouched; a branch ref lock held by another writer is a repository error.
//! - (i) Worktree: changed files are written or removed and the same paths are
//!   refreshed in the repository index, so worktree and index equal HEAD. The
//!   symlink check is repeated immediately before each write or removal, so a
//!   symlink created after (c) is never followed. Written files are
//!   non-executable and their index entries are pinned to mode `100644`, the
//!   mode of the candidate tree. Any failure here, including a symlink found by
//!   the repeated check, returns [`Error::Published`] carrying the Commit OID
//!   and Batch: the Commit exists and HEAD points at it, and the worktree must
//!   be reconciled with HEAD before the next write, which the dirty-worktree
//!   rule enforces.
//! - (j) The result carries the Batch and the 64-hex Commit OID.

use std::{
    collections::{HashMap, HashSet},
    fmt, fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    str::FromStr,
};

use git2::{
    Delta, DiffFindOptions, ErrorCode, Index, IndexEntry, IndexTime, ObjectFormat, Repository,
    RepositoryState, Status, StatusOptions, Tree,
};
use ulid::Ulid;

use crate::{
    Error, FORMAT, FormatState, Oid, SpaceManifest,
    actor::{Actor, ActorId, ActorKind, Clock},
    domain::parse_canonical_ulid,
    permission::{ChangeKind, Grant, PathChange},
    slug,
    space::Space,
    subject,
};

pub(crate) const TRAILER_ACTOR: &str = "MrLstr-Actor";
pub(crate) const TRAILER_BATCH: &str = "MrLstr-Batch";
pub(crate) const TRAILER_OP: &str = "MrLstr-Op";
pub(crate) const FILE_MODE: u32 = 0o100_644;
const SPACE_MANIFEST: &str = "_space.toml";

/// Largest byte count one [`FileChange`] may carry: 1 MiB.
pub const MAX_CHANGE_BYTES: usize = 1 << 20;
/// Largest byte count one [`CommitRequest`] may carry in total: 16 MiB.
pub const MAX_REQUEST_BYTES: usize = 16 << 20;

/// The `MrLstr-Op` vocabulary of M1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    /// Create a Space.
    InitSpace,
    /// Create a List.
    CreateList,
    /// Change a List's Fields, Views, Kind, or Commit Template.
    UpdateListSchema,
    /// Rename a List.
    RenameList,
    /// Delete a List.
    DeleteList,
    /// Add Items.
    AddItems,
    /// Update Items.
    UpdateItems,
    /// Delete Items.
    DeleteItems,
    /// Move Items between Lists.
    MoveItems,
    /// Revert one Commit.
    Revert,
    /// Revert every Commit of a Batch.
    UndoBatch,
    /// Restore a List from an earlier Commit.
    RestoreList,
    /// Set a Context Entry.
    ContextSet,
    /// Delete a Context Entry.
    ContextDelete,
    /// Migrate manifests to the current format.
    MigrateFormat,
    /// Create a saved View.
    CreateView,
    /// Update a saved View.
    UpdateView,
    /// Delete a saved View.
    DeleteView,
}

/// The object category an [`Op`] counts in its default subject.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ObjectCategory {
    /// Spaces.
    Space,
    /// Lists.
    List,
    /// Items.
    Item,
    /// Commits.
    Commit,
    /// Batches.
    Batch,
    /// Context Entries.
    ContextEntry,
    /// Manifests.
    Manifest,
    /// Saved Views.
    View,
}

impl ObjectCategory {
    /// Lowercase singular noun.
    pub const fn singular(self) -> &'static str {
        match self {
            Self::Space => "space",
            Self::List => "list",
            Self::Item => "item",
            Self::Commit => "commit",
            Self::Batch => "batch",
            Self::ContextEntry => "context entry",
            Self::Manifest => "manifest",
            Self::View => "view",
        }
    }

    /// Lowercase plural noun.
    pub const fn plural(self) -> &'static str {
        match self {
            Self::Space => "spaces",
            Self::List => "lists",
            Self::Item => "items",
            Self::Commit => "commits",
            Self::Batch => "batches",
            Self::ContextEntry => "context entries",
            Self::Manifest => "manifests",
            Self::View => "views",
        }
    }
}

const OPS: [Op; 18] = [
    Op::InitSpace,
    Op::CreateList,
    Op::UpdateListSchema,
    Op::RenameList,
    Op::DeleteList,
    Op::AddItems,
    Op::UpdateItems,
    Op::DeleteItems,
    Op::MoveItems,
    Op::Revert,
    Op::UndoBatch,
    Op::RestoreList,
    Op::ContextSet,
    Op::ContextDelete,
    Op::MigrateFormat,
    Op::CreateView,
    Op::UpdateView,
    Op::DeleteView,
];

impl Op {
    /// The `MrLstr-Op` trailer value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InitSpace => "init_space",
            Self::CreateList => "create_list",
            Self::UpdateListSchema => "update_list_schema",
            Self::RenameList => "rename_list",
            Self::DeleteList => "delete_list",
            Self::AddItems => "add_items",
            Self::UpdateItems => "update_items",
            Self::DeleteItems => "delete_items",
            Self::MoveItems => "move_items",
            Self::Revert => "revert",
            Self::UndoBatch => "undo_batch",
            Self::RestoreList => "restore_list",
            Self::ContextSet => "context_set",
            Self::ContextDelete => "context_delete",
            Self::MigrateFormat => "migrate_format",
            Self::CreateView => "create_view",
            Self::UpdateView => "update_view",
            Self::DeleteView => "delete_view",
        }
    }

    /// The object category counted by the default subject.
    pub const fn object(self) -> ObjectCategory {
        match self {
            Self::InitSpace => ObjectCategory::Space,
            Self::CreateList
            | Self::UpdateListSchema
            | Self::RenameList
            | Self::DeleteList
            | Self::RestoreList => ObjectCategory::List,
            Self::AddItems | Self::UpdateItems | Self::DeleteItems | Self::MoveItems => {
                ObjectCategory::Item
            }
            Self::Revert => ObjectCategory::Commit,
            Self::UndoBatch => ObjectCategory::Batch,
            Self::ContextSet | Self::ContextDelete => ObjectCategory::ContextEntry,
            Self::MigrateFormat => ObjectCategory::Manifest,
            Self::CreateView | Self::UpdateView | Self::DeleteView => ObjectCategory::View,
        }
    }
}

impl fmt::Display for Op {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for Op {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self, Error> {
        OPS.into_iter()
            .find(|op| op.as_str() == value)
            .ok_or_else(|| Error::Validation(format!("unknown MrLstr-Op {value:?}")))
    }
}

/// A Batch identity shared by the Commits of one logical operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Batch(Ulid);

impl Batch {
    /// A new Batch with a fresh ULID.
    #[expect(
        clippy::new_without_default,
        reason = "a Default Batch would hide that every call mints a fresh identity"
    )]
    pub fn new() -> Self {
        Self(Ulid::generate())
    }

    /// The Batch ULID.
    pub const fn id(self) -> Ulid {
        self.0
    }
}

impl From<Ulid> for Batch {
    fn from(id: Ulid) -> Self {
        Self(id)
    }
}

impl fmt::Display for Batch {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

/// One prepared file change; bytes come from the serializers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileChange {
    /// Create or replace a file.
    Write {
        /// Repository-relative `/` path.
        path: String,
        /// Exact file bytes.
        bytes: Vec<u8>,
    },
    /// Remove a file present in HEAD.
    Delete {
        /// Repository-relative `/` path.
        path: String,
    },
    /// Move a file present in HEAD, with its new bytes.
    Rename {
        /// Current path.
        from: String,
        /// New path.
        to: String,
        /// Exact bytes at the new path.
        bytes: Vec<u8>,
    },
}

/// A requested Commit: operation, Batch, subject, and prepared changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitRequest {
    /// Operation code for the `MrLstr-Op` trailer.
    pub op: Op,
    /// Batch for the `MrLstr-Batch` trailer.
    pub batch: Batch,
    /// Single-line subject, e.g. from [`subject::SubjectContext::default_subject`].
    pub subject: String,
    /// Prepared changes relative to HEAD.
    pub changes: Vec<FileChange>,
    /// A human confirmed the deletions of this request; required for an Agent
    /// deletion in a Space with `confirm_deletes = true`.
    pub deletes_confirmed: bool,
}

impl CommitRequest {
    /// A request in a new Batch.
    pub fn new(op: Op, subject: impl Into<String>, changes: Vec<FileChange>) -> Self {
        Self {
            op,
            batch: Batch::new(),
            subject: subject.into(),
            changes,
            deletes_confirmed: false,
        }
    }

    /// Record that a human confirmed this request's deletions.
    #[must_use]
    pub const fn with_deletes_confirmed(mut self, confirmed: bool) -> Self {
        self.deletes_confirmed = confirmed;
        self
    }

    /// Use an existing Batch, e.g. for the second Commit of a cross-Space move.
    #[must_use]
    pub const fn with_batch(mut self, batch: Batch) -> Self {
        self.batch = batch;
        self
    }
}

/// The value, Batch, and published Commit OIDs of a write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteResult<T> {
    /// Operation result.
    pub value: T,
    /// Batch of the published Commits.
    pub batch: Batch,
    /// Published Commit OIDs, oldest first.
    pub commits: Vec<Oid>,
}

/// Attribution parsed from a core Commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitMeta {
    /// Commit OID.
    pub oid: Oid,
    /// Subject line.
    pub subject: String,
    /// `MrLstr-Actor` identity.
    pub actor: ActorId,
    /// `MrLstr-Batch` identity.
    pub batch: Batch,
    /// `MrLstr-Op` code.
    pub op: Op,
}

impl CommitMeta {
    /// Parse attribution from a Commit.
    ///
    /// # Errors
    /// Returns [`Error::Validation`] if the message is not a core Commit message
    /// with exactly one of each trailer.
    pub fn from_commit(commit: &git2::Commit<'_>) -> Result<Self, Error> {
        let message = commit
            .message()
            .map_err(|_| Error::Validation("commit message is not UTF-8".into()))?;
        let (subject, actor, batch, op) = parse_message(message)?;
        Ok(Self {
            oid: Oid::from_git(commit.id())?,
            subject,
            actor,
            batch,
            op,
        })
    }

    /// Read attribution of a Commit in a Space.
    ///
    /// # Errors
    /// Returns repository errors for unknown OIDs and validation errors for
    /// non-core messages.
    pub fn read(space: &Space, oid: &Oid) -> Result<Self, Error> {
        let repository = open_repository(space)?;
        let commit = repository.find_commit(oid.to_git()?)?;
        Self::from_commit(&commit)
    }
}

/// Format a core Commit message: subject, one blank line, three trailers.
///
/// # Errors
/// Returns [`Error::Validation`] for an invalid subject.
pub fn format_message(
    subject: &str,
    actor: ActorId,
    batch: Batch,
    op: Op,
) -> Result<String, Error> {
    subject::validate_subject(subject)?;
    Ok(format!(
        "{subject}\n\n{TRAILER_ACTOR}: {actor}\n{TRAILER_BATCH}: {batch}\n{TRAILER_OP}: {op}\n"
    ))
}

fn parse_message(message: &str) -> Result<(String, ActorId, Batch, Op), Error> {
    let subject = message.split('\n').next().unwrap_or_default().to_owned();
    subject::validate_subject(&subject)?;
    let trailers = git2::message_trailers_strs(message)?;
    let mut actor = None;
    let mut batch = None;
    let mut op = None;
    for (key, value) in trailers.iter() {
        let slot = match key {
            TRAILER_ACTOR => &mut actor,
            TRAILER_BATCH => &mut batch,
            TRAILER_OP => &mut op,
            _ => continue,
        };
        if slot.replace(value.to_owned()).is_some() {
            return Err(Error::Validation(format!("duplicate trailer {key}")));
        }
    }
    let missing = |key: &str| Error::Validation(format!("missing trailer {key}"));
    let actor = actor.ok_or_else(|| missing(TRAILER_ACTOR))?.parse()?;
    let batch = batch.ok_or_else(|| missing(TRAILER_BATCH))?;
    let parsed = parse_canonical_ulid(&batch)
        .map_err(|_| Error::Validation(format!("invalid trailer {TRAILER_BATCH}")))?;
    let op = op.ok_or_else(|| missing(TRAILER_OP))?.parse()?;
    Ok((subject, actor, Batch(parsed), op))
}

/// Publishes attributed Commits in one Space.
pub struct Writer<'a> {
    space: &'a Space,
    clock: Clock,
    before_publish: Option<&'a dyn Fn()>,
    expected_head: Option<ExpectedHead>,
}

/// The branch state a pinned Writer requires when it prepares.
#[derive(Debug, Clone)]
enum ExpectedHead {
    Unborn,
    At(Oid),
}

impl fmt::Debug for Writer<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Writer")
            .field("space", &self.space)
            .field("clock", &self.clock)
            .field("before_publish", &self.before_publish.is_some())
            .field("expected_head", &self.expected_head)
            .finish()
    }
}

struct Preflight {
    repository: Repository,
    parent: Option<git2::Oid>,
    manifest: SpaceManifest,
    signature: git2::Signature<'static>,
}

impl<'a> Writer<'a> {
    /// A Writer using the system clock.
    pub const fn new(space: &'a Space) -> Self {
        Self {
            space,
            clock: Clock::System,
            before_publish: None,
            expected_head: None,
        }
    }

    /// Require HEAD's branch to point at `head` when the request is prepared,
    /// else [`Error::HeadMoved`], for callers that derived the changes from
    /// that Commit rather than from whatever HEAD is when the Writer runs.
    #[must_use]
    pub fn with_expected_head(mut self, head: Oid) -> Self {
        self.expected_head = Some(ExpectedHead::At(head));
        self
    }

    /// Require HEAD's branch to be unborn when the request is prepared, else
    /// [`Error::HeadMoved`]; the counterpart of [`Self::with_expected_head`]
    /// for changes derived from a Space with no Commits.
    #[must_use]
    pub fn with_expected_unborn(mut self) -> Self {
        self.expected_head = Some(ExpectedHead::Unborn);
        self
    }

    /// Run `hook` after the Commit object is written and before HEAD moves,
    /// so tests can move HEAD underneath a prepared write.
    #[doc(hidden)]
    #[must_use]
    pub fn with_before_publish(mut self, hook: &'a dyn Fn()) -> Self {
        self.before_publish = Some(hook);
        self
    }

    /// Use a fixed clock for deterministic signatures.
    #[must_use]
    pub const fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    /// Validate a request without writing objects, files, index entries, or HEAD.
    ///
    /// Cross-Space operations call this on both sides before publication.
    /// Publication repeats every check because external state can change.
    ///
    /// # Errors
    /// The pre-publication errors of [`Self::commit`]: [`Error::Format`],
    /// [`Error::DirtyWorktree`], [`Error::Validation`], [`Error::NotFound`],
    /// [`Error::Permission`], [`Error::ConfirmationRequired`], and repository
    /// or filesystem errors.
    pub fn preflight(
        &self,
        actor: &Actor,
        grant: &Grant,
        request: &CommitRequest,
    ) -> Result<(), Error> {
        self.prepare(actor, grant, request).map(drop)
    }

    fn prepare(
        &self,
        actor: &Actor,
        grant: &Grant,
        request: &CommitRequest,
    ) -> Result<Preflight, Error> {
        let manifest = self.space.writable_manifest()?;
        if self.space.id() != Some(grant.space_id()) || grant.actor() != actor.identity() {
            return Err(Error::Permission {
                path: String::new(),
                level: crate::RuleLevel::None,
            });
        }
        subject::validate_subject(&request.subject)?;
        check_sizes(&request.changes)?;
        let signature = actor.signature(self.clock)?;
        let repository = open_repository(self.space)?;
        let parent = match repository.head() {
            Ok(head) => Some(head.peel_to_commit()?.id()),
            Err(error) if error.code() == ErrorCode::UnbornBranch => None,
            Err(error) => return Err(error.into()),
        };
        if let Some(expected) = &self.expected_head {
            let actual = parent.map(Oid::from_git).transpose()?;
            let expected = match expected {
                ExpectedHead::Unborn => None,
                ExpectedHead::At(head) => Some(head),
            };
            if actual.as_ref() != expected {
                return Err(Error::HeadMoved {
                    expected: expected.cloned(),
                    actual,
                });
            }
        }
        let head = parent
            .map(|id| repository.find_commit(id)?.tree())
            .transpose()?;
        if repository.head_detached()? {
            return Err(Error::Validation("HEAD must be on a branch".into()));
        }
        ensure_clean(
            &repository,
            self.space.root(),
            head.is_none(),
            &request.changes,
        )?;
        validate_changes(self.space.root(), head.as_ref(), &request.changes)?;
        reject_case_aliases(&repository, head.as_ref(), &request.changes)?;
        check_space_manifest(&manifest, &request.changes)?;
        let requested = requested_changes(head.as_ref(), &request.changes)?;
        let mut claimed = HashSet::new();
        grant.check_commit(&requested, |path| {
            let bytes = request.changes.iter().find_map(|change| match change {
                FileChange::Write { path: at, bytes }
                | FileChange::Rename { to: at, bytes, .. }
                    if at == path =>
                {
                    Some(bytes.as_slice())
                }
                _ => None,
            });
            fresh_list(&repository, head.as_ref(), bytes, &mut claimed)
        })?;
        confirm_deletions(actor, &manifest, request, &requested)?;
        if requested.is_empty() {
            return Err(Error::Validation("no changes to commit".into()));
        }
        drop(head);
        Ok(Preflight {
            repository,
            parent,
            manifest,
            signature,
        })
    }

    /// Commit prepared changes as `actor` under `grant`; see the module docs
    /// for the exact order of checks.
    ///
    /// The value is the actual tree diff that was committed.
    ///
    /// # Errors
    /// [`Error::Format`], [`Error::DirtyWorktree`], [`Error::Validation`],
    /// [`Error::NotFound`], [`Error::Permission`], or
    /// [`Error::ConfirmationRequired`] before publication; repository or
    /// filesystem errors before publication; [`Error::HeadMoved`] when HEAD's
    /// branch moved after it was read, so nothing was published; and
    /// [`Error::Published`] when the Commit is published but the worktree or
    /// index update failed.
    pub fn commit(
        &self,
        actor: &Actor,
        grant: &Grant,
        request: &CommitRequest,
    ) -> Result<WriteResult<Vec<PathChange>>, Error> {
        let Preflight {
            repository,
            parent,
            manifest,
            signature,
        } = self.prepare(actor, grant, request)?;
        let head_commit = parent.map(|id| repository.find_commit(id)).transpose()?;
        let head_tree = head_commit.as_ref().map(git2::Commit::tree).transpose()?;
        let root = self.space.root();

        let odb = repository.odb()?;
        let mempack = if request.changes.len() > PACK_THRESHOLD {
            Some(odb.add_new_mempack_backend(MEMPACK_PRIORITY)?)
        } else {
            None
        };

        // (d) candidate tree
        let (candidate, written) =
            candidate_tree(&repository, head_tree.as_ref(), &request.changes)?;
        let candidate = repository.find_tree(candidate)?;

        // (e) actual diff
        let changes = tree_diff(&repository, head_tree.as_ref(), &candidate)?;

        // (f) no empty Commits
        if changes.is_empty() {
            return Err(Error::Validation("no changes to commit".into()));
        }

        // (g) permission and deletion confirmation on the actual diff
        let mut claimed = HashSet::new();
        grant.check_commit(&changes, |path| {
            let blob = candidate
                .get_path(Path::new(path))
                .ok()
                .map(|entry| repository.find_blob(entry.id()))
                .transpose()?;
            fresh_list(
                &repository,
                head_tree.as_ref(),
                blob.as_ref().map(git2::Blob::content),
                &mut claimed,
            )
        })?;
        confirm_deletions(actor, &manifest, request, &changes)?;

        // (h) publish
        let message = format_message(
            &request.subject,
            actor.identity(),
            request.batch,
            request.op,
        )?;
        let parents: Vec<&git2::Commit<'_>> = head_commit.iter().collect();
        let oid =
            repository.commit(None, &signature, &signature, &message, &candidate, &parents)?;
        if let Some(mempack) = &mempack {
            write_pack(&repository, &odb, mempack)?;
        }
        if let Some(hook) = self.before_publish {
            hook();
        }
        move_branch(&repository, parent, oid, &request.subject)?;

        // (i) worktree and index follow HEAD
        let oid = Oid::from_git(oid)?;
        update_worktree(&repository, root, &candidate, &written, &changes).map_err(|source| {
            Error::Published {
                oid: oid.clone(),
                batch: request.batch,
                source: Box::new(source),
            }
        })?;

        // (j)
        Ok(WriteResult {
            value: changes,
            batch: request.batch,
            commits: vec![oid],
        })
    }
}

/// Requests with more changes than this write their objects as one packfile:
/// a loose object costs one file create and rename each, which dominates
/// large requests on APFS and NTFS. Smaller requests stay loose so ordinary
/// edits do not accumulate many tiny packs.
const PACK_THRESHOLD: usize = 64;
/// Above libgit2's loose (1) and pack (2) backends, so new objects land in
/// memory; objects that already exist are only freshened, never duplicated.
const MEMPACK_PRIORITY: i32 = 1000;

/// Move every object held in `mempack` into one indexed packfile.
fn write_pack(
    repository: &Repository,
    odb: &git2::Odb<'_>,
    mempack: &git2::Mempack<'_>,
) -> Result<(), Error> {
    let mut pack = git2::Buf::new();
    mempack.dump(repository, &mut pack)?;
    let mut writer = odb.packwriter()?;
    std::io::Write::write_all(&mut writer, &pack)?;
    writer.commit()?;
    mempack.reset()?;
    Ok(())
}

/// Point HEAD's branch at `new` only if it still points at `expected`.
fn move_branch(
    repository: &Repository,
    expected: Option<git2::Oid>,
    new: git2::Oid,
    subject: &str,
) -> Result<(), Error> {
    let head = repository.find_reference("HEAD")?;
    let branch = head
        .symbolic_target()?
        .ok_or_else(|| Error::Validation("HEAD must be on a branch".into()))?
        .to_owned();
    let moved = match expected {
        Some(expected) => repository
            .reference_matching(&branch, new, true, expected, &format!("commit: {subject}"))
            .map(drop),
        None => repository
            .reference(&branch, new, false, &format!("commit (initial): {subject}"))
            .map(drop),
    };
    match moved {
        Ok(()) => Ok(()),
        // A held ref lock stays a repository error: the tip may not have moved.
        Err(error) if matches!(error.code(), ErrorCode::Modified | ErrorCode::Exists) => {
            let actual = match repository.refname_to_id(&branch) {
                Ok(id) => Some(Oid::from_git(id)?),
                Err(error) if error.code() == ErrorCode::NotFound => None,
                Err(error) => return Err(error.into()),
            };
            Err(Error::HeadMoved {
                expected: expected.map(Oid::from_git).transpose()?,
                actual,
            })
        }
        Err(error) => Err(error.into()),
    }
}

fn check_sizes(changes: &[FileChange]) -> Result<(), Error> {
    let mut total = 0_usize;
    for change in changes {
        let bytes = match change {
            FileChange::Write { bytes, .. } | FileChange::Rename { bytes, .. } => bytes.len(),
            FileChange::Delete { .. } => 0,
        };
        if bytes > MAX_CHANGE_BYTES {
            return Err(Error::Validation("file change exceeds 1 MiB".into()));
        }
        total += bytes;
        if total > MAX_REQUEST_BYTES {
            return Err(Error::Validation("commit request exceeds 16 MiB".into()));
        }
    }
    Ok(())
}

/// A written `_space.toml` must keep the supported format and the current
/// `id`; the manifest itself cannot be removed.
fn check_space_manifest(current: &SpaceManifest, changes: &[FileChange]) -> Result<(), Error> {
    for change in changes {
        let (written, removed) = match change {
            FileChange::Write { path, bytes } => (Some((path, bytes)), None),
            FileChange::Delete { path } => (None, Some(path)),
            FileChange::Rename { from, to, bytes } => (Some((to, bytes)), Some(from)),
        };
        if removed.is_some_and(|path| path == SPACE_MANIFEST) {
            return Err(Error::Validation("space manifest cannot be removed".into()));
        }
        let Some((_, bytes)) = written.filter(|(path, _)| *path == SPACE_MANIFEST) else {
            continue;
        };
        let text = std::str::from_utf8(bytes)
            .map_err(|_| Error::Validation("space manifest is not UTF-8".into()))?;
        match SpaceManifest::read(text)? {
            FormatState::Supported(next) if next.id == current.id => {}
            FormatState::Supported(_) => {
                return Err(Error::Validation("space manifest id is immutable".into()));
            }
            FormatState::ReadOnly { found, .. } => {
                return Err(Error::Validation(format!(
                    "space manifest format {found} is not the supported format {FORMAT}"
                )));
            }
        }
    }
    Ok(())
}

/// An Agent deletion in a Space with `confirm_deletes` needs a human
/// confirmation. Renames are not deletions; a removed Context Entry is.
fn confirm_deletions(
    actor: &Actor,
    manifest: &SpaceManifest,
    request: &CommitRequest,
    changes: &[PathChange],
) -> Result<(), Error> {
    if actor.identity().kind() != ActorKind::Agent
        || !manifest.confirm_deletes
        || request.deletes_confirmed
    {
        return Ok(());
    }
    let paths: Vec<String> = changes
        .iter()
        .filter(|change| change.kind == ChangeKind::Deleted)
        .map(|change| change.path.clone())
        .collect();
    if paths.is_empty() {
        Ok(())
    } else {
        Err(Error::ConfirmationRequired { paths })
    }
}

/// Whether a List manifest with content `bytes` is a supported
/// [`ListManifest`](crate::ListManifest) whose ULID no List in `head` has and
/// no other manifest added by the same Commit claims. Missing, undecodable,
/// or future-format content is not fresh: the ADR 0004 exception never lifts
/// a level on guesswork, so such a Commit is refused at the manifest's rule
/// level rather than published as a manifest the Space cannot open.
fn fresh_list(
    repository: &Repository,
    head: Option<&Tree<'_>>,
    bytes: Option<&[u8]>,
    claimed: &mut HashSet<Ulid>,
) -> Result<bool, Error> {
    let Some(text) = bytes.and_then(|bytes| std::str::from_utf8(bytes).ok()) else {
        return Ok(false);
    };
    let Ok(manifest) = crate::ListManifest::parse(text) else {
        return Ok(false);
    };
    if !claimed.insert(manifest.id) {
        return Ok(false);
    }
    match head {
        None => Ok(true),
        Some(tree) => Ok(crate::history::find_list(repository, tree, manifest.id)?.is_none()),
    }
}

/// The path changes a validated request implies relative to HEAD.
fn requested_changes(
    head: Option<&Tree<'_>>,
    changes: &[FileChange],
) -> Result<Vec<PathChange>, Error> {
    let head_entry = |path: &str| head.and_then(|tree| tree.get_path(Path::new(path)).ok());
    let mut implied = Vec::new();
    for change in changes {
        let (path, bytes, from) = match change {
            FileChange::Write { path, bytes } => (path, bytes, None),
            FileChange::Delete { path } => {
                implied.push(PathChange {
                    path: path.clone(),
                    kind: ChangeKind::Deleted,
                });
                continue;
            }
            FileChange::Rename { from, to, bytes } => (to, bytes, Some(from)),
        };
        let existing = head_entry(path);
        let kind = match (from, &existing) {
            (Some(from), _) => ChangeKind::Renamed { from: from.clone() },
            (None, Some(entry)) => {
                let id = git2::Oid::hash_object_ext(
                    git2::ObjectType::Blob,
                    bytes,
                    ObjectFormat::Sha256,
                )?;
                if entry.id() == id && u32::try_from(entry.filemode()) == Ok(FILE_MODE) {
                    continue;
                }
                ChangeKind::Modified
            }
            (None, None) => ChangeKind::Added,
        };
        implied.push(PathChange {
            path: path.clone(),
            kind,
        });
    }
    Ok(implied)
}

pub(crate) fn open_repository(space: &Space) -> Result<Repository, Error> {
    let repository = Repository::open(space.root())?;
    if repository.object_format() != ObjectFormat::Sha256 {
        return Err(Error::Validation(
            "space must be a SHA-256 repository".into(),
        ));
    }
    Ok(repository)
}

fn is_managed(path: &str) -> bool {
    let starts_with = |prefix: &str| {
        path.get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    };
    path.eq_ignore_ascii_case(SPACE_MANIFEST) || starts_with("lists/") || starts_with("context/")
}

fn ensure_clean(
    repository: &Repository,
    root: &Path,
    unborn: bool,
    changes: &[FileChange],
) -> Result<(), Error> {
    if repository.state() != RepositoryState::Clean {
        return Err(Error::DirtyWorktree);
    }
    let mut options = StatusOptions::new();
    options
        .include_untracked(true)
        .recurse_untracked_dirs(true)
        .include_ignored(true)
        .recurse_ignored_dirs(true)
        .exclude_submodules(false);
    let statuses = repository.statuses(Some(&mut options))?;
    for entry in statuses.iter() {
        let status = entry.status();
        let path = std::str::from_utf8(entry.path_bytes()).map_err(|_| Error::DirtyWorktree)?;
        // An untracked .gitignore must not hide files the Writer would overwrite.
        if status == Status::WT_NEW || status == Status::IGNORED {
            let first_manifest =
                unborn && path == SPACE_MANIFEST && prepared_equals_disk(root, path, changes);
            if is_managed(path) && !first_manifest {
                return Err(Error::DirtyWorktree);
            }
        } else if !status.is_empty() {
            return Err(Error::DirtyWorktree);
        }
    }
    Ok(())
}

fn prepared_equals_disk(root: &Path, path: &str, changes: &[FileChange]) -> bool {
    changes.iter().any(|change| match change {
        FileChange::Write {
            path: target,
            bytes,
        }
        | FileChange::Rename {
            to: target, bytes, ..
        } => target == path && fs::read(worktree_path(root, path)).is_ok_and(|disk| disk == *bytes),
        FileChange::Delete { .. } => false,
    })
}

fn validate_changes(
    root: &Path,
    head: Option<&Tree<'_>>,
    changes: &[FileChange],
) -> Result<(), Error> {
    if changes.is_empty() {
        return Err(Error::Validation("no changes to commit".into()));
    }
    let mut seen = HashSet::new();
    for change in changes {
        let (written, removed) = match change {
            FileChange::Write { path, .. } => (Some(path), None),
            FileChange::Delete { path } => (None, Some(path)),
            FileChange::Rename { from, to, .. } => (Some(to), Some(from)),
        };
        for path in written.into_iter().chain(removed) {
            validate_path(path)?;
            if !seen.insert(path.as_str()) {
                return Err(Error::Validation(format!(
                    "path {path:?} appears in more than one change"
                )));
            }
            ensure_no_symlink(root, path)?;
        }
        if let Some(path) = removed
            && !head.is_some_and(|tree| {
                tree.get_path(Path::new(path))
                    .is_ok_and(|entry| entry.kind() == Some(git2::ObjectType::Blob))
            })
        {
            return Err(Error::NotFound);
        }
    }
    Ok(())
}

/// Validate a managed Space file path.
///
/// Accepted shapes are `_space.toml`, `lists/<slug>/_list.toml`,
/// `lists/<slug>/items/<ULID>.md`, and `context/<key>.md`, with `/` separators.
///
/// # Errors
/// Returns [`Error::Validation`] for any other path, including traversal,
/// backslashes, empty components, and non-canonical ULIDs.
pub fn validate_path(path: &str) -> Result<(), Error> {
    let invalid = || Error::Validation(format!("invalid Space path {path:?}"));
    if path.contains(['\\', '\0', ':']) {
        return Err(invalid());
    }
    let parts: Vec<&str> = path.split('/').collect();
    let valid = match parts.as_slice() {
        ["_space.toml"] => true,
        ["lists", list, "_list.toml"] => slug::validate(list).is_ok(),
        ["lists", list, "items", file] => {
            slug::validate(list).is_ok()
                && file
                    .strip_suffix(".md")
                    .is_some_and(|id| parse_canonical_ulid(id).is_ok())
        }
        ["context", file] => file
            .strip_suffix(".md")
            .is_some_and(|key| slug::validate(key).is_ok()),
        _ => false,
    };
    if valid { Ok(()) } else { Err(invalid()) }
}

fn worktree_path(root: &Path, path: &str) -> PathBuf {
    path.split('/')
        .fold(root.to_path_buf(), |mut joined, part| {
            joined.push(part);
            joined
        })
}

fn ensure_no_symlink(root: &Path, path: &str) -> Result<(), Error> {
    let mut current = root.to_path_buf();
    for part in path.split('/') {
        current.push(part);
        match current.symlink_metadata() {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(Error::Validation(format!(
                    "path {path:?} passes through a symlink"
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

/// Reject requested paths that differ only by case from a path in HEAD: on a
/// case-insensitive filesystem both would name one worktree file.
fn reject_case_aliases(
    repository: &Repository,
    head: Option<&Tree<'_>>,
    changes: &[FileChange],
) -> Result<(), Error> {
    let Some(head) = head else {
        return Ok(());
    };
    let mut listings: HashMap<String, HashMap<String, String>> = HashMap::new();
    for change in changes {
        let paths = match change {
            FileChange::Write { path, .. } | FileChange::Delete { path } => [Some(path), None],
            FileChange::Rename { from, to, .. } => [Some(from), Some(to)],
        };
        for path in paths.into_iter().flatten() {
            let mut directory = String::new();
            for part in path.split('/') {
                if !listings.contains_key(&directory) {
                    let listing = directory_listing(repository, head, &directory)?;
                    listings.insert(directory.clone(), listing);
                }
                let Some(existing) = listings
                    .get(&directory)
                    .and_then(|listing| listing.get(&part.to_ascii_lowercase()))
                else {
                    break;
                };
                if existing.as_str() != part {
                    return Err(Error::Validation(format!(
                        "path {path:?} differs only by case from a tracked path"
                    )));
                }
                if !directory.is_empty() {
                    directory.push('/');
                }
                directory.push_str(part);
            }
        }
    }
    Ok(())
}

/// Lowercased name to actual name for one directory of a tree.
fn directory_listing(
    repository: &Repository,
    head: &Tree<'_>,
    directory: &str,
) -> Result<HashMap<String, String>, Error> {
    let names = |tree: &Tree<'_>| {
        tree.iter()
            .filter_map(|entry| entry.name().ok().map(str::to_owned))
            .map(|name| (name.to_ascii_lowercase(), name))
            .collect()
    };
    if directory.is_empty() {
        return Ok(names(head));
    }
    let Ok(entry) = head.get_path(Path::new(directory)) else {
        return Ok(HashMap::new());
    };
    match entry.to_object(repository)?.into_tree() {
        Ok(tree) => Ok(names(&tree)),
        Err(_) => Ok(HashMap::new()),
    }
}

/// Blob OID and committed bytes of each file a request writes, by
/// repository-relative path.
type WrittenBlobs<'a> = HashMap<&'a str, (git2::Oid, &'a [u8])>;

fn candidate_tree<'a>(
    repository: &Repository,
    head: Option<&Tree<'_>>,
    changes: &'a [FileChange],
) -> Result<(git2::Oid, WrittenBlobs<'a>), Error> {
    let mut index = Index::new_ext(ObjectFormat::Sha256)?;
    if let Some(tree) = head {
        index.read_tree(tree)?;
    }
    let mut written = WrittenBlobs::with_capacity(changes.len());
    let mut add = |path: &'a str, bytes: &'a [u8]| -> Result<(), Error> {
        let id = repository.blob(bytes)?;
        written.insert(path, (id, bytes));
        let entry = IndexEntry {
            ctime: IndexTime::new(0, 0),
            mtime: IndexTime::new(0, 0),
            dev: 0,
            ino: 0,
            mode: FILE_MODE,
            uid: 0,
            gid: 0,
            file_size: u32::try_from(bytes.len())
                .map_err(|_| Error::Validation("file exceeds 4 GiB".into()))?,
            id,
            flags: 0,
            flags_extended: 0,
            path: path.as_bytes().to_vec(),
        };
        index.add(&entry)?;
        Ok(())
    };
    let mut removals = Vec::new();
    for change in changes {
        match change {
            FileChange::Write { path, bytes } => add(path, bytes)?,
            FileChange::Delete { path } => removals.push(path),
            FileChange::Rename { from, to, bytes } => {
                removals.push(from);
                add(to, bytes)?;
            }
        }
    }
    for path in removals {
        index.remove(Path::new(path), 0)?;
    }
    Ok((index.write_tree_to(repository)?, written))
}

pub(crate) fn tree_diff(
    repository: &Repository,
    head: Option<&Tree<'_>>,
    candidate: &Tree<'_>,
) -> Result<Vec<PathChange>, Error> {
    let mut diff = repository.diff_tree_to_tree(head, Some(candidate), None)?;
    let mut find = DiffFindOptions::new();
    find.renames(true);
    diff.find_similar(Some(&mut find))?;
    let path_of = |file: git2::DiffFile<'_>| -> Result<String, Error> {
        file.path_bytes()
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .map(str::to_owned)
            .ok_or_else(|| Error::Validation("diff path is not UTF-8".into()))
    };
    diff.deltas()
        .map(|delta| {
            let (path, kind) = match delta.status() {
                Delta::Added => (path_of(delta.new_file())?, ChangeKind::Added),
                Delta::Deleted => (path_of(delta.old_file())?, ChangeKind::Deleted),
                Delta::Modified | Delta::Typechange => {
                    (path_of(delta.new_file())?, ChangeKind::Modified)
                }
                Delta::Renamed => (
                    path_of(delta.new_file())?,
                    ChangeKind::Renamed {
                        from: path_of(delta.old_file())?,
                    },
                ),
                status => {
                    return Err(Error::Validation(format!(
                        "unexpected tree diff status {status:?}"
                    )));
                }
            };
            Ok(PathChange { path, kind })
        })
        .collect()
}

fn update_worktree(
    repository: &Repository,
    root: &Path,
    tree: &Tree<'_>,
    written: &WrittenBlobs<'_>,
    changes: &[PathChange],
) -> Result<(), Error> {
    // A symlink may appear after (c); never follow one into another location.
    let recheck = |path: &str| ensure_no_symlink(root, path);
    let mut index = repository.index()?;
    let mut directories = HashSet::new();
    for change in changes {
        if let ChangeKind::Renamed { from } = &change.kind {
            recheck(from)?;
            remove_file(root, from)?;
            index.remove_path(Path::new(from))?;
        }
        if change.kind == ChangeKind::Deleted {
            recheck(&change.path)?;
            remove_file(root, &change.path)?;
            index.remove_path(Path::new(&change.path))?;
            continue;
        }
        // Full-path tree lookups reparse large subtrees on every call, and
        // reading blobs back inflates each object, so the OIDs and bytes the
        // candidate tree was built from are reused instead.
        let blob;
        let (id, bytes) = if let Some(&(id, bytes)) = written.get(change.path.as_str()) {
            (id, bytes)
        } else {
            let id = tree.get_path(Path::new(&change.path))?.id();
            blob = repository.find_blob(id)?;
            (id, blob.content())
        };
        let target = worktree_path(root, &change.path);
        recheck(&change.path)?;
        // The recheck above still runs before every write, so a directory
        // replaced by a symlink after it was created here is never followed.
        if let Some(parent) = target.parent()
            && !directories.contains(parent)
        {
            fs::create_dir_all(parent)?;
            directories.insert(parent.to_path_buf());
        }
        // Committed bytes are written verbatim: no smudge or EOL filters.
        let metadata = write_file(&target, bytes)?;
        // The index names the committed blob and mode directly; re-reading
        // and re-hashing the file through add_path is unnecessary and slow.
        index.add(&stat_entry(&metadata, &change.path, id)?)?;
    }
    index.write()?;
    Ok(())
}

/// An index entry for a just-written worktree file holding blob `id`.
///
/// Stat fields follow libgit2's own conversion so status can trust them
/// without rehashing; a field it cannot match only costs a content check.
fn stat_entry(metadata: &fs::Metadata, path: &str, id: git2::Oid) -> Result<IndexEntry, Error> {
    let time = |time: std::io::Result<std::time::SystemTime>| -> IndexTime {
        let since = time
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .unwrap_or_default();
        // The index format stores 32-bit seconds; Git truncates the same way.
        #[expect(
            clippy::cast_possible_truncation,
            reason = "Git's index format truncates seconds to 32 bits"
        )]
        IndexTime::new(since.as_secs() as i32, since.subsec_nanos())
    };
    let (ctime, dev, ino, uid, gid) = stat_ids(metadata);
    Ok(IndexEntry {
        ctime: ctime.map_or_else(|| time(metadata.created()), |ctime| time(Ok(ctime))),
        mtime: time(metadata.modified()),
        dev,
        ino,
        mode: FILE_MODE,
        uid,
        gid,
        file_size: u32::try_from(metadata.len())
            .map_err(|_| Error::Validation("file exceeds 4 GiB".into()))?,
        id,
        flags: 0,
        flags_extended: 0,
        path: path.as_bytes().to_vec(),
    })
}

/// Change time, device, inode, owner, and group as libgit2 records them.
#[cfg(unix)]
#[expect(
    clippy::cast_possible_truncation,
    reason = "the index format stores 32-bit device, inode, and owner fields"
)]
fn stat_ids(metadata: &fs::Metadata) -> (Option<std::time::SystemTime>, u32, u32, u32, u32) {
    use std::os::unix::fs::MetadataExt;
    let ctime = u64::try_from(metadata.ctime()).ok().map(|seconds| {
        std::time::UNIX_EPOCH
            + std::time::Duration::new(
                seconds,
                u32::try_from(metadata.ctime_nsec()).unwrap_or_default(),
            )
    });
    (
        ctime,
        metadata.dev() as u32,
        metadata.ino() as u32,
        metadata.uid(),
        metadata.gid(),
    )
}

/// libgit2 on Windows records creation time as ctime and no device, inode,
/// owner, or group.
#[cfg(not(unix))]
const fn stat_ids(_metadata: &fs::Metadata) -> (Option<std::time::SystemTime>, u32, u32, u32, u32) {
    (None, 0, 0, 0, 0)
}

/// Write `bytes` to `target` as a non-executable file and return its
/// metadata after the write.
///
/// The metadata comes from the open handle: a second path lookup would cost
/// another open on Windows and could observe a different file.
fn write_file(target: &Path, bytes: &[u8]) -> Result<fs::Metadata, Error> {
    let mut file = fs::File::create(target)?;
    std::io::Write::write_all(&mut file, bytes)?;
    clear_executable(&file)?;
    Ok(file.metadata()?)
}

#[cfg(unix)]
fn clear_executable(file: &fs::File) -> Result<(), Error> {
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = file.metadata()?.permissions();
    let mode = permissions.mode();
    if mode & 0o111 != 0 {
        permissions.set_mode(mode & !0o111);
        file.set_permissions(permissions)?;
    }
    Ok(())
}

#[cfg(not(unix))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "matches the unix signature; other platforms have no executable bit"
)]
const fn clear_executable(_file: &fs::File) -> Result<(), Error> {
    Ok(())
}

fn remove_file(root: &Path, path: &str) -> Result<(), Error> {
    let target = worktree_path(root, path);
    match fs::remove_file(&target) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    // Git does not track directories; drop the ones this removal emptied.
    let mut directory = target.parent();
    while let Some(current) = directory {
        if current == root || fs::remove_dir(current).is_err() {
            break;
        }
        directory = current.parent();
    }
    Ok(())
}
#[cfg(all(test, any(unix, windows)))]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn link_dir(target: &Path, link: &Path) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link)
        }
        // Junctions need no privilege and are name-surrogate reparse points,
        // which std reports as symlinks.
        #[cfg(windows)]
        {
            let status = std::process::Command::new("cmd")
                .arg("/C")
                .arg("mklink")
                .arg("/J")
                .arg(link)
                .arg(target)
                .output()?
                .status;
            if status.success() {
                Ok(())
            } else {
                Err(std::io::Error::other("mklink /J failed"))
            }
        }
    }

    #[test]
    fn worktree_update_rechecks_symlinks_before_writing() -> TestResult {
        let dir = tempfile::tempdir()?;
        let outside = tempfile::tempdir()?;
        crate::repository::init(dir.path())?;
        let repository = Repository::open(dir.path())?;
        let path = "lists/reading/items/01ARZ3NDEKTSV4RRFFQ69G5FAY.md";
        let changes = [FileChange::Write {
            path: path.into(),
            bytes: b"x\n".to_vec(),
        }];
        let (tree, written) = candidate_tree(&repository, None, &changes)?;
        let tree = repository.find_tree(tree)?;
        // Simulates a symlink created between path validation and publication.
        fs::create_dir(dir.path().join("lists"))?;
        link_dir(outside.path(), &dir.path().join("lists").join("reading"))?;
        let result = update_worktree(
            &repository,
            dir.path(),
            &tree,
            &written,
            &[PathChange {
                path: path.into(),
                kind: ChangeKind::Added,
            }],
        );
        assert!(
            matches!(&result, Err(Error::Validation(message)) if message.contains("symlink")),
            "{result:?}"
        );
        assert_eq!(
            fs::read_dir(outside.path())?.count(),
            0,
            "nothing was written through the link"
        );
        Ok(())
    }
}

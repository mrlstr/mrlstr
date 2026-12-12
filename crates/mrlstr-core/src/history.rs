//! History: read the Commit log, revert one Commit, undo a Batch, restore a List.
//!
//! Every write here prepares ordinary [`FileChange`]s and publishes them through
//! [`Writer`], so permission on the actual tree diff, deletion confirmation for
//! Agents, the dirty-worktree rule, and the HEAD compare-and-swap all apply.
//! Each write holds [`Space::lock_writes`] from reading HEAD through
//! publication and pins the Writer to the HEAD it computed against
//! ([`Writer::with_expected_head`]), so changes derived from one HEAD are never
//! applied on top of another.
//!
//! Revert and undo simulate a three-way merge per path, in memory, without the
//! worktree or the repository index: for every path the reverted Commit
//! changed, the current state must still be the Commit's result (then the
//! parent's version is restored) or already be the parent's version (then the
//! path is left alone). Anything else is a conflict. There is no line-level
//! merging, so a later edit of a reverted file always conflicts; conflicts
//! abort with [`Error::Conflict`] before any object is written and never
//! produce conflict markers.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
};

use git2::{ObjectType, Repository, Tree, TreeWalkMode, TreeWalkResult};
use ulid::Ulid;

use crate::{
    Actor, ActorId, ActorKind, Batch, ChangeKind, Clock, CommitRequest, Error, FileChange, Grant,
    ListManifest, Oid, Op, PathChange, Profile, SubjectContext, WriteResult, Writer,
    commit::{TRAILER_ACTOR, TRAILER_BATCH, TRAILER_OP, open_repository, tree_diff},
    crud,
    domain::parse_canonical_ulid,
    list::List,
    space::{Space, SpaceWriteLock},
    subject,
};

/// Default number of [`HistoryEntry`] values [`log`] returns.
pub const DEFAULT_LIMIT: usize = 50;
/// Largest `limit` [`log`] accepts.
pub const MAX_LIMIT: usize = 500;

/// Which Commits [`log`] returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryQuery {
    /// Only Commits that changed this List, followed across renames.
    pub list: Option<Ulid>,
    /// Only Commits that changed this Item's file, in any List.
    pub item: Option<Ulid>,
    /// Most entries to return, 1 to [`MAX_LIMIT`].
    pub limit: usize,
    /// Page cursor: only Commits older than this one on the first-parent chain.
    pub before: Option<Oid>,
}

impl Default for HistoryQuery {
    fn default() -> Self {
        Self {
            list: None,
            item: None,
            limit: DEFAULT_LIMIT,
            before: None,
        }
    }
}

/// Git author of a Commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryAuthor {
    /// Author name.
    pub name: String,
    /// Author email.
    pub email: String,
}

/// One Commit of the first-parent history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntry {
    /// Commit OID.
    pub oid: Oid,
    /// Parent OIDs, first parent first.
    pub parents: Vec<Oid>,
    /// Git author.
    pub author: HistoryAuthor,
    /// Author time as an RFC 3339 UTC timestamp.
    pub when: String,
    /// Subject line.
    pub subject: String,
    /// `MrLstr-Actor`, absent for Commits made outside core.
    pub actor: Option<ActorId>,
    /// `MrLstr-Batch`, absent for Commits made outside core.
    pub batch: Option<Batch>,
    /// `MrLstr-Op`, absent for Commits made outside core.
    pub op: Option<Op>,
    /// The Commit has more than one parent; `paths` is its first-parent diff.
    pub is_merge: bool,
    /// Changed paths the Grant can read, relative to the first parent.
    pub paths: Vec<PathChange>,
}

/// Options shared by history writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HistoryOptions {
    /// A human confirmed the deletions; see [`CommitRequest::deletes_confirmed`].
    pub deletes_confirmed: bool,
    /// Clock for Commit signatures.
    pub clock: Clock,
}

/// Published `undo_batch` Commits; no cross-repository rollback is attempted.
#[derive(Debug)]
pub struct UndoResult {
    /// The new Batch shared by every `undo_batch` Commit.
    pub batch: Batch,
    /// Published Commits by Space ULID, in publication order.
    pub commits: Vec<(Ulid, Oid)>,
    /// A Space was left unpublished or its worktree update failed.
    pub partial: bool,
    /// Failure after at least one Commit was published.
    pub failure: Option<Box<Error>>,
}

/// Read the first-parent history of a Space, newest first.
///
/// A List filter resolves the List's slug at the first visited Commit by
/// manifest ULID and follows it backwards: a Commit that adds, removes, or
/// renames any `_list.toml` causes the slug in its parent to be resolved again
/// by ULID, so renames are followed and only those Commits read manifests. A
/// Commit matches when a changed path lies under the List's directory before
/// or after it. An Item filter matches any changed `lists/*/items/<ULID>.md`.
///
/// Paths below Read are dropped from each entry; a rename with one readable
/// side is reported as an addition or deletion of that side; an entry with no
/// readable path is omitted. Merge Commits are included and flagged.
///
/// # Errors
/// [`Error::Permission`] with an empty path if the Grant is not bound to this
/// Space and Actor, [`Error::Validation`] for a `limit` outside 1 to
/// [`MAX_LIMIT`] or a `before` not reachable from HEAD, [`Error::NotFound`]
/// for an unknown `before`, and repository errors.
pub fn log(
    space: &Space,
    query: &HistoryQuery,
    actor: &Actor,
    grant: &Grant,
) -> Result<Vec<HistoryEntry>, Error> {
    crud::authorize(space, actor, grant)?;
    if query.limit == 0 || query.limit > MAX_LIMIT {
        return Err(Error::Validation(format!(
            "history limit must be between 1 and {MAX_LIMIT}"
        )));
    }
    let repository = open_repository(space)?;
    let Some(head) = head_commit(&repository)? else {
        return Ok(vec![]);
    };
    let start = match &query.before {
        Some(before) => {
            let commit = reachable_commit(&repository, &head, before)?;
            match commit.parent_ids().next() {
                Some(parent) => parent,
                None => return Ok(vec![]),
            }
        }
        None => head.id(),
    };
    let mut walk = repository.revwalk()?;
    walk.push(start)?;
    walk.simplify_first_parent()?;
    let mut list_slug = match query.list {
        Some(id) => find_list(&repository, &repository.find_commit(start)?.tree()?, id)?
            .map(|(slug, _)| slug),
        None => None,
    };
    let mut entries = vec![];
    for id in walk {
        let commit = repository.find_commit(id?)?;
        let tree = commit.tree()?;
        let parent_tree = commit
            .parents()
            .next()
            .map(|parent| parent.tree())
            .transpose()?;
        let changes = tree_diff(&repository, parent_tree.as_ref(), &tree)?;
        let matches_list = match query.list {
            Some(list) => {
                let after = list_slug.clone();
                if changes.iter().any(changes_list_identity) {
                    list_slug = match &parent_tree {
                        Some(tree) => find_list(&repository, tree, list)?.map(|(slug, _)| slug),
                        None => None,
                    };
                }
                let slugs: Vec<&String> = after.iter().chain(list_slug.iter()).collect();
                changes.iter().any(|change| {
                    change_paths(change).any(|path| {
                        slugs
                            .iter()
                            .any(|slug| path.starts_with(&format!("lists/{slug}/")))
                    })
                })
            }
            None => true,
        };
        let matches_item = query.item.is_none_or(|item| {
            changes.iter().any(|change| {
                change_paths(change).any(|path| item_id(path).is_some_and(|id| id == item))
            })
        });
        if !matches_list || !matches_item {
            continue;
        }
        let paths = readable_changes(grant, changes)?;
        if paths.is_empty() {
            continue;
        }
        entries.push(entry(&commit, paths)?);
        if entries.len() == query.limit {
            break;
        }
    }
    Ok(entries)
}

/// Apply the inverse of one Commit to HEAD as a new `revert` Commit.
///
/// The inverse restores the parent's version of every path the Commit changed
/// (the empty tree for a root Commit); see the module docs for conflict
/// detection. The subject is `revert: <original subject>`.
///
/// # Errors
/// [`Error::Permission`] with an empty path if the Grant is not bound to this
/// Space and Actor; [`Error::NotFound`] for an unknown Commit or an unborn
/// HEAD; [`Error::Validation`] for a merge Commit, a Commit not reachable from
/// HEAD, or an inverse that is already applied; [`Error::Conflict`] with the
/// conflicting Item ULIDs when a path changed after the Commit; and any
/// [`Writer::commit`] error, including [`Error::ConfirmationRequired`] for an
/// unconfirmed Agent deletion.
pub fn revert_commit(
    space: &Space,
    oid: &Oid,
    actor: &Actor,
    grant: &Grant,
    options: &HistoryOptions,
) -> Result<WriteResult<()>, Error> {
    crud::authorize(space, actor, grant)?;
    let _lock = space.lock_writes()?;
    let repository = open_repository(space)?;
    let head = head_commit(&repository)?.ok_or(Error::NotFound)?;
    let commit = reachable_commit(&repository, &head, oid)?;
    let head_tree = head.tree()?;
    let mut overlay = Overlay::new(&head_tree);
    let mut conflicts = Conflicts::default();
    invert(&repository, &commit, &mut overlay, &mut conflicts)?;
    conflicts.check()?;
    let summary = String::from_utf8_lossy(commit.summary_bytes().unwrap_or_default()).into_owned();
    let request = CommitRequest::new(
        Op::Revert,
        subject::revert_subject(&summary)?,
        overlay.changes(&repository)?,
    )
    .with_deletes_confirmed(options.deletes_confirmed);
    let result = Writer::new(space)
        .with_clock(options.clock)
        .with_expected_head(Oid::from_git(head.id())?)
        .commit(actor, grant, &request)?;
    Ok(WriteResult {
        value: (),
        batch: result.batch,
        commits: result.commits,
    })
}

/// Revert every Commit of a Batch, one `undo_batch` Commit per Space under a
/// new shared Batch.
///
/// A human Actor searches every registered Space and may undo any Batch;
/// every Space holding a matching Commit must then have a Grant in `grants`,
/// else nothing is published, so a Batch is never undone in only some of its
/// Spaces by omission. An Agent searches only the Spaces its Grants name
/// (ADR 0004 opens an Agent's handle only on granted repositories) and undoes
/// only Commits whose `MrLstr-Actor` is itself. Spaces are searched along
/// their first-parent history. Each Space's matching Commits are inverted
/// newest-first into one in-memory result; every Space is checked for
/// conflicts and preflighted by its Writer before any Space publishes.
/// Publication across Spaces is not atomic: a failure after the first Commit
/// is published is reported in [`UndoResult::failure`] with `partial` set.
///
/// # Errors
/// [`Error::NotFound`] when no Space holds a matching Commit;
/// [`Error::Permission`] with an empty path when a matching Space has no Grant
/// bound to the Actor; [`Error::Validation`] for a merge Commit in the Batch;
/// [`Error::Conflict`] with the conflicting Item ULIDs of all Spaces; and any
/// [`Writer::preflight`] or first [`Writer::commit`] error.
pub fn undo_batch(
    profile: &Profile,
    batch: Batch,
    actor: &Actor,
    grants: &[Grant],
    options: &HistoryOptions,
) -> Result<UndoResult, Error> {
    profile.manifest().validate_paths(&profile.paths().data)?;
    let only_actor = (actor.identity().kind() == ActorKind::Agent).then(|| actor.identity());
    let mut matched = vec![];
    for reference in &profile.manifest().spaces {
        // A damaged or future-format Space cannot be undone and is skipped,
        // as space::list skips it.
        let Ok(space) = Space::open(&profile.paths().data.join(&reference.path)) else {
            continue;
        };
        let Some(id) = space.id() else {
            continue;
        };
        if only_actor.is_some()
            && !grants
                .iter()
                .any(|grant| grant.space_id() == id && grant.actor() == actor.identity())
        {
            continue;
        }
        let repository = open_repository(&space)?;
        if !batch_commits(&repository, batch, only_actor)?.is_empty() {
            matched.push((id, space));
        }
    }
    if matched.is_empty() {
        return Err(Error::NotFound);
    }
    matched.sort_by_key(|(id, _)| *id);
    let mut granted = vec![];
    for (id, space) in matched {
        let grant = grants
            .iter()
            .find(|grant| grant.space_id() == id && grant.actor() == actor.identity())
            .ok_or_else(|| Error::Permission {
                path: String::new(),
                level: crate::RuleLevel::None,
            })?;
        crud::authorize(&space, actor, grant)?;
        granted.push((id, space, grant));
    }
    // Locks are taken in Space ULID order so concurrent undos cannot deadlock.
    let mut prepared = vec![];
    let mut conflicts = Conflicts::default();
    let new_batch = Batch::new();
    for (id, space, grant) in &granted {
        let lock = space.lock_writes()?;
        let repository = open_repository(space)?;
        let head = head_commit(&repository)?.ok_or(Error::NotFound)?;
        let head_tree = head.tree()?;
        let mut overlay = Overlay::new(&head_tree);
        for oid in batch_commits(&repository, batch, only_actor)? {
            let commit = repository.find_commit(oid)?;
            invert(&repository, &commit, &mut overlay, &mut conflicts)?;
        }
        let name = space.writable_manifest()?.name;
        let request = CommitRequest::new(
            Op::UndoBatch,
            SubjectContext::new(Op::UndoBatch, 1, name).default_subject()?,
            overlay.changes(&repository)?,
        )
        .with_batch(new_batch)
        .with_deletes_confirmed(options.deletes_confirmed);
        prepared.push(PreparedUndo {
            id: *id,
            space,
            grant,
            request,
            head: Oid::from_git(head.id())?,
            _lock: lock,
        });
    }
    conflicts.check()?;
    for undo in &prepared {
        undo_writer(undo, options.clock).preflight(actor, undo.grant, &undo.request)?;
    }
    let mut result = UndoResult {
        batch: new_batch,
        commits: vec![],
        partial: false,
        failure: None,
    };
    for undo in &prepared {
        match undo_writer(undo, options.clock)
            .commit(actor, undo.grant, &undo.request)
            .and_then(|published| crud::single_commit(&published))
        {
            Ok(oid) => result.commits.push((undo.id, oid)),
            Err(error) => {
                if let Error::Published { oid, .. } = &error {
                    result.commits.push((undo.id, oid.clone()));
                } else if result.commits.is_empty() {
                    return Err(error);
                }
                result.partial = true;
                result.failure = Some(Box::new(error));
                break;
            }
        }
    }
    Ok(result)
}

fn undo_writer<'a>(undo: &PreparedUndo<'a>, clock: Clock) -> Writer<'a> {
    Writer::new(undo.space)
        .with_clock(clock)
        .with_expected_head(undo.head.clone())
}

struct PreparedUndo<'a> {
    id: Ulid,
    space: &'a Space,
    grant: &'a Grant,
    request: CommitRequest,
    head: Oid,
    _lock: SpaceWriteLock,
}

/// Restore one List's directory from an earlier Commit as one `restore_list`
/// Commit, preserving its List and Item ULIDs.
///
/// The List is found at `oid` by manifest ULID. Its files are restored into
/// the List's current directory when it exists at HEAD, even if its slug
/// differed at `oid`; otherwise the List is re-created under its slug at
/// `oid`. Files in the target directory that the historical List lacked are
/// deleted; other Lists, Context Entries, and `_space.toml` are untouched.
///
/// # Errors
/// [`Error::Permission`] with an empty path if the Grant is not bound to this
/// Space and Actor; [`Error::NotFound`] for an unknown Commit or a List absent
/// at `oid`; [`Error::Validation`] for a Commit not reachable from HEAD, a
/// re-created List whose directory is now used by another List, an invalid
/// historical manifest, or a List already equal to its state at `oid`;
/// [`Error::Conflict`] when a restored Item ULID is in another current List;
/// and any [`Writer::commit`] error.
pub fn restore_list(
    space: &Space,
    list: Ulid,
    oid: &Oid,
    actor: &Actor,
    grant: &Grant,
    options: &HistoryOptions,
) -> Result<WriteResult<List>, Error> {
    crud::authorize(space, actor, grant)?;
    let _lock = space.lock_writes()?;
    let repository = open_repository(space)?;
    let head = head_commit(&repository)?.ok_or(Error::NotFound)?;
    let commit = reachable_commit(&repository, &head, oid)?;
    let historical = commit.tree()?;
    let head_tree = head.tree()?;
    let (old_slug, manifest_blob) =
        find_list(&repository, &historical, list)?.ok_or(Error::NotFound)?;
    let manifest = ListManifest::parse(&blob_text(&repository, manifest_blob)?)?;
    let slug = if let Some((slug, _)) = find_list(&repository, &head_tree, list)? {
        slug
    } else {
        if head_tree
            .get_path(Path::new(&format!("lists/{old_slug}")))
            .is_ok()
        {
            return Err(Error::Validation(format!(
                "lists/{old_slug} is used by another List"
            )));
        }
        old_slug.clone()
    };
    let restored = files_under(&repository, &historical, &format!("lists/{old_slug}"))?;
    let current = files_under(&repository, &head_tree, &format!("lists/{slug}"))?;
    let restored_items: BTreeSet<Ulid> = restored
        .keys()
        .filter_map(|relative| item_id(&format!("lists/{slug}/{relative}")))
        .collect();
    let mut conflicts = BTreeSet::new();
    if let Some(lists) = subtree(&repository, &head_tree, "lists")? {
        for entry in &lists {
            let Ok(other) = entry.name() else { continue };
            if other == slug || entry.kind() != Some(ObjectType::Tree) {
                continue;
            }
            for relative in files_under(&repository, &head_tree, &format!("lists/{other}"))?.keys()
            {
                if let Some(id) = item_id(&format!("lists/{other}/{relative}"))
                    && restored_items.contains(&id)
                {
                    conflicts.insert(id);
                }
            }
        }
    }
    if !conflicts.is_empty() {
        return Err(Error::Conflict {
            items: conflicts.into_iter().collect(),
        });
    }
    let mut overlay = Overlay::new(&head_tree);
    for (relative, id) in &restored {
        overlay.set(format!("lists/{slug}/{relative}"), Some(*id));
    }
    for relative in current.keys() {
        if !restored.contains_key(relative) {
            overlay.set(format!("lists/{slug}/{relative}"), None);
        }
    }
    let request = CommitRequest::new(
        Op::RestoreList,
        SubjectContext::new(Op::RestoreList, 1, &manifest.name).default_subject()?,
        overlay.changes(&repository)?,
    )
    .with_deletes_confirmed(options.deletes_confirmed);
    let result = Writer::new(space)
        .with_clock(options.clock)
        .with_expected_head(Oid::from_git(head.id())?)
        .commit(actor, grant, &request)?;
    Ok(WriteResult {
        value: List { manifest, slug },
        batch: result.batch,
        commits: result.commits,
    })
}

/// Path states over a base tree: `None` is absent, `Some` a blob.
struct Overlay<'t, 'r> {
    base: &'t Tree<'r>,
    changed: BTreeMap<String, Option<git2::Oid>>,
}

impl<'t, 'r> Overlay<'t, 'r> {
    const fn new(base: &'t Tree<'r>) -> Self {
        Self {
            base,
            changed: BTreeMap::new(),
        }
    }

    fn get(&self, path: &str) -> Option<git2::Oid> {
        match self.changed.get(path) {
            Some(state) => *state,
            None => blob_id(self.base, path),
        }
    }

    fn set(&mut self, path: String, state: Option<git2::Oid>) {
        self.changed.insert(path, state);
    }

    /// The changes from the base tree to this state. A removed path and an
    /// added path with the base's same blob become a rename, so moving a file
    /// back is not reported as a deletion.
    fn changes(&self, repository: &Repository) -> Result<Vec<FileChange>, Error> {
        let mut removed: Vec<(String, git2::Oid)> = vec![];
        let mut written: Vec<(String, git2::Oid)> = vec![];
        for (path, state) in &self.changed {
            let base = blob_id(self.base, path);
            if *state == base {
                continue;
            }
            match (state, base) {
                (Some(id), _) => written.push((path.clone(), *id)),
                (None, Some(id)) => removed.push((path.clone(), id)),
                (None, None) => {}
            }
        }
        let mut changes = vec![];
        for (from, id) in removed {
            let bytes =
                |id| -> Result<Vec<u8>, Error> { Ok(repository.find_blob(id)?.content().to_vec()) };
            let pair = written
                .iter()
                .position(|(to, written)| *written == id && blob_id(self.base, to).is_none());
            if let Some(index) = pair {
                let (to, id) = written.remove(index);
                changes.push(FileChange::Rename {
                    from,
                    to,
                    bytes: bytes(id)?,
                });
            } else {
                changes.push(FileChange::Delete { path: from });
            }
        }
        for (path, id) in written {
            changes.push(FileChange::Write {
                path,
                bytes: repository.find_blob(id)?.content().to_vec(),
            });
        }
        Ok(changes)
    }
}

/// Apply the inverse of `commit` to `overlay`, recording conflicts.
fn invert(
    repository: &Repository,
    commit: &git2::Commit<'_>,
    overlay: &mut Overlay<'_, '_>,
    conflicts: &mut Conflicts,
) -> Result<(), Error> {
    if commit.parent_count() > 1 {
        return Err(Error::Validation("merge Commits cannot be reverted".into()));
    }
    let after = commit.tree()?;
    let before = commit
        .parents()
        .next()
        .map(|parent| parent.tree())
        .transpose()?;
    let diff = repository.diff_tree_to_tree(before.as_ref(), Some(&after), None)?;
    // Without rename detection every rename is a deletion plus an addition,
    // so each path is inverted on its own.
    let mut paths = BTreeSet::new();
    for delta in diff.deltas() {
        for file in [delta.old_file(), delta.new_file()] {
            if let Some(path) = file.path_bytes() {
                paths.insert(
                    std::str::from_utf8(path)
                        .map_err(|_| Error::Validation("diff path is not UTF-8".into()))?
                        .to_owned(),
                );
            }
        }
    }
    for path in paths {
        let result = blob_id(&after, &path);
        let parent = before.as_ref().and_then(|tree| blob_id(tree, &path));
        let current = overlay.get(&path);
        if current == result {
            overlay.set(path, parent);
        } else if current != parent {
            conflicts.paths.push(path.clone());
            if let Some(id) = conflict_id(repository, &path, [result, parent, current])? {
                conflicts.items.insert(id);
            }
        }
    }
    Ok(())
}

/// Paths a simulated revert could not apply, and the identities they name.
#[derive(Debug, Default)]
struct Conflicts {
    paths: Vec<String>,
    items: BTreeSet<Ulid>,
}

impl Conflicts {
    fn check(self) -> Result<(), Error> {
        if self.paths.is_empty() {
            Ok(())
        } else {
            Err(Error::Conflict {
                items: self.items.into_iter().collect(),
            })
        }
    }
}

/// The Item ULID of a conflicting path, the List ULID of a conflicting
/// `_list.toml`, or the Space ULID of a conflicting `_space.toml`; Context
/// Entries have none.
fn conflict_id(
    repository: &Repository,
    path: &str,
    blobs: [Option<git2::Oid>; 3],
) -> Result<Option<Ulid>, Error> {
    if let Some(id) = item_id(path) {
        return Ok(Some(id));
    }
    let manifest = is_list_manifest(path) || path == "_space.toml";
    if manifest {
        for blob in blobs.into_iter().flatten() {
            if let Some(id) = manifest_id(&blob_text(repository, blob)?) {
                return Ok(Some(id));
            }
        }
    }
    Ok(None)
}

/// First-parent Commits of `batch`, newest first, optionally only by `actor`.
fn batch_commits(
    repository: &Repository,
    batch: Batch,
    actor: Option<ActorId>,
) -> Result<Vec<git2::Oid>, Error> {
    let Some(head) = head_commit(repository)? else {
        return Ok(vec![]);
    };
    let mut walk = repository.revwalk()?;
    walk.push(head.id())?;
    walk.simplify_first_parent()?;
    let mut found = vec![];
    for id in walk {
        let commit = repository.find_commit(id?)?;
        let trailers = Trailers::parse(&commit);
        if trailers.batch == Some(batch) && actor.is_none_or(|actor| trailers.actor == Some(actor))
        {
            found.push(commit.id());
        }
    }
    Ok(found)
}

/// Lenient trailer parsing for history: a missing, repeated, or invalid
/// trailer is `None` rather than an error, because Commits made outside core
/// still belong to the history.
#[derive(Debug, Default)]
struct Trailers {
    actor: Option<ActorId>,
    batch: Option<Batch>,
    op: Option<Op>,
}

impl Trailers {
    fn parse(commit: &git2::Commit<'_>) -> Self {
        let Ok(message) = commit.message() else {
            return Self::default();
        };
        let Ok(trailers) = git2::message_trailers_strs(message) else {
            return Self::default();
        };
        let mut values: HashMap<&str, Vec<&str>> = HashMap::new();
        for (key, value) in trailers.iter() {
            values.entry(key).or_default().push(value);
        }
        let one = |key: &str| match values.get(key).map(Vec::as_slice) {
            Some([value]) => Some(*value),
            _ => None,
        };
        Self {
            actor: one(TRAILER_ACTOR).and_then(|value| value.parse().ok()),
            batch: one(TRAILER_BATCH)
                .and_then(|value| parse_canonical_ulid(value).ok())
                .map(Batch::from),
            op: one(TRAILER_OP).and_then(|value| value.parse().ok()),
        }
    }
}

fn entry(commit: &git2::Commit<'_>, paths: Vec<PathChange>) -> Result<HistoryEntry, Error> {
    let author = commit.author();
    let trailers = Trailers::parse(commit);
    let when = jiff::Timestamp::from_second(author.when().seconds())
        .map_err(|error| Error::Validation(error.to_string()))?
        .to_string();
    Ok(HistoryEntry {
        oid: Oid::from_git(commit.id())?,
        parents: commit
            .parent_ids()
            .map(Oid::from_git)
            .collect::<Result<_, _>>()?,
        author: HistoryAuthor {
            name: String::from_utf8_lossy(author.name_bytes()).into_owned(),
            email: String::from_utf8_lossy(author.email_bytes()).into_owned(),
        },
        when,
        subject: String::from_utf8_lossy(commit.summary_bytes().unwrap_or_default()).into_owned(),
        actor: trailers.actor,
        batch: trailers.batch,
        op: trailers.op,
        is_merge: commit.parent_count() > 1,
        paths,
    })
}

fn readable_changes(grant: &Grant, changes: Vec<PathChange>) -> Result<Vec<PathChange>, Error> {
    let mut readable = vec![];
    for change in changes {
        let path_readable = crud::readable(grant, &change.path)?;
        match change.kind {
            ChangeKind::Renamed { from } => match (path_readable, crud::readable(grant, &from)?) {
                (true, true) => readable.push(PathChange {
                    path: change.path,
                    kind: ChangeKind::Renamed { from },
                }),
                (true, false) => readable.push(PathChange {
                    path: change.path,
                    kind: ChangeKind::Added,
                }),
                (false, true) => readable.push(PathChange {
                    path: from,
                    kind: ChangeKind::Deleted,
                }),
                (false, false) => {}
            },
            kind => {
                if path_readable {
                    readable.push(PathChange {
                        path: change.path,
                        kind,
                    });
                }
            }
        }
    }
    Ok(readable)
}

fn change_paths(change: &PathChange) -> impl Iterator<Item = &str> {
    let from = match &change.kind {
        ChangeKind::Renamed { from } => Some(from.as_str()),
        _ => None,
    };
    std::iter::once(change.path.as_str()).chain(from)
}

/// A change that can move a List's identity to another directory.
fn changes_list_identity(change: &PathChange) -> bool {
    change.kind != ChangeKind::Modified && change_paths(change).any(is_list_manifest)
}

fn is_list_manifest(path: &str) -> bool {
    matches!(
        path.split('/').collect::<Vec<_>>().as_slice(),
        ["lists", _, "_list.toml"]
    )
}

/// The ULID of `lists/<slug>/items/<ULID>.md`.
fn item_id(path: &str) -> Option<Ulid> {
    match path.split('/').collect::<Vec<_>>().as_slice() {
        ["lists", _, "items", file] => crud::item_filename_id(file).ok(),
        _ => None,
    }
}

fn head_commit(repository: &Repository) -> Result<Option<git2::Commit<'_>>, Error> {
    match repository.head() {
        Ok(head) => Ok(Some(head.peel_to_commit()?)),
        Err(error) if error.code() == git2::ErrorCode::UnbornBranch => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// The Commit `oid`, which must be HEAD or an ancestor of HEAD.
fn reachable_commit<'r>(
    repository: &'r Repository,
    head: &git2::Commit<'r>,
    oid: &Oid,
) -> Result<git2::Commit<'r>, Error> {
    let id = oid.to_git()?;
    let commit = match repository.find_commit(id) {
        Ok(commit) => commit,
        Err(error) if error.code() == git2::ErrorCode::NotFound => return Err(Error::NotFound),
        Err(error) => return Err(error.into()),
    };
    if id != head.id() && !repository.graph_descendant_of(head.id(), id)? {
        return Err(Error::Validation(
            "commit is not reachable from HEAD".into(),
        ));
    }
    Ok(commit)
}

fn blob_id(tree: &Tree<'_>, path: &str) -> Option<git2::Oid> {
    tree.get_path(Path::new(path))
        .ok()
        .filter(|entry| entry.kind() == Some(ObjectType::Blob))
        .map(|entry| entry.id())
}

fn blob_text(repository: &Repository, id: git2::Oid) -> Result<String, Error> {
    String::from_utf8(repository.find_blob(id)?.content().to_vec())
        .map_err(|_| Error::Validation("manifest is not UTF-8".into()))
}

fn subtree<'r>(
    repository: &'r Repository,
    tree: &Tree<'_>,
    path: &str,
) -> Result<Option<Tree<'r>>, Error> {
    match tree.get_path(Path::new(path)) {
        Ok(entry) if entry.kind() == Some(ObjectType::Tree) => {
            Ok(Some(repository.find_tree(entry.id())?))
        }
        _ => Ok(None),
    }
}

/// Blobs below `directory`, keyed by `/` path relative to it.
fn files_under(
    repository: &Repository,
    tree: &Tree<'_>,
    directory: &str,
) -> Result<BTreeMap<String, git2::Oid>, Error> {
    let mut files = BTreeMap::new();
    let Some(directory) = subtree(repository, tree, directory)? else {
        return Ok(files);
    };
    directory.walk(TreeWalkMode::PreOrder, |root, entry| {
        if entry.kind() == Some(ObjectType::Blob)
            && let Ok(name) = entry.name()
        {
            files.insert(format!("{root}{name}"), entry.id());
        }
        TreeWalkResult::Ok
    })?;
    Ok(files)
}

/// The canonical `id` of a List or Space manifest of any format.
fn manifest_id(text: &str) -> Option<Ulid> {
    let raw: toml::Table = toml::from_str(text).ok()?;
    raw.get("id")
        .and_then(toml::Value::as_str)
        .and_then(|id| parse_canonical_ulid(id).ok())
}

/// The slug and manifest blob of the List with ULID `id` in `tree`.
fn find_list(
    repository: &Repository,
    tree: &Tree<'_>,
    id: Ulid,
) -> Result<Option<(String, git2::Oid)>, Error> {
    let Some(lists) = subtree(repository, tree, "lists")? else {
        return Ok(None);
    };
    for entry in &lists {
        let Ok(slug) = entry.name() else { continue };
        if entry.kind() != Some(ObjectType::Tree) {
            continue;
        }
        let Some(blob) = blob_id(tree, &format!("lists/{slug}/_list.toml")) else {
            continue;
        };
        if manifest_id(&blob_text(repository, blob).unwrap_or_default()) == Some(id) {
            return Ok(Some((slug.to_owned(), blob)));
        }
    }
    Ok(None)
}

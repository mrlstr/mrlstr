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
//! merging, so a later edit of a reverted file always conflicts. The result is
//! then checked as a whole: an Item left without its List manifest or invalid
//! under it, and a List or Item ULID present in two places, are conflicts too.
//! Conflicts abort with [`Error::Conflict`] before any object is written and
//! never produce conflict markers.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
};

use git2::{ObjectType, Repository, Tree, TreeWalkMode, TreeWalkResult};
use ulid::Ulid;

use crate::{
    Actor, ActorId, ActorKind, Batch, ChangeKind, Clock, CommitRequest, Error, FileChange, Grant,
    ItemDocument, ListManifest, Oid, Op, PathChange, Profile, SubjectContext, WriteResult, Writer,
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
/// Fewest Commits one [`log`] call examines before it stops with a cursor.
pub const MIN_EXAMINED: usize = 500;
/// Most Commits one [`log`] call examines before it stops with a cursor.
pub const MAX_EXAMINED: usize = 10_000;
/// Commits [`log`] examines per requested entry, within [`MIN_EXAMINED`] and
/// [`MAX_EXAMINED`].
pub const EXAMINED_PER_ENTRY: usize = 20;
/// How far a Commit may predate its Batch ULID and still belong to it. Batch
/// ULIDs are minted when the operation starts, so only clock skew between
/// machines separates them from their Commits.
const BATCH_SKEW_MS: u64 = 24 * 60 * 60 * 1000;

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

/// One page of [`log`] results.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryPage {
    /// Matching Commits, newest first.
    pub entries: Vec<HistoryEntry>,
    /// The last Commit examined when the page stopped early, because it
    /// reached `limit` or the examination cap; pass it as
    /// [`HistoryQuery::before`] to continue. `None` when the first-parent
    /// history is exhausted.
    pub next_before: Option<Oid>,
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
/// Commit matches when a readable changed path lies under the List's directory
/// before or after it. An Item filter matches any readable changed
/// `lists/*/items/<ULID>.md`.
///
/// Paths below Read are dropped from each entry before filters match; a
/// rename with one readable side is reported as an addition or deletion of
/// that side; an entry with no readable path is omitted. Merge Commits are
/// included and flagged.
///
/// One call examines at most `limit * EXAMINED_PER_ENTRY` Commits, clamped to
/// [`MIN_EXAMINED`]..=[`MAX_EXAMINED`], so a sparse filter cannot diff the
/// whole history; a page cut short by the cap returns fewer than `limit`
/// entries and [`HistoryPage::next_before`] to continue from.
///
/// # Errors
/// [`Error::Permission`] with an empty path if the Grant is not bound to this
/// Space and Actor, [`Error::Validation`] for a `limit` outside 1 to
/// [`MAX_LIMIT`], a `before` not reachable from HEAD, or a List manifest that
/// cannot be decoded while following a List, [`Error::NotFound`] for an
/// unknown `before`, and repository errors.
pub fn log(
    space: &Space,
    query: &HistoryQuery,
    actor: &Actor,
    grant: &Grant,
) -> Result<HistoryPage, Error> {
    crud::authorize(space, actor, grant)?;
    if query.limit == 0 || query.limit > MAX_LIMIT {
        return Err(Error::Validation(format!(
            "history limit must be between 1 and {MAX_LIMIT}"
        )));
    }
    let exhausted = HistoryPage {
        entries: vec![],
        next_before: None,
    };
    let repository = open_repository(space)?;
    let Some(head) = head_commit(&repository)? else {
        return Ok(exhausted);
    };
    let start = match &query.before {
        Some(before) => {
            let commit = reachable_commit(&repository, &head, before)?;
            match commit.parent_ids().next() {
                Some(parent) => parent,
                None => return Ok(exhausted),
            }
        }
        None => head.id(),
    };
    let cap = query
        .limit
        .saturating_mul(EXAMINED_PER_ENTRY)
        .clamp(MIN_EXAMINED, MAX_EXAMINED);
    let mut walk = repository.revwalk()?;
    walk.push(start)?;
    walk.simplify_first_parent()?;
    let mut list_slug = match query.list {
        Some(id) => find_list(&repository, &repository.find_commit(start)?.tree()?, id)?
            .map(|(slug, _)| slug),
        None => None,
    };
    let mut entries = vec![];
    for (examined, id) in (1..).zip(walk) {
        let commit = repository.find_commit(id?)?;
        let tree = commit.tree()?;
        let parent_tree = commit
            .parents()
            .next()
            .map(|parent| parent.tree())
            .transpose()?;
        let changes = tree_diff(&repository, parent_tree.as_ref(), &tree)?;
        // Rename tracking needs every manifest change, readable or not;
        // matching below uses only readable paths.
        let list_slugs = match query.list {
            Some(list) => {
                let after = list_slug.clone();
                if changes.iter().any(changes_list_identity) {
                    list_slug = match &parent_tree {
                        Some(tree) => find_list(&repository, tree, list)?.map(|(slug, _)| slug),
                        None => None,
                    };
                }
                Some(
                    after
                        .into_iter()
                        .chain(list_slug.clone())
                        .collect::<Vec<_>>(),
                )
            }
            None => None,
        };
        let paths = readable_changes(grant, changes)?;
        let matches_list = list_slugs.is_none_or(|slugs| {
            paths.iter().any(|change| {
                change_paths(change).any(|path| {
                    slugs
                        .iter()
                        .any(|slug| path.starts_with(&format!("lists/{slug}/")))
                })
            })
        });
        let matches_item = query.item.is_none_or(|item| {
            paths.iter().any(|change| {
                change_paths(change).any(|path| item_id(path).is_some_and(|id| id == item))
            })
        });
        if matches_list && matches_item && !paths.is_empty() {
            entries.push(entry(&commit, paths)?);
        }
        if entries.len() == query.limit || examined == cap {
            return Ok(HistoryPage {
                entries,
                next_before: Some(Oid::from_git(commit.id())?),
            });
        }
    }
    Ok(HistoryPage {
        entries,
        next_before: None,
    })
}

/// Apply the inverse of one Commit to HEAD as a new `revert` Commit.
///
/// The inverse restores the parent's version of every path the Commit changed
/// (the empty tree for a root Commit); see the module docs for conflict
/// detection. The subject is `revert: <original subject>`. Reverting a Commit
/// whose inverse is already applied is Validation("no changes to commit"), so
/// a repeated revert is a no-op error rather than a second Commit.
///
/// # Errors
/// [`Error::Permission`] with an empty path if the Grant is not bound to this
/// Space and Actor; [`Error::NotFound`] for an unknown Commit;
/// [`Error::Validation`] for a Space without Commits, a merge Commit, a Commit
/// not reachable from HEAD, an inverse that is already applied, or Context
/// Entries that would exceed the Space cap; [`Error::Conflict`] when a path
/// changed after the Commit or the result would be inconsistent (paths the
/// Grant cannot read are counted but not named); and any [`Writer::commit`]
/// error, including [`Error::ConfirmationRequired`] for an unconfirmed Agent
/// deletion.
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
    let head = head_commit(&repository)?.ok_or_else(no_commits)?;
    let commit = reachable_commit(&repository, &head, oid)?;
    let summary = String::from_utf8_lossy(commit.summary_bytes().unwrap_or_default()).into_owned();
    let mut conflicts = Conflicts::default();
    let inverse = prepare_inverse(
        &repository,
        &head,
        std::slice::from_ref(&commit),
        grant,
        &mut conflicts,
        |changes| {
            Ok(
                CommitRequest::new(Op::Revert, subject::revert_subject(&summary)?, changes)
                    .with_deletes_confirmed(options.deletes_confirmed),
            )
        },
    )?;
    conflicts.check()?;
    let result = inverse
        .writer(space, options.clock)
        .commit(actor, grant, &inverse.request)?;
    Ok(WriteResult {
        value: (),
        batch: result.batch,
        commits: result.commits,
    })
}

/// Revert every Commit of a Batch, one `undo_batch` Commit per Space under a
/// new shared Batch.
///
/// Batch membership is established in every registered Space of the Profile,
/// whatever the Grants: discovery reads only Commit trailers inside core and
/// returns nothing about a Space but the Permission error below. A member is a
/// Commit with this Batch on the first-parent chain and, for an Agent, also
/// with its own `MrLstr-Actor`; a human may undo any Batch. Every member Space
/// must have a Grant in `grants`, else nothing is published, so a Batch is
/// never undone in only some of its Spaces. A Space that cannot be opened
/// aborts the undo rather than being skipped.
///
/// The walk of each Space stops at the first Commit more than a day older
/// than the Batch ULID (by its own Batch ULID, or by committer time for a
/// Commit made outside core), so undo cost follows the Batch's age, not the
/// history length. Each Space's members are inverted newest-first into one
/// in-memory result; every Space is checked for conflicts and preflighted by
/// its Writer before any Space publishes. Publication across Spaces is not
/// atomic: a failure after the first Commit is published is reported in
/// [`UndoResult::failure`] with `partial` set.
///
/// # Errors
/// [`Error::NotFound`] when no Space holds a member Commit;
/// [`Error::Validation`] when a registered Space cannot be opened or a member
/// Space has no readable id, for a merge Commit in the Batch, or for Context
/// Entries that would exceed a Space cap; [`Error::Permission`] with an empty
/// path when a member Space has no Grant bound to the Actor;
/// [`Error::HeadMoved`] when a Space's history was rewritten during the undo;
/// [`Error::Conflict`] over all Spaces; and any [`Writer::preflight`] or first
/// [`Writer::commit`] error.
pub fn undo_batch(
    profile: &Profile,
    batch: Batch,
    actor: &Actor,
    grants: &[Grant],
    options: &HistoryOptions,
) -> Result<UndoResult, Error> {
    let only_actor = (actor.identity().kind() == ActorKind::Agent).then(|| actor.identity());
    let members = discover_members(profile, batch, only_actor)?;
    let mut granted = vec![];
    for member in &members {
        let grant = grants
            .iter()
            .find(|grant| grant.space_id() == member.id && grant.actor() == actor.identity())
            .ok_or_else(|| Error::Permission {
                path: String::new(),
                level: crate::RuleLevel::None,
            })?;
        crud::authorize(&member.space, actor, grant)?;
        granted.push((member, grant));
    }
    // Locks are taken in Space ULID order so concurrent undos cannot deadlock.
    let mut prepared = vec![];
    let mut conflicts = Conflicts::default();
    let new_batch = Batch::new();
    for (member, grant) in granted {
        let lock = member.space.lock_writes()?;
        let repository = open_repository(&member.space)?;
        let head = head_commit(&repository)?.ok_or_else(no_commits)?;
        let mut oids = vec![];
        if head.id() != member.head {
            if !repository.graph_descendant_of(head.id(), member.head)? {
                return Err(Error::HeadMoved {
                    expected: Some(Oid::from_git(member.head)?),
                    actual: Some(Oid::from_git(head.id())?),
                });
            }
            oids =
                batch_commits(&repository, batch, only_actor, head.id(), Some(member.head))?.found;
        }
        oids.extend_from_slice(&member.commits);
        let commits = oids
            .iter()
            .map(|id| repository.find_commit(*id))
            .collect::<Result<Vec<_>, _>>()?;
        let name = member.space.writable_manifest()?.name;
        let inverse = prepare_inverse(
            &repository,
            &head,
            &commits,
            grant,
            &mut conflicts,
            |changes| {
                Ok(CommitRequest::new(
                    Op::UndoBatch,
                    SubjectContext::new(Op::UndoBatch, 1, name).default_subject()?,
                    changes,
                )
                .with_batch(new_batch)
                .with_deletes_confirmed(options.deletes_confirmed))
            },
        )?;
        prepared.push(PreparedUndo {
            id: member.id,
            space: &member.space,
            grant,
            inverse,
            _lock: lock,
        });
    }
    conflicts.check()?;
    for undo in &prepared {
        undo.inverse.writer(undo.space, options.clock).preflight(
            actor,
            undo.grant,
            &undo.inverse.request,
        )?;
    }
    let mut result = UndoResult {
        batch: new_batch,
        commits: vec![],
        partial: false,
        failure: None,
    };
    for undo in &prepared {
        match undo
            .inverse
            .writer(undo.space, options.clock)
            .commit(actor, undo.grant, &undo.inverse.request)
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

/// The number of Commits [`undo_batch`] walks in `space` to find `batch`, so
/// tests can check that the walk is bounded by the Batch's age.
///
/// # Errors
/// Repository errors.
#[doc(hidden)]
pub fn batch_commits_visited(space: &Space, batch: Batch) -> Result<usize, Error> {
    let repository = open_repository(space)?;
    let Some(head) = head_commit(&repository)? else {
        return Ok(0);
    };
    Ok(batch_commits(&repository, batch, None, head.id(), None)?.visited)
}

/// Every registered Space holding member Commits of `batch`, in Space ULID
/// order, whatever the Grants; a Space that cannot be opened fails the undo.
fn discover_members(
    profile: &Profile,
    batch: Batch,
    only_actor: Option<ActorId>,
) -> Result<Vec<Member>, Error> {
    profile.manifest().validate_paths(&profile.paths().data)?;
    let mut members = vec![];
    for reference in &profile.manifest().spaces {
        let space = Space::open(&profile.paths().data.join(&reference.path)).map_err(|error| {
            Error::Validation(format!(
                "space {} could not be opened; undo aborted: {error}",
                reference.slug
            ))
        })?;
        let repository = open_repository(&space)?;
        let Some(head) = head_commit(&repository)?.map(|head| head.id()) else {
            continue;
        };
        let found = batch_commits(&repository, batch, only_actor, head, None)?.found;
        if found.is_empty() {
            continue;
        }
        let Some(id) = space.id() else {
            space.ensure_writable()?;
            return Err(Error::Validation(format!(
                "space {} has no readable id; undo aborted",
                reference.slug
            )));
        };
        drop(repository);
        members.push(Member {
            id,
            space,
            head,
            commits: found,
        });
    }
    if members.is_empty() {
        return Err(Error::NotFound);
    }
    members.sort_by_key(|member| member.id);
    Ok(members)
}

/// A Space holding Commits of the Batch being undone, as found by discovery.
struct Member {
    id: Ulid,
    space: Space,
    head: git2::Oid,
    commits: Vec<git2::Oid>,
}

struct PreparedUndo<'a> {
    id: Ulid,
    space: &'a Space,
    grant: &'a Grant,
    inverse: Inverse,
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
/// The Grant must give Read on the target `_list.toml`, because the restored
/// manifest is returned.
///
/// # Errors
/// [`Error::Permission`] with an empty path if the Grant is not bound to this
/// Space and Actor, or with the manifest path when it is not readable;
/// [`Error::NotFound`] for an unknown Commit or a List absent at `oid`;
/// [`Error::Validation`] for a Space without Commits, a Commit not reachable
/// from HEAD, a List manifest that cannot be decoded, a re-created List whose
/// directory is now used by another List, an invalid historical manifest, or
/// a List already equal to its state at `oid`; [`Error::Conflict`] when a
/// restored Item ULID is in another current List; and any [`Writer::commit`]
/// error.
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
    let head = head_commit(&repository)?.ok_or_else(no_commits)?;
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
    crud::require_read(grant, &format!("lists/{slug}/_list.toml"))?;
    let restored = files_under(&repository, &historical, &format!("lists/{old_slug}"))?;
    let current = files_under(&repository, &head_tree, &format!("lists/{slug}"))?;
    let restored_items: BTreeSet<Ulid> = restored
        .keys()
        .filter_map(|relative| item_id(&format!("lists/{slug}/{relative}")))
        .collect();
    let mut conflicts = Conflicts::default();
    if let Some(lists) = subtree(&repository, &head_tree, "lists")? {
        for entry in &lists {
            let Ok(other) = entry.name() else { continue };
            if other == slug || entry.kind() != Some(ObjectType::Tree) {
                continue;
            }
            for relative in files_under(&repository, &head_tree, &format!("lists/{other}"))?.keys()
            {
                let path = format!("lists/{other}/{relative}");
                if item_id(&path).is_some_and(|id| restored_items.contains(&id)) {
                    conflicts.add(grant, &path)?;
                }
            }
        }
    }
    conflicts.check()?;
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

/// A prepared inverse and the HEAD it was computed against.
struct Inverse {
    request: CommitRequest,
    head: Oid,
}

impl Inverse {
    /// A Writer pinned to the HEAD the inverse was computed against.
    fn writer<'s>(&self, space: &'s Space, clock: Clock) -> Writer<'s> {
        Writer::new(space)
            .with_clock(clock)
            .with_expected_head(self.head.clone())
    }
}

/// Invert `commits` (newest first) over HEAD's tree into one request.
///
/// Conflicts, including an inconsistent result, are recorded in `conflicts`
/// rather than returned, so `undo_batch` can report every Space's conflicts
/// together; the caller must call [`Conflicts::check`] before publishing.
fn prepare_inverse(
    repository: &Repository,
    head: &git2::Commit<'_>,
    commits: &[git2::Commit<'_>],
    grant: &Grant,
    conflicts: &mut Conflicts,
    request: impl FnOnce(Vec<FileChange>) -> Result<CommitRequest, Error>,
) -> Result<Inverse, Error> {
    let head_tree = head.tree()?;
    let mut overlay = Overlay::new(&head_tree);
    for commit in commits {
        invert(repository, commit, &mut overlay, grant, conflicts)?;
    }
    // A partly inverted overlay would report follow-on conflicts that are
    // only artifacts of the paths left unreverted.
    if conflicts.is_empty() {
        check_result(repository, &overlay, grant, conflicts)?;
    }
    Ok(Inverse {
        request: request(overlay.changes(repository)?)?,
        head: Oid::from_git(head.id())?,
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

    /// Final blobs below `directory`, keyed by `/` path relative to it.
    fn files_under(
        &self,
        repository: &Repository,
        directory: &str,
    ) -> Result<BTreeMap<String, git2::Oid>, Error> {
        let mut files = files_under(repository, self.base, directory)?;
        let prefix = format!("{directory}/");
        for (path, state) in &self.changed {
            let Some(relative) = path.strip_prefix(&prefix) else {
                continue;
            };
            match state {
                Some(id) => files.insert(relative.to_owned(), *id),
                None => files.remove(relative),
            };
        }
        Ok(files)
    }

    /// The changes from the base tree to this state. A removed path and an
    /// added path with the base's same blob become a rename, as do a removed
    /// and an added List manifest with the same List ULID (a renamed List's
    /// manifest bytes differ by its name), so moving a file back is not
    /// reported as a deletion.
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
        let added = |to: &str| blob_id(self.base, to).is_none();
        let mut changes = vec![];
        for (from, id) in removed {
            let mut pair = written
                .iter()
                .position(|(to, written)| *written == id && added(to));
            if pair.is_none() && is_list_manifest(&from) {
                let list = lenient_manifest_id(repository, id);
                for (index, (to, written)) in written.iter().enumerate() {
                    if list.is_some()
                        && is_list_manifest(to)
                        && added(to)
                        && lenient_manifest_id(repository, *written) == list
                    {
                        pair = Some(index);
                        break;
                    }
                }
            }
            if let Some(index) = pair {
                let (to, id) = written.remove(index);
                changes.push(FileChange::Rename {
                    from,
                    to,
                    bytes: repository.find_blob(id)?.content().to_vec(),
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
    grant: &Grant,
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
            conflicts.add(grant, &path)?;
        }
    }
    Ok(())
}

/// Record the paths an inverse would leave inconsistent: an Item without its
/// List manifest or invalid under it, and a List or Item ULID in two places.
/// Also reject Context Entries over the Space cap, which `context::set`
/// enforces for ordinary writes.
fn check_result(
    repository: &Repository,
    overlay: &Overlay<'_, '_>,
    grant: &Grant,
    conflicts: &mut Conflicts,
) -> Result<(), Error> {
    if overlay
        .changed
        .keys()
        .any(|path| path.starts_with("context/"))
    {
        let mut total = 0_u64;
        for (name, id) in overlay.files_under(repository, "context")? {
            if Path::new(&name)
                .extension()
                .is_some_and(|extension| extension == "md")
            {
                let size = u64::try_from(repository.find_blob(id)?.size())
                    .map_err(|error| Error::Validation(error.to_string()))?;
                total = total.saturating_add(size);
            }
        }
        if total > crate::context::SPACE_MAX_BYTES {
            return Err(Error::Validation("context files exceed 2 MiB".into()));
        }
    }
    let touched: BTreeSet<&str> = overlay
        .changed
        .keys()
        .filter_map(|path| list_slug(path))
        .collect();
    if touched.is_empty() {
        return Ok(());
    }
    let mut lists: BTreeMap<String, BTreeMap<String, git2::Oid>> = BTreeMap::new();
    for (relative, id) in overlay.files_under(repository, "lists")? {
        if let Some((slug, rest)) = relative.split_once('/') {
            lists
                .entry(slug.to_owned())
                .or_default()
                .insert(rest.to_owned(), id);
        }
    }
    let mut identities: BTreeMap<Ulid, Vec<String>> = BTreeMap::new();
    for (slug, files) in &lists {
        if let Some(blob) = files.get("_list.toml")
            && let Some(id) = lenient_manifest_id(repository, *blob)
        {
            identities
                .entry(id)
                .or_default()
                .push(format!("lists/{slug}/_list.toml"));
        }
        for name in files.keys() {
            let path = format!("lists/{slug}/{name}");
            if let Some(id) = item_id(&path) {
                identities.entry(id).or_default().push(path);
            }
        }
    }
    for paths in identities.values() {
        if paths.len() > 1 && paths.iter().any(|path| overlay.changed.contains_key(path)) {
            for path in paths {
                conflicts.add(grant, path)?;
            }
        }
    }
    for slug in touched {
        let Some(files) = lists.get(slug) else {
            continue;
        };
        let items = files.keys().filter(|name| name.starts_with("items/"));
        let manifest_path = format!("lists/{slug}/_list.toml");
        let Some(blob) = files.get("_list.toml") else {
            for name in items {
                conflicts.add(grant, &format!("lists/{slug}/{name}"))?;
            }
            continue;
        };
        let Ok(manifest) = ListManifest::parse(&blob_text(repository, *blob)?) else {
            conflicts.add(grant, &manifest_path)?;
            continue;
        };
        let manifest_changed = overlay.changed.contains_key(&manifest_path);
        for name in items {
            let path = format!("lists/{slug}/{name}");
            if !manifest_changed && !overlay.changed.contains_key(&path) {
                continue;
            }
            let blob = repository.find_blob(files[name])?;
            let valid = std::str::from_utf8(blob.content())
                .is_ok_and(|text| ItemDocument::parse(text, &manifest).is_ok());
            if !valid {
                conflicts.add(grant, &path)?;
            }
        }
    }
    Ok(())
}

/// Paths a simulated revert could not apply and the Item ULIDs they name.
#[derive(Debug, Default)]
struct Conflicts {
    paths: BTreeSet<String>,
    items: BTreeSet<Ulid>,
    /// A conflicting path the Grant cannot read; it aborts the write but is
    /// not named, so a conflict never reveals a denied path or Item.
    hidden: bool,
}

impl Conflicts {
    fn add(&mut self, grant: &Grant, path: &str) -> Result<(), Error> {
        if crud::readable(grant, path)? {
            if let Some(id) = item_id(path) {
                self.items.insert(id);
            }
            self.paths.insert(path.to_owned());
        } else {
            self.hidden = true;
        }
        Ok(())
    }

    fn is_empty(&self) -> bool {
        self.paths.is_empty() && !self.hidden
    }

    fn check(self) -> Result<(), Error> {
        if self.is_empty() {
            Ok(())
        } else {
            Err(Error::Conflict {
                items: self.items.into_iter().collect(),
                paths: self.paths.into_iter().collect(),
            })
        }
    }
}

/// First-parent Commits of a Batch found by one walk, and the walk's length.
struct BatchScan {
    found: Vec<git2::Oid>,
    visited: usize,
}

/// First-parent Commits of `batch` from `from`, newest first, optionally only
/// by `actor`, stopping below `hide` or at the first Commit too old to belong
/// to the Batch.
fn batch_commits(
    repository: &Repository,
    batch: Batch,
    actor: Option<ActorId>,
    from: git2::Oid,
    hide: Option<git2::Oid>,
) -> Result<BatchScan, Error> {
    let cutoff = batch.id().timestamp_ms().saturating_sub(BATCH_SKEW_MS);
    let mut walk = repository.revwalk()?;
    walk.push(from)?;
    if let Some(hide) = hide {
        walk.hide(hide)?;
    }
    walk.simplify_first_parent()?;
    let mut scan = BatchScan {
        found: vec![],
        visited: 0,
    };
    for id in walk {
        let commit = repository.find_commit(id?)?;
        scan.visited += 1;
        let trailers = Trailers::parse(&commit);
        if trailers.batch == Some(batch) {
            if actor.is_none_or(|actor| trailers.actor == Some(actor)) {
                scan.found.push(commit.id());
            }
            continue;
        }
        let made_ms = trailers.batch.map_or_else(
            || u64::try_from(commit.time().seconds()).map_or(0, |seconds| seconds * 1000),
            |other| other.id().timestamp_ms(),
        );
        if made_ms < cutoff {
            break;
        }
    }
    Ok(scan)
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

/// The slug of a path below `lists/<slug>/`.
fn list_slug(path: &str) -> Option<&str> {
    path.strip_prefix("lists/")?
        .split_once('/')
        .map(|(slug, _)| slug)
}

/// The ULID of `lists/<slug>/items/<ULID>.md`.
fn item_id(path: &str) -> Option<Ulid> {
    match path.split('/').collect::<Vec<_>>().as_slice() {
        ["lists", _, "items", file] => crud::item_filename_id(file).ok(),
        _ => None,
    }
}

fn no_commits() -> Error {
    Error::Validation("space has no commits".into())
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

/// The canonical `id` of a List manifest of any format; `None` when it has
/// none, so it names no List.
///
/// # Errors
/// [`Error::Parse`] for text that is not TOML.
pub(crate) fn manifest_id(text: &str) -> Result<Option<Ulid>, Error> {
    let raw: toml::Table = toml::from_str(text)?;
    Ok(raw
        .get("id")
        .and_then(toml::Value::as_str)
        .and_then(|id| parse_canonical_ulid(id).ok()))
}

/// The List ULID of a manifest blob, `None` when it cannot be decoded; for
/// checks where an undecodable manifest is reported by other means.
fn lenient_manifest_id(repository: &Repository, blob: git2::Oid) -> Option<Ulid> {
    blob_text(repository, blob)
        .and_then(|text| manifest_id(&text))
        .ok()
        .flatten()
}

/// The slug and manifest blob of the List with ULID `id` in `tree`.
///
/// # Errors
/// A manifest that is not UTF-8 or not TOML fails the lookup instead of
/// being taken for another List.
pub(crate) fn find_list(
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
        if manifest_id(&blob_text(repository, blob)?)? == Some(id) {
            return Ok(Some((slug.to_owned(), blob)));
        }
    }
    Ok(None)
}

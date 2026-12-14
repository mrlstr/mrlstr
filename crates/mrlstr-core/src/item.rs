//! Item CRUD and identity-preserving moves; all publication goes through Writer.
//!
//! Every write holds [`Space::lock_writes`] from before it reads the state it
//! is based on through publication, with the Writer pinned to the HEAD read
//! under the lock; a cross-Space move holds both Spaces' locks, taken in Space
//! ULID order.
use crate::{
    Actor, Batch, Clock, CommitRequest, Error, FieldValue, FileChange, Grant, ItemDocument, Oid,
    Op, Profile, SubjectContext, WriteResult, Writer, crud, fractional, list,
    space::{self, Space},
};
use std::collections::{BTreeMap, HashSet};
use ulid::Ulid;

/// An Item's complete authoritative content.
pub type Item = ItemDocument;

/// New Item content; identity, creation time, and ordering are assigned by core.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ItemInput {
    /// Mandatory nonblank title.
    pub title: String,
    /// Optional Checklist completion value.
    pub done: Option<bool>,
    /// Optional parent identity.
    pub parent: Option<Ulid>,
    /// Typed custom Field values.
    pub fields: BTreeMap<String, FieldValue>,
    /// Markdown notes.
    pub body: String,
}

/// Partial replacement; an outer None keeps a value.
///
/// For `done` and each `fields` entry, `Some(None)` (or a None map value)
/// unsets the value and `Some(Some(v))` sets it.
#[derive(Debug, Clone, PartialEq)]
pub struct ItemPatch {
    /// Stable Item identity.
    pub id: Ulid,
    /// Optional replacement title.
    pub title: Option<String>,
    /// Set (`Some(Some(_))`) or clear (`Some(None)`) Checklist completion.
    pub done: Option<Option<bool>>,
    /// Optional replacement base-62 fractional ordering key.
    pub sort: Option<String>,
    /// Optional replacement notes.
    pub body: Option<String>,
    /// Set/unset Field values.
    pub fields: BTreeMap<String, Option<FieldValue>>,
}

impl ItemPatch {
    /// An empty patch for one Item; alone this creates no Commit.
    pub const fn new(id: Ulid) -> Self {
        Self {
            id,
            title: None,
            done: None,
            sort: None,
            body: None,
            fields: BTreeMap::new(),
        }
    }
}

/// A List identity scoped by its Space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListRef {
    /// Space identity.
    pub space_id: Ulid,
    /// List identity.
    pub list_id: Ulid,
}

/// Published sides of a move; no cross-repository rollback is attempted.
#[derive(Debug)]
pub struct MoveResult {
    /// Shared operation identity.
    pub batch: Batch,
    /// Target Commit, or the sole same-Space Commit.
    pub copied: Option<Oid>,
    /// Source Commit, or the sole same-Space Commit.
    pub deleted: Option<Oid>,
    /// A publication or post-publication step did not complete successfully.
    pub partial: bool,
    /// Failure after at least one Commit was published.
    pub failure: Option<Box<Error>>,
}

/// Read the Items the Grant can read, ordered by sort key, then ULID for ties.
///
/// Each Item is checked by its own path, so Items stay listable when the
/// List manifest is denied; Items below Read are omitted.
///
/// # Errors
/// Returns [`Error::Permission`] with an empty path if the Grant is not bound to
/// this Space and Actor, [`Error::NotFound`] for an unknown List,
/// [`Error::Validation`] for an invalid Item or filename, and filesystem errors.
pub fn all(space: &Space, list_id: Ulid, actor: &Actor, grant: &Grant) -> Result<Vec<Item>, Error> {
    let list = list::resolve(space, list_id, actor, grant)?;
    let mut items = vec![];
    for item in list::documents(space, &list)? {
        if crud::readable(grant, &list.item_path(item.id))? {
            items.push(item);
        }
    }
    Ok(items)
}

/// Read one Item and verify its filename identity.
///
/// # Errors
/// Returns [`Error::Permission`] with an empty path if the Grant is not bound to
/// this Space and Actor, [`Error::Permission`] naming the Item path when it is
/// below Read, [`Error::NotFound`] for an unknown List or Item, and
/// [`Error::Validation`] for an invalid Item or a ULID that does not match
/// its filename.
pub fn get(
    space: &Space,
    list_id: Ulid,
    id: Ulid,
    actor: &Actor,
    grant: &Grant,
) -> Result<Item, Error> {
    let list = list::resolve(space, list_id, actor, grant)?;
    crud::require_read(grant, &list.item_path(id))?;
    crud::read_item(space, &list, id)
}

/// Add Items after the current last sort key in one Commit.
///
/// # Errors
/// As [`add_with_clock`].
pub fn add(
    space: &Space,
    list_id: Ulid,
    inputs: Vec<ItemInput>,
    actor: &Actor,
    grant: &Grant,
) -> Result<WriteResult<Vec<Item>>, Error> {
    add_with_clock(space, list_id, inputs, actor, grant, Clock::System)
}

/// Add Items using the same injected clock for creation times and Commit signatures.
///
/// # Errors
/// Returns [`Error::Permission`] with an empty path if the Grant is not bound to
/// this Space and Actor, [`Error::NotFound`] for an unknown List, and
/// [`Error::Validation`] for invalid Items, secret Field values, or an
/// exhausted sort key range.
/// Also returns any [`crate::Writer::commit`] error, including
/// [`Error::Permission`] for a denied path of the actual diff and
/// [`Error::Published`] after publication.
pub fn add_with_clock(
    space: &Space,
    list_id: Ulid,
    inputs: Vec<ItemInput>,
    actor: &Actor,
    grant: &Grant,
    clock: Clock,
) -> Result<WriteResult<Vec<Item>>, Error> {
    let guard = crud::WriteGuard::acquire(space, actor, grant)?;
    let list = list::resolve(space, list_id, actor, grant)?;
    let existing = list::documents(space, &list)?;
    // A hand-edited file may hold a key outside base-62; append after the
    // greatest valid key instead of failing every later add.
    let mut previous_key = existing
        .iter()
        .map(|item| item.sort.as_str())
        .filter(|key| fractional::validate(key).is_ok())
        .max()
        .map(str::to_owned);
    let signature = actor.signature(clock)?;
    let created = jiff::Timestamp::from_second(signature.when().seconds())
        .map_err(|error| Error::Validation(error.to_string()))?
        .to_string();
    let mut items = vec![];
    let mut changes = vec![];
    for input in inputs {
        reject_secret_writes(input.fields.values())?;
        let item = ItemDocument {
            id: Ulid::generate(),
            title: input.title,
            done: input.done,
            sort: fractional::between(previous_key.as_deref(), None)?,
            created: created.clone(),
            parent: input.parent,
            fields: input.fields,
            body: input.body,
        };
        let bytes = item.to_markdown(&list.manifest)?;
        let item = ItemDocument::parse(&bytes, &list.manifest)?;
        item.check_choices(&list.manifest)?;
        previous_key = Some(item.sort.clone());
        changes.push(crud::write(list.item_path(item.id), bytes));
        items.push(item);
    }
    let request = CommitRequest::new(
        Op::AddItems,
        SubjectContext::new(Op::AddItems, items.len(), &list.manifest.name).default_subject()?,
        changes,
    );
    let result = guard
        .writer(space)
        .with_clock(clock)
        .commit(actor, grant, &request)?;
    Ok(WriteResult {
        value: items,
        batch: result.batch,
        commits: result.commits,
    })
}

/// Apply patches atomically; identical bytes return Validation without a Commit.
///
/// # Errors
/// Returns [`Error::Permission`] with an empty path if the Grant is not bound to
/// this Space and Actor, [`Error::NotFound`] for an unknown List or Item, and
/// [`Error::Validation`] for duplicate ULIDs, a `sort` that is not a base-62
/// fractional key, secret or unknown Field values, an invalid result, or no
/// changes. Also returns any [`crate::Writer::commit`] error, including
/// [`Error::Permission`] for a denied path of the actual diff and
/// [`Error::Published`] after publication.
pub fn update(
    space: &Space,
    list_id: Ulid,
    patches: Vec<ItemPatch>,
    actor: &Actor,
    grant: &Grant,
) -> Result<WriteResult<Vec<Item>>, Error> {
    let guard = crud::WriteGuard::acquire(space, actor, grant)?;
    let list = list::resolve(space, list_id, actor, grant)?;
    let mut changes = vec![];
    let mut items = vec![];
    let mut seen = HashSet::new();
    for patch in patches {
        if !seen.insert(patch.id) {
            return Err(Error::Validation("duplicate Item ULID in update".into()));
        }
        let mut item = crud::read_item(space, &list, patch.id)?;
        if let Some(title) = patch.title {
            item.title = title;
        }
        if let Some(done) = patch.done {
            item.done = done;
        }
        if let Some(sort) = patch.sort {
            fractional::validate(&sort)
                .map_err(|_| Error::Validation("sort must be a base-62 fractional key".into()))?;
            item.sort = sort;
        }
        if let Some(body) = patch.body {
            item.body = body;
        }
        for (key, value) in patch.fields {
            if let Some(value) = value {
                reject_secret_writes(std::iter::once(&value))?;
                item.fields.insert(key, value);
            } else {
                let Some(field) = list.manifest.fields.iter().find(|field| field.key == key) else {
                    return Err(Error::Validation("unknown custom Field key".into()));
                };
                if field.secret {
                    return Err(Error::Validation(
                        "secret field values cannot be written until encryption exists".into(),
                    ));
                }
                item.fields.remove(&key);
            }
        }
        let bytes = item.to_markdown(&list.manifest)?;
        let item = ItemDocument::parse(&bytes, &list.manifest)?;
        item.check_choices(&list.manifest)?;
        if bytes != crud::read(space.root(), &list.item_path(item.id))? {
            changes.push(crud::write(list.item_path(item.id), bytes));
        }
        items.push(item);
    }
    crud::commit(
        space,
        &guard,
        actor,
        grant,
        &SubjectContext::new(Op::UpdateItems, changes.len(), &list.manifest.name),
        changes,
        items,
    )
}

/// Delete selected Items in one Commit; Agent confirmation is enforced by Writer.
///
/// # Errors
/// Returns [`Error::Permission`] with an empty path if the Grant is not bound to
/// this Space and Actor, and [`Error::NotFound`] for an unknown List or Item.
/// Also returns any [`crate::Writer::commit`] error, including
/// [`Error::ConfirmationRequired`] for an unconfirmed Agent deletion.
pub fn delete(
    space: &Space,
    list_id: Ulid,
    ids: &[Ulid],
    actor: &Actor,
    grant: &Grant,
) -> Result<WriteResult<()>, Error> {
    let guard = crud::WriteGuard::acquire(space, actor, grant)?;
    let list = list::resolve(space, list_id, actor, grant)?;
    let mut changes = vec![];
    for id in ids {
        crud::read_item(space, &list, *id)?;
        changes.push(FileChange::Delete {
            path: list.item_path(*id),
        });
    }
    crud::commit(
        space,
        &guard,
        actor,
        grant,
        &SubjectContext::new(Op::DeleteItems, ids.len(), &list.manifest.name),
        changes,
        (),
    )
}

fn reject_secret_writes<'a>(values: impl IntoIterator<Item = &'a FieldValue>) -> Result<(), Error> {
    if values
        .into_iter()
        .any(|value| matches!(value, FieldValue::SecretEnvelope(_)))
    {
        return Err(Error::Validation(
            "secret field values cannot be written until encryption exists".into(),
        ));
    }
    Ok(())
}

/// Conflict if any target-Space Item, outside the `skip` List, has a moved ULID.
fn reject_target_collisions(
    target: &Space,
    skip: Option<Ulid>,
    moved: &HashSet<Ulid>,
) -> Result<(), Error> {
    for list in list::manifests(target)? {
        if skip == Some(list.manifest.id) {
            continue;
        }
        for item in list::documents(target, &list)? {
            if moved.contains(&item.id) {
                return Err(Error::Conflict {
                    items: vec![item.id],
                    paths: vec![list.item_path(item.id)],
                });
            }
        }
    }
    Ok(())
}

/// Reject a move that would carry a populated value across a Space or a
/// secrecy boundary.
///
/// Each Space has its own key (ADR 0003) and re-encryption does not exist, so
/// an envelope is only meaningful in its own Space; reparsing would also turn
/// envelope-looking plaintext into a secret value or expose an envelope as text.
fn reject_secret_crossings(
    item: &Item,
    source: &list::List,
    target: &list::List,
    cross_space: bool,
) -> Result<(), Error> {
    let secret = |list: &list::List, key: &str| {
        list.manifest
            .fields
            .iter()
            .any(|field| field.key == key && field.secret)
    };
    for key in item.fields.keys() {
        let from = secret(source, key);
        if from && cross_space {
            return Err(Error::Validation(
                "cannot move secret values across Spaces until re-encryption exists".into(),
            ));
        }
        if from != secret(target, key) {
            return Err(Error::Validation(
                "cannot move a value between secret and non-secret Fields".into(),
            ));
        }
    }
    Ok(())
}

/// Move Items in one Space Commit, or copy then delete across two Spaces.
///
/// Both Writers preflight before either publishes. After publication, failures
/// return partial progress and diagnostics rather than pretending to roll back.
///
/// # Errors
/// Before publication: [`Error::Validation`] for a move onto the same List,
/// duplicate ULIDs, a populated secret value moving to another Space, a
/// populated value moving between a secret and a non-secret Field, or Items
/// invalid under the target schema;
/// [`Error::Permission`] without an Actor-bound Grant for either Space;
/// [`Error::NotFound`] for an unknown Space, List, or Item;
/// [`Error::Conflict`] when a target Item already has a moved ULID; and any
/// [`crate::Writer::preflight`] error for either side. A failure after a
/// Commit is published is reported in [`MoveResult::failure`], not as `Err`.
pub fn move_to(
    profile: &Profile,
    from: ListRef,
    to: ListRef,
    ids: &[Ulid],
    actor: &Actor,
    grants: &[Grant],
) -> Result<MoveResult, Error> {
    if from == to {
        return Err(Error::Validation("no changes to commit".into()));
    }
    let find_grant = |id| {
        grants
            .iter()
            .find(|grant| grant.space_id() == id && grant.actor() == actor.identity())
            .ok_or_else(|| Error::Permission {
                path: String::new(),
                level: crate::RuleLevel::None,
            })
    };
    let source_grant = find_grant(from.space_id)?;
    let target_grant = find_grant(to.space_id)?;
    let LockedMove {
        source,
        target,
        guards,
    } = LockedMove::acquire(profile, (source_grant, target_grant), actor)?;
    let source_list = list::resolve(&source, from.list_id, actor, source_grant)?;
    let target_list = list::resolve(&target, to.list_id, actor, target_grant)?;
    let mut seen = HashSet::new();
    for id in ids {
        if !seen.insert(*id) {
            return Err(Error::Validation("duplicate Item ULID in move".into()));
        }
    }
    let skip = (from.space_id == to.space_id).then_some(from.list_id);
    reject_target_collisions(&target, skip, &seen)?;
    let mut items = vec![];
    for id in ids {
        let item = crud::read_item(&source, &source_list, *id)?;
        reject_secret_crossings(
            &item,
            &source_list,
            &target_list,
            from.space_id != to.space_id,
        )?;
        items.push(item);
    }
    let mut copied = vec![];
    let mut deleted = vec![];
    for (id, item) in ids.iter().zip(items) {
        let bytes = item.to_markdown(&source_list.manifest)?;
        let item = ItemDocument::parse(&bytes, &target_list.manifest)?;
        let bytes = item.to_markdown(&target_list.manifest)?.into_bytes();
        if from.space_id == to.space_id {
            copied.push(FileChange::Rename {
                from: source_list.item_path(*id),
                to: target_list.item_path(*id),
                bytes,
            });
        } else {
            copied.push(FileChange::Write {
                path: target_list.item_path(*id),
                bytes,
            });
            deleted.push(FileChange::Delete {
                path: source_list.item_path(*id),
            });
        }
    }
    let copy = CommitRequest::new(
        Op::MoveItems,
        SubjectContext::new(Op::MoveItems, ids.len(), &target_list.manifest.name)
            .default_subject()?,
        copied,
    );
    let source_writer = guards.source.writer(&source);
    if from.space_id == to.space_id {
        let result = source_writer.commit(actor, source_grant, &copy)?;
        let oid = crud::single_commit(&result)?;
        return Ok(MoveResult {
            batch: result.batch,
            copied: Some(oid.clone()),
            deleted: Some(oid),
            partial: false,
            failure: None,
        });
    }
    let delete = CommitRequest::new(
        Op::MoveItems,
        SubjectContext::new(Op::MoveItems, ids.len(), &source_list.manifest.name)
            .default_subject()?,
        deleted,
    )
    .with_batch(copy.batch);
    let target_writer = guards.target().writer(&target);
    target_writer.preflight(actor, target_grant, &copy)?;
    source_writer.preflight(actor, source_grant, &delete)?;
    publish_move(
        &target_writer,
        &source_writer,
        actor,
        target_grant,
        source_grant,
        &copy,
        &delete,
    )
}

/// The write locks a move holds: one for a same-Space move, both Spaces'
/// for a cross-Space move.
struct MoveGuards {
    source: crud::WriteGuard,
    target: Option<crud::WriteGuard>,
}

/// The opened source and target Spaces of a move and the locks it holds.
struct LockedMove {
    source: Space,
    target: Space,
    guards: MoveGuards,
}

impl LockedMove {
    /// Locate both Spaces from `_space.toml` alone, lock them in Space ULID
    /// order (the order `undo_batch` uses, so moves in opposite directions
    /// cannot each hold one lock and wait for the other), and only then open
    /// them, because opening scans List manifests that a locked writer may be
    /// replacing.
    fn acquire(
        profile: &Profile,
        (source_grant, target_grant): (&Grant, &Grant),
        actor: &Actor,
    ) -> Result<Self, Error> {
        let source_id = source_grant.space_id();
        let target_id = target_grant.space_id();
        let source_root = space::locate(profile, source_id, actor, Some(source_grant))?;
        let target_root = space::locate(profile, target_id, actor, Some(target_grant))?;
        let (source_lock, target_lock) = match source_id.cmp(&target_id) {
            std::cmp::Ordering::Equal => (space::lock_root(&source_root)?, None),
            std::cmp::Ordering::Less => {
                let source = space::lock_root(&source_root)?;
                (source, Some(space::lock_root(&target_root)?))
            }
            std::cmp::Ordering::Greater => {
                let target = space::lock_root(&target_root)?;
                (space::lock_root(&source_root)?, Some(target))
            }
        };
        let source = Space::open(&source_root)?;
        let target = Space::open(&target_root)?;
        source.ensure_writable()?;
        target.ensure_writable()?;
        let guards = MoveGuards {
            source: crud::WriteGuard::with_lock(&source, actor, source_grant, source_lock)?,
            target: target_lock
                .map(|lock| crud::WriteGuard::with_lock(&target, actor, target_grant, lock))
                .transpose()?,
        };
        Ok(Self {
            source,
            target,
            guards,
        })
    }
}

impl MoveGuards {
    /// The guard for the target Space, which is the source's for a same-Space move.
    fn target(&self) -> &crud::WriteGuard {
        self.target.as_ref().unwrap_or(&self.source)
    }
}
fn publish_move(
    target: &Writer<'_>,
    source: &Writer<'_>,
    actor: &Actor,
    target_grant: &Grant,
    source_grant: &Grant,
    copy: &CommitRequest,
    delete: &CommitRequest,
) -> Result<MoveResult, Error> {
    let copied = match target.commit(actor, target_grant, copy) {
        Ok(result) => crud::single_commit(&result)?,
        Err(error @ Error::Published { .. }) => {
            let Error::Published { oid, .. } = &error else {
                unreachable!()
            };
            return Ok(MoveResult {
                batch: copy.batch,
                copied: Some(oid.clone()),
                deleted: None,
                partial: true,
                failure: Some(Box::new(error)),
            });
        }
        Err(error) => return Err(error),
    };
    let mut result = MoveResult {
        batch: copy.batch,
        copied: Some(copied),
        deleted: None,
        partial: false,
        failure: None,
    };
    match source
        .commit(actor, source_grant, delete)
        .and_then(|deleted| crud::single_commit(&deleted))
    {
        Ok(deleted) => result.deleted = Some(deleted),
        Err(error) => {
            if let Error::Published { oid, .. } = &error {
                result.deleted = Some(oid.clone());
            }
            result.partial = true;
            result.failure = Some(Box::new(error));
        }
    }
    Ok(result)
}

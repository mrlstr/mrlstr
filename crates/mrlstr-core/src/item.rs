//! Item CRUD and identity-preserving moves; all publication goes through Writer.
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

/// Partial replacement; Field map None unsets a key, Some sets it.
#[derive(Debug, Clone, PartialEq)]
pub struct ItemPatch {
    /// Stable Item identity.
    pub id: Ulid,
    /// Optional replacement title.
    pub title: Option<String>,
    /// Optional replacement completion value.
    pub done: Option<bool>,
    /// Optional replacement ordering key.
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
pub fn get(
    space: &Space,
    list_id: Ulid,
    id: Ulid,
    actor: &Actor,
    grant: &Grant,
) -> Result<Item, Error> {
    let list = list::resolve(space, list_id, actor, grant)?;
    crud::require_read(grant, &list.item_path(id))?;
    read(space, &list, id)
}

fn read(space: &Space, list: &list::List, id: Ulid) -> Result<Item, Error> {
    let item = ItemDocument::parse(
        &crud::read(space.root(), &list.item_path(id))?,
        &list.manifest,
    )?;
    if item.id != id {
        return Err(Error::Validation(
            "Item ULID does not match filename".into(),
        ));
    }
    Ok(item)
}

/// Add Items after the current last sort key in one Commit.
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
pub fn add_with_clock(
    space: &Space,
    list_id: Ulid,
    inputs: Vec<ItemInput>,
    actor: &Actor,
    grant: &Grant,
    clock: Clock,
) -> Result<WriteResult<Vec<Item>>, Error> {
    let list = list::resolve(space, list_id, actor, grant)?;
    let existing = list::documents(space, &list)?;
    let mut previous_key = existing.last().map(|item| item.sort.clone());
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
        previous_key = Some(item.sort.clone());
        changes.push(crud::write(list.item_path(item.id), bytes));
        items.push(item);
    }
    let request = CommitRequest::new(
        Op::AddItems,
        SubjectContext::new(Op::AddItems, items.len(), &list.manifest.name).default_subject()?,
        changes,
    );
    let result = Writer::new(space)
        .with_clock(clock)
        .commit(actor, grant, &request)?;
    Ok(WriteResult {
        value: items,
        batch: result.batch,
        commits: result.commits,
    })
}

/// Apply patches atomically; identical bytes return Validation without a Commit.
pub fn update(
    space: &Space,
    list_id: Ulid,
    patches: Vec<ItemPatch>,
    actor: &Actor,
    grant: &Grant,
) -> Result<WriteResult<Vec<Item>>, Error> {
    let list = list::resolve(space, list_id, actor, grant)?;
    let mut changes = vec![];
    let mut items = vec![];
    let mut seen = HashSet::new();
    for patch in patches {
        if !seen.insert(patch.id) {
            return Err(Error::Validation("duplicate Item ULID in update".into()));
        }
        let mut item = read(space, &list, patch.id)?;
        if let Some(title) = patch.title {
            item.title = title;
        }
        if let Some(done) = patch.done {
            item.done = Some(done);
        }
        if let Some(sort) = patch.sort {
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
                if !list.manifest.fields.iter().any(|field| field.key == key) {
                    return Err(Error::Validation("unknown custom Field key".into()));
                }
                item.fields.remove(&key);
            }
        }
        let bytes = item.to_markdown(&list.manifest)?;
        let item = ItemDocument::parse(&bytes, &list.manifest)?;
        if bytes != crud::read(space.root(), &list.item_path(item.id))? {
            changes.push(crud::write(list.item_path(item.id), bytes));
        }
        items.push(item);
    }
    crud::commit(
        space,
        actor,
        grant,
        &SubjectContext::new(Op::UpdateItems, changes.len(), &list.manifest.name),
        changes,
        items,
    )
}

/// Delete selected Items in one Commit; Agent confirmation is enforced by Writer.
pub fn delete(
    space: &Space,
    list_id: Ulid,
    ids: &[Ulid],
    actor: &Actor,
    grant: &Grant,
) -> Result<WriteResult<()>, Error> {
    let list = list::resolve(space, list_id, actor, grant)?;
    let mut changes = vec![];
    for id in ids {
        read(space, &list, *id)?;
        changes.push(FileChange::Delete {
            path: list.item_path(*id),
        });
    }
    crud::commit(
        space,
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

/// Move Items in one Space Commit, or copy then delete across two Spaces.
///
/// Both Writers preflight before either publishes. After publication, failures
/// return partial progress and diagnostics rather than pretending to roll back.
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
    let source = space::open(profile, from.space_id, actor, Some(source_grant))?;
    let target = space::open(profile, to.space_id, actor, Some(target_grant))?;
    source.ensure_writable()?;
    target.ensure_writable()?;
    let source_list = list::resolve(&source, from.list_id, actor, source_grant)?;
    let target_list = list::resolve(&target, to.list_id, actor, target_grant)?;
    let mut seen = HashSet::new();
    for id in ids {
        if !seen.insert(*id) {
            return Err(Error::Validation("duplicate Item ULID in move".into()));
        }
    }
    for list in list::manifests(&target)? {
        if from.space_id == to.space_id && list.manifest.id == from.list_id {
            continue;
        }
        for item in list::documents(&target, &list)? {
            if seen.contains(&item.id) {
                return Err(Error::Conflict {
                    items: vec![item.id],
                });
            }
        }
    }
    let mut copied = vec![];
    let mut deleted = vec![];
    for id in ids {
        let item = read(&source, &source_list, *id)?;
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
    if from.space_id == to.space_id {
        let result = Writer::new(&source).commit(actor, source_grant, &copy)?;
        return Ok(MoveResult {
            batch: result.batch,
            copied: Some(result.commits[0].clone()),
            deleted: Some(result.commits[0].clone()),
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
    let source_writer = Writer::new(&source);
    let target_writer = Writer::new(&target);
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
        Ok(result) => result.commits[0].clone(),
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
    match source.commit(actor, source_grant, delete) {
        Ok(deleted) => result.deleted = Some(deleted.commits[0].clone()),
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

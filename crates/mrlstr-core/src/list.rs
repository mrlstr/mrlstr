//! List and Field CRUD through the attributed Writer.
//!
//! Every write holds [`Space::lock_writes`] from before it reads the state it
//! is based on through publication, with the Writer pinned to the HEAD read
//! under the lock.
use crate::{
    Actor, CommitTemplate, Error, FORMAT, Field, FileChange, Grant, ItemDocument, Kind,
    ListManifest, Op, WriteResult, crud,
    slug::{self, SlugKind},
    space::Space,
};
use ulid::Ulid;

/// A List manifest and its current Space-relative slug.
#[derive(Debug, Clone, PartialEq)]
pub struct List {
    /// Validated schema and stable identity.
    pub manifest: ListManifest,
    /// Mutable directory slug.
    pub slug: String,
}

/// Initial List schema.
#[derive(Debug, Clone, PartialEq)]
pub struct ListInput {
    /// Human-readable name.
    pub name: String,
    /// Default presentation.
    pub kind: Kind,
    /// Explicit completion opt-in; Checklist is always completable.
    pub completable: bool,
    /// Ordered Field definitions.
    pub fields: Vec<Field>,
    /// Validated reservation; not automatically applied.
    pub commit_template: Option<String>,
}

/// Replacement completion opt-in, Fields, and Commit Template; omitted name is kept.
#[derive(Debug, Clone, PartialEq)]
pub struct ListSchema {
    /// Optional display-name replacement; use rename to change the slug too.
    pub name: Option<String>,
    /// Replacement completion opt-in; cannot disable implicit Checklist completion.
    pub completable: bool,
    /// Complete replacement Field definitions.
    pub fields: Vec<Field>,
    /// Replacement template; None removes it.
    pub commit_template: Option<String>,
}

impl List {
    pub(crate) fn manifest_path(&self) -> String {
        format!("lists/{}/_list.toml", self.slug)
    }
    pub(crate) fn item_path(&self, id: Ulid) -> String {
        format!("lists/{}/items/{id}.md", self.slug)
    }
}

/// Read the Lists whose manifests the Grant can read, in slug order.
///
/// Lists whose `_list.toml` is below Read are omitted rather than reported, so
/// the result reveals nothing about denied paths.
///
/// # Errors
/// Returns [`Error::Permission`] with an empty path if the Grant is not bound to
/// this Space and Actor, [`Error::Validation`] for an invalid slug, manifest, or
/// duplicate List ULID, and filesystem errors.
pub fn all(space: &Space, actor: &Actor, grant: &Grant) -> Result<Vec<List>, Error> {
    crud::authorize(space, actor, grant)?;
    let mut readable = vec![];
    for list in manifests(space)? {
        if crud::readable(grant, &list.manifest_path())? {
            readable.push(list);
        }
    }
    Ok(readable)
}

/// Resolve a List by ULID, never by its mutable name.
///
/// # Errors
/// As [`all`], plus [`Error::NotFound`] for an unknown ULID and
/// [`Error::Permission`] naming `_list.toml` when it is below Read.
pub fn get(space: &Space, id: Ulid, actor: &Actor, grant: &Grant) -> Result<List, Error> {
    let list = resolve(space, id, actor, grant)?;
    crud::require_read(grant, &list.manifest_path())?;
    Ok(list)
}

/// Find a List for an operation authorized elsewhere: by the Writer on the
/// actual diff for writes, or by Item path rules for Item reads.
pub(crate) fn resolve(
    space: &Space,
    id: Ulid,
    actor: &Actor,
    grant: &Grant,
) -> Result<List, Error> {
    crud::authorize(space, actor, grant)?;
    manifests(space)?
        .into_iter()
        .find(|list| list.manifest.id == id)
        .ok_or(Error::NotFound)
}

/// Every List in the Space, unfiltered by path rules.
pub(crate) fn manifests(space: &Space) -> Result<Vec<List>, Error> {
    let mut lists = vec![];
    let mut ids = std::collections::HashSet::new();
    for slug in crud::entries(space.root(), "lists")? {
        slug::validate(&slug)?;
        let relative = format!("lists/{slug}/_list.toml");
        let text = match crud::read(space.root(), &relative) {
            Ok(text) => text,
            Err(Error::NotFound) => continue,
            Err(error) => return Err(error),
        };
        let manifest = ListManifest::parse(&text)?;
        if !ids.insert(manifest.id) {
            return Err(Error::Validation("duplicate List ULID in Space".into()));
        }
        lists.push(List { manifest, slug });
    }
    Ok(lists)
}

/// Create one List and its Fields in one Commit.
///
/// # Errors
/// Returns [`Error::Permission`] with an empty path if the Grant is not bound to
/// this Space and Actor, and [`Error::Validation`] for an invalid schema.
/// Also returns any [`crate::Writer::commit`] error, including
/// [`Error::Permission`] for a denied path of the actual diff and
/// [`Error::Published`] after publication.
pub fn create(
    space: &Space,
    input: ListInput,
    actor: &Actor,
    grant: &Grant,
) -> Result<WriteResult<List>, Error> {
    let guard = crud::WriteGuard::acquire(space, actor, grant)?;
    let used = crud::entries(space.root(), "lists")?;
    let refs: Vec<_> = used.iter().map(String::as_str).collect();
    let slug = slug::derive(&input.name, SlugKind::List, &refs);
    let list = List {
        slug,
        manifest: ListManifest {
            format: FORMAT,
            id: Ulid::generate(),
            name: input.name,
            kind: input.kind,
            completable: input.completable,
            fields: input.fields,
            views: vec![crate::view::seed(input.kind)],
            commit: input
                .commit_template
                .map(|template| CommitTemplate { template }),
        },
    };
    list.manifest.validate_for_write()?;
    let changes = vec![crud::write(list.manifest_path(), list.manifest.to_toml()?)];
    crud::commit(
        space,
        &guard,
        actor,
        grant,
        &crate::SubjectContext::new(Op::CreateList, 1, &list.manifest.name),
        changes,
        list,
    )
}

/// Replace a schema and revalidate all Items before publishing one Commit.
///
/// Removed keys disappear in the same Commit. Type changes parse the existing
/// serialized scalar/array under the new declaration, without lossy coercions.
///
/// # Errors
/// Returns [`Error::Permission`] with an empty path if the Grant is not bound to
/// this Space and Actor, [`Error::NotFound`] for an unknown List, and
/// [`Error::Validation`] for an invalid schema, a secrecy change of a Field
/// that any Item has a value for (in either direction), or an Item value
/// incompatible with the new Field types, or disabling completion while any
/// Item carries `done`.
/// Also returns any [`crate::Writer::commit`] error, including
/// [`Error::Permission`] for a denied path of the actual diff and
/// [`Error::Published`] after publication.
pub fn update_schema(
    space: &Space,
    id: Ulid,
    schema: ListSchema,
    actor: &Actor,
    grant: &Grant,
) -> Result<WriteResult<List>, Error> {
    let guard = crud::WriteGuard::acquire(space, actor, grant)?;
    let old = resolve(space, id, actor, grant)?;
    let mut next = old.clone();
    if let Some(name) = schema.name {
        next.manifest.name = name;
    }
    next.manifest.fields = schema.fields;
    next.manifest.completable = schema.completable;
    next.manifest.commit = schema
        .commit_template
        .map(|template| CommitTemplate { template });
    next.manifest.validate_for_write()?;
    let broken = crate::view::broken_by(&old.manifest, &next.manifest);
    if !broken.is_empty() {
        return Err(Error::Validation(format!(
            "schema change breaks Views: {}",
            broken.join(", ")
        )));
    }
    let narrowed = next
        .manifest
        .fields
        .iter()
        .any(|field| narrows_choices(&old.manifest, field));
    let flipped: Vec<&str> = next
        .manifest
        .fields
        .iter()
        .filter(|field| {
            old.manifest
                .fields
                .iter()
                .any(|old| old.key == field.key && old.secret != field.secret)
        })
        .map(|field| field.key.as_str())
        .collect();
    let affects_items = (old.manifest.is_completable() && !next.manifest.is_completable())
        || old.manifest.fields.iter().any(|field| {
            next.manifest
                .fields
                .iter()
                .find(|next| next.key == field.key)
                .is_none_or(|next| {
                    next.field_type != field.field_type || next.secret != field.secret
                })
        });
    let items = if affects_items || narrowed {
        documents(space, &old)?
    } else {
        vec![]
    };
    // Reparsing would accept plaintext that looks like an envelope as secret,
    // or expose an envelope as ordinary text; neither is a real conversion.
    if items
        .iter()
        .any(|item| flipped.iter().any(|key| item.fields.contains_key(*key)))
    {
        return Err(Error::Validation(
            "cannot change Field secrecy until encryption exists".into(),
        ));
    }
    let mut changes = vec![crud::write(next.manifest_path(), next.manifest.to_toml()?)];
    let mut rewritten = vec![];
    if affects_items {
        for mut item in items {
            item.fields
                .retain(|key, _| next.manifest.fields.iter().any(|field| &field.key == key));
            let bytes = item.to_markdown(&old.manifest)?;
            rewritten.push(ItemDocument::parse(&bytes, &next.manifest)?);
        }
    } else {
        rewritten = items;
    }
    if narrowed {
        within_choices(&rewritten, &old.manifest, &next.manifest)?;
    }
    if affects_items {
        for item in &rewritten {
            changes.push(crud::write(
                next.item_path(item.id),
                item.to_markdown(&next.manifest)?,
            ));
        }
    }
    crud::commit(
        space,
        &guard,
        actor,
        grant,
        &crate::SubjectContext::new(Op::UpdateListSchema, 1, &next.manifest.name),
        changes,
        next,
    )
}

/// Whether `field` in the replacement schema drops a choice its
/// predecessor declared (or first declares choices at all). Widening and
/// unrelated option edits are not narrowing.
fn narrows_choices(old: &ListManifest, field: &Field) -> bool {
    let Ok(Some(next)) = crate::query::choices(field) else {
        return false;
    };
    let Some(was) = old.fields.iter().find(|was| was.key == field.key) else {
        return false;
    };
    match crate::query::choices(was) {
        Ok(Some(was)) => was.iter().any(|choice| !next.contains(choice)),
        _ => true,
    }
}

/// Whatever else a schema change does, no Item may end up outside the new
/// `choices` of a Field that was narrowed; the offenders are named by ULID.
/// Items already outside an unchanged or widened choice set are tolerated,
/// as reads tolerate them.
fn within_choices(
    items: &[ItemDocument],
    old: &ListManifest,
    next: &ListManifest,
) -> Result<(), Error> {
    let narrowed = ListManifest {
        fields: next
            .fields
            .iter()
            .filter(|field| narrows_choices(old, field))
            .cloned()
            .collect(),
        ..next.clone()
    };
    let offenders: Vec<String> = items
        .iter()
        .filter(|item| item.check_choices(&narrowed).is_err())
        .map(|item| item.id.to_string())
        .collect();
    if offenders.is_empty() {
        Ok(())
    } else {
        Err(Error::Validation(format!(
            "narrowed choices exclude Items: {}",
            offenders.join(", ")
        )))
    }
}

/// Rename the manifest and every Item path together, preserving all ULIDs.
///
/// # Errors
/// Returns [`Error::Permission`] with an empty path if the Grant is not bound to
/// this Space and Actor, [`Error::NotFound`] for an unknown List, and
/// [`Error::Validation`] for an invalid name or Item.
/// Also returns any [`crate::Writer::commit`] error, including
/// [`Error::Permission`] for a denied path of the actual diff and
/// [`Error::Published`] after publication.
pub fn rename(
    space: &Space,
    id: Ulid,
    name: &str,
    actor: &Actor,
    grant: &Grant,
) -> Result<WriteResult<List>, Error> {
    let guard = crud::WriteGuard::acquire(space, actor, grant)?;
    let old = resolve(space, id, actor, grant)?;
    let used = crud::entries(space.root(), "lists")?;
    let refs: Vec<_> = used
        .iter()
        .filter(|slug| **slug != old.slug)
        .map(String::as_str)
        .collect();
    let mut next = old.clone();
    next.slug = slug::derive(name, SlugKind::List, &refs);
    next.manifest.name = name.into();
    let manifest = next.manifest.to_toml()?;
    let mut changes = vec![];
    if next.slug == old.slug {
        changes.push(crud::write(next.manifest_path(), manifest));
    } else {
        changes.push(FileChange::Rename {
            from: old.manifest_path(),
            to: next.manifest_path(),
            bytes: manifest.into_bytes(),
        });
        for item in documents(space, &old)? {
            changes.push(FileChange::Rename {
                from: old.item_path(item.id),
                to: next.item_path(item.id),
                bytes: crud::read(space.root(), &old.item_path(item.id))?.into_bytes(),
            });
        }
    }
    crud::commit(
        space,
        &guard,
        actor,
        grant,
        &crate::SubjectContext::new(Op::RenameList, 1, name),
        changes,
        next,
    )
}

/// Delete one List and all its Items in one permission-checked Commit.
///
/// # Errors
/// Returns [`Error::Permission`] with an empty path if the Grant is not bound to
/// this Space and Actor, [`Error::NotFound`] for an unknown List, and
/// [`Error::Validation`] for an invalid Item. Also returns any
/// [`crate::Writer::commit`] error, including [`Error::ConfirmationRequired`]
/// for an unconfirmed Agent deletion.
pub fn delete(
    space: &Space,
    id: Ulid,
    actor: &Actor,
    grant: &Grant,
) -> Result<WriteResult<()>, Error> {
    let guard = crud::WriteGuard::acquire(space, actor, grant)?;
    let list = resolve(space, id, actor, grant)?;
    let mut changes = vec![FileChange::Delete {
        path: list.manifest_path(),
    }];
    for item in documents(space, &list)? {
        changes.push(FileChange::Delete {
            path: list.item_path(item.id),
        });
    }
    crud::commit(
        space,
        &guard,
        actor,
        grant,
        &crate::SubjectContext::new(Op::DeleteList, 1, &list.manifest.name),
        changes,
        (),
    )
}

pub(crate) fn documents(space: &Space, list: &List) -> Result<Vec<ItemDocument>, Error> {
    let mut items = vec![];
    for name in crud::entries(space.root(), &format!("lists/{}/items", list.slug))? {
        items.push(crud::read_item(
            space,
            list,
            crud::item_filename_id(&name)?,
        )?);
    }
    items.sort_by(|a, b| a.sort.cmp(&b.sort).then(a.id.cmp(&b.id)));
    Ok(items)
}

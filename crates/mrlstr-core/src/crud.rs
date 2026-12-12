//! Shared filesystem boundary for unindexed CRUD.
use crate::{
    Actor, CommitRequest, Error, FileChange, Grant, ItemDocument, Oid, RuleLevel, SubjectContext,
    WriteResult, Writer,
    list::List,
    space::{Space, SpaceWriteLock},
};
use std::{
    fs,
    path::{Path, PathBuf},
};

/// Require the Grant to be bound to this Space and Actor, reading nothing.
pub(crate) fn bind(space: &Space, actor: &Actor, grant: &Grant) -> Result<(), Error> {
    if space.id() != Some(grant.space_id()) || grant.actor() != actor.identity() {
        return Err(Error::Permission {
            path: String::new(),
            level: RuleLevel::None,
        });
    }
    Ok(())
}

/// [`bind`], then require `_space.toml` to still carry the Space id.
pub(crate) fn authorize(space: &Space, actor: &Actor, grant: &Grant) -> Result<(), Error> {
    bind(space, actor, grant)?;
    let manifest = crate::SpaceManifest::parse(&read(space.root(), "_space.toml")?)?;
    if space.id() != Some(manifest.id) {
        return Err(Error::Validation(
            "space manifest id changed since open; reopen the space".into(),
        ));
    }
    Ok(())
}

/// Whether the Grant's path rules allow reading one repository-relative path.
pub(crate) fn readable(grant: &Grant, path: &str) -> Result<bool, Error> {
    Ok(grant.level_for(path)? >= RuleLevel::Read)
}

/// Deny a read below [`RuleLevel::Read`] with the same shape a denied write uses.
pub(crate) fn require_read(grant: &Grant, path: &str) -> Result<(), Error> {
    let level = grant.level_for(path)?;
    if level < RuleLevel::Read {
        return Err(Error::Permission {
            path: path.to_owned(),
            level,
        });
    }
    Ok(())
}

pub(crate) fn path(root: &Path, relative: &str) -> Result<PathBuf, Error> {
    let mut path = root.to_path_buf();
    for component in relative.split('/') {
        if matches!(component, "" | "." | "..") || component.contains(['\\', ':', '\0']) {
            return Err(Error::Validation("invalid CRUD path".into()));
        }
        path.push(component);
        match path.symlink_metadata() {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(Error::Validation(
                    "CRUD path passes through a symlink".into(),
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(path)
}

pub(crate) fn entries(root: &Path, relative: &str) -> Result<Vec<String>, Error> {
    let entries = match fs::read_dir(path(root, relative)?) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(error) => return Err(error.into()),
    };
    let mut names = entries
        .map(|entry| {
            let entry = entry?;
            entry
                .file_name()
                .into_string()
                .map_err(|_| Error::Validation("non-UTF-8 CRUD path".into()))
        })
        .collect::<Result<Vec<_>, Error>>()?;
    names.sort();
    Ok(names)
}

pub(crate) fn read(root: &Path, relative: &str) -> Result<String, Error> {
    fs::read_to_string(path(root, relative)?).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            Error::NotFound
        } else {
            error.into()
        }
    })
}

/// Read one Item and require the ULID in its front matter to match its filename.
pub(crate) fn read_item(space: &Space, list: &List, id: ulid::Ulid) -> Result<ItemDocument, Error> {
    let item = ItemDocument::parse(&read(space.root(), &list.item_path(id))?, &list.manifest)?;
    if item.id != id {
        return Err(Error::Validation(
            "Item ULID does not match filename".into(),
        ));
    }
    Ok(item)
}

/// The ULID an `items/<ULID>.md` filename names.
pub(crate) fn item_filename_id(name: &str) -> Result<ulid::Ulid, Error> {
    let id = name
        .strip_suffix(".md")
        .ok_or_else(|| Error::Validation("invalid Item filename".into()))?;
    crate::domain::parse_canonical_ulid(id)
}

/// The one Commit a single-Space write publishes.
pub(crate) fn single_commit<T>(result: &WriteResult<T>) -> Result<Oid, Error> {
    result
        .commits
        .first()
        .cloned()
        .ok_or_else(|| Error::Validation("writer published no commit".into()))
}

pub(crate) fn write(path: String, bytes: String) -> FileChange {
    FileChange::Write {
        path,
        bytes: bytes.into_bytes(),
    }
}

/// Proof that the Space write lock is held, with the HEAD read under it.
///
/// Every CRUD write acquires one guard before reading the state it bases the
/// write on and publishes through [`Self::writer`], so the Writer refuses to
/// publish on any HEAD other than the one the write was prepared against.
/// Helpers that publish take `&WriteGuard` instead of locking again: a second
/// lock on the same file from one thread blocks forever.
pub(crate) struct WriteGuard {
    _lock: SpaceWriteLock,
    head: Option<Oid>,
}

impl WriteGuard {
    /// Check the Grant binding, take the Space write lock, then validate
    /// `_space.toml` and read HEAD under it.
    ///
    /// The binding check reads nothing, so an unbound Grant never waits for,
    /// or creates, the lock file; the manifest is read only under the lock,
    /// because a locked writer may be replacing it.
    pub(crate) fn acquire(space: &Space, actor: &Actor, grant: &Grant) -> Result<Self, Error> {
        bind(space, actor, grant)?;
        Self::with_lock(space, actor, grant, space.lock_writes()?)
    }

    /// Complete a guard from a lock already held on `space`.
    pub(crate) fn with_lock(
        space: &Space,
        actor: &Actor,
        grant: &Grant,
        lock: SpaceWriteLock,
    ) -> Result<Self, Error> {
        authorize(space, actor, grant)?;
        let repository = crate::commit::open_repository(space)?;
        let head = match repository.head() {
            Ok(head) => Some(Oid::from_git(head.peel_to_commit()?.id())?),
            Err(error) if error.code() == git2::ErrorCode::UnbornBranch => None,
            Err(error) => return Err(error.into()),
        };
        Ok(Self { _lock: lock, head })
    }

    /// A Writer pinned to the HEAD read under the lock.
    pub(crate) fn writer<'s>(&self, space: &'s Space) -> Writer<'s> {
        let writer = Writer::new(space);
        match &self.head {
            Some(head) => writer.with_expected_head(head.clone()),
            None => writer.with_expected_unborn(),
        }
    }
}

pub(crate) fn commit<T>(
    space: &Space,
    guard: &WriteGuard,
    actor: &Actor,
    grant: &Grant,
    subject: &SubjectContext,
    changes: Vec<FileChange>,
    value: T,
) -> Result<WriteResult<T>, Error> {
    let request = CommitRequest::new(subject.op, subject.default_subject()?, changes);
    let result = guard.writer(space).commit(actor, grant, &request)?;
    Ok(WriteResult {
        value,
        batch: result.batch,
        commits: result.commits,
    })
}

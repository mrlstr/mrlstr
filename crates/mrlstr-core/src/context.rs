//! Shared Context Entry memory, persisted expiry, and bounded attributed writes.

use std::{collections::HashSet, fmt, fs, str::FromStr, time::Duration};

use jiff::Timestamp;

use crate::{
    Actor, ActorId, ChangeKind, Clock, CommitRequest, ContextEntryDocument, Error, FileChange,
    Grant, Op, PathChange, Space, SubjectContext, WriteResult, Writer, crud, slug,
};

const DEFAULT_TTL: Duration = Duration::from_hours(7 * 24);
const MAX_TTL: Duration = Duration::from_hours(90 * 24);
pub(crate) const SPACE_MAX_BYTES: u64 = 2 * 1024 * 1024;

/// A portable Context Entry filename stem, validated without silently slugging.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ContextKey(String);

impl ContextKey {
    /// Parse lowercase ASCII alphanumeric segments joined by single hyphens.
    ///
    /// # Errors
    /// Returns [`Error::Validation`] for an empty key, device name, traversal,
    /// separator, or any character outside the specified grammar.
    pub fn parse(key: &str) -> Result<Self, Error> {
        slug::validate(key)?;
        Ok(Self(key.to_owned()))
    }

    /// The validated filename stem.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn path(&self) -> String {
        format!("context/{}.md", self.0)
    }
}

impl fmt::Display for ContextKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for ContextKey {
    type Err = Error;

    fn from_str(key: &str) -> Result<Self, Error> {
        Self::parse(key)
    }
}

/// One shared memory value and its authoritative last-writer metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextEntry {
    /// Validated filename stem.
    pub key: ContextKey,
    /// Last writer's identity, independent of its display name.
    pub author: ActorId,
    /// Last write instant.
    pub updated: Timestamp,
    /// Absolute expiry retained in the file; absent means no expiry.
    pub expires: Option<Timestamp>,
    /// Canonical UTF-8 Markdown: LF line endings and, unless empty, exactly
    /// one final LF, whatever the bytes on disk hold.
    pub value: String,
}

impl ContextEntry {
    /// Whether expiry has been reached; entries without expiry never expire.
    pub fn is_expired(&self, now: Timestamp) -> bool {
        self.expires.is_some_and(|expires| expires <= now)
    }
}

impl TryFrom<ContextEntryDocument> for ContextEntry {
    type Error = Error;

    fn try_from(document: ContextEntryDocument) -> Result<Self, Error> {
        document.validate()?;
        let parse_time = |value: &str| {
            value
                .parse::<Timestamp>()
                .map_err(|error| Error::Validation(error.to_string()))
        };
        Ok(Self {
            key: ContextKey::parse(&document.key)?,
            author: document.author.parse()?,
            updated: parse_time(&document.updated)?,
            expires: document.expires.as_deref().map(parse_time).transpose()?,
            value: crate::document::canonical_body(&document.body),
        })
    }
}

/// Read a permitted entry; missing and expired entries both return None.
///
/// Reads never delete files or publish expiry Commits.
///
/// # Errors
/// Returns [`Error::Permission`] for an unbound Grant or path below Read,
/// [`Error::Validation`] for an invalid key, document, or symlink path, and
/// filesystem errors.
pub fn get(
    space: &Space,
    key: &str,
    actor: &Actor,
    grant: &Grant,
) -> Result<Option<ContextEntry>, Error> {
    crud::authorize(space, actor, grant)?;
    let key = ContextKey::parse(key)?;
    crud::require_read(grant, &key.path())?;
    let text = match crud::read(space.root(), &key.path()) {
        Ok(text) => text,
        Err(Error::NotFound) => return Ok(None),
        Err(error) => return Err(error),
    };
    let entry = ContextEntry::try_from(ContextEntryDocument::parse(key.as_str(), &text)?)?;
    Ok((!entry.is_expired(Timestamp::now())).then_some(entry))
}

/// List readable, unexpired entries sorted by key, without changing history.
///
/// # Errors
/// Returns [`Error::Permission`] for an unbound Grant, [`Error::Validation`]
/// for invalid readable files or symlink paths, and filesystem errors.
pub fn all(space: &Space, actor: &Actor, grant: &Grant) -> Result<Vec<ContextEntry>, Error> {
    crud::authorize(space, actor, grant)?;
    let now = Timestamp::now();
    let mut entries = vec![];
    for name in crud::entries(space.root(), "context")? {
        let path = format!("context/{name}");
        let Some(stem) = name.strip_suffix(".md") else {
            continue;
        };
        if !crud::readable(grant, &path)? {
            continue;
        }
        let key = ContextKey::parse(stem)?;
        let text = crud::read(space.root(), &path)?;
        let entry = ContextEntry::try_from(ContextEntryDocument::parse(key.as_str(), &text)?)?;
        if !entry.is_expired(now) {
            entries.push(entry);
        }
    }
    entries.sort_by(|left, right| left.key.cmp(&right.key));
    Ok(entries)
}

/// Set shared memory with a default seven-day TTL in one Commit.
///
/// # Errors
/// As [`set_with_clock`].
pub fn set(
    space: &Space,
    key: &str,
    value: &str,
    ttl: Option<Duration>,
    actor: &Actor,
    grant: &Grant,
) -> Result<WriteResult<ContextEntry>, Error> {
    set_with_clock(space, key, value, ttl, actor, grant, Clock::System)
}

/// Set memory using one injected instant for metadata and Commit signatures.
///
/// TTL must be positive and at most 90 days. Values may occupy at most 64 KiB
/// of canonical UTF-8; all Context Entry files together may occupy 2 MiB. The
/// Space write lock is held from the cap check through publication.
///
/// # Errors
/// Returns [`Error::Permission`] for an unbound Grant or denied path,
/// [`Error::Validation`] for invalid keys, TTL, size, documents, symlink paths,
/// or identical bytes. Also returns filesystem errors from the Space write
/// lock and any [`Writer::commit`] error, including [`Error::HeadMoved`] and
/// [`Error::Published`].
pub fn set_with_clock(
    space: &Space,
    key: &str,
    value: &str,
    ttl: Option<Duration>,
    actor: &Actor,
    grant: &Grant,
    clock: Clock,
) -> Result<WriteResult<ContextEntry>, Error> {
    crud::authorize(space, actor, grant)?;
    // The Space cap reads other entries, which the Writer does not recheck.
    let _lock = space.lock_writes()?;
    let key = ContextKey::parse(key)?;
    let path = key.path();
    grant.check(&[PathChange {
        path: path.clone(),
        kind: ChangeKind::Modified,
    }])?;
    let ttl = ttl.unwrap_or(DEFAULT_TTL);
    if ttl.is_zero() || ttl > MAX_TTL {
        return Err(Error::Validation(
            "context TTL must be positive and at most 90 days".into(),
        ));
    }
    if value.len() > crate::document::CONTEXT_BODY_MAX_BYTES {
        return Err(Error::Validation("context body exceeds 64 KiB".into()));
    }
    let signature = actor.signature(clock)?;
    let clock = Clock::Fixed {
        seconds: signature.when().seconds(),
        offset_minutes: signature.when().offset_minutes(),
    };
    let updated = Timestamp::from_second(signature.when().seconds())
        .map_err(|error| Error::Validation(error.to_string()))?;
    let expires = Timestamp::from_nanosecond(
        updated.as_nanosecond()
            + i128::try_from(ttl.as_nanos())
                .map_err(|error| Error::Validation(error.to_string()))?,
    )
    .map_err(|error| Error::Validation(error.to_string()))?;
    let bytes = ContextEntryDocument {
        key: key.to_string(),
        author: actor.identity().to_string(),
        updated: updated.to_string(),
        expires: Some(expires.to_string()),
        body: value.to_owned(),
    }
    .to_markdown()?;
    check_space_cap(space, &key, bytes.len())?;
    let entry = ContextEntry::try_from(ContextEntryDocument::parse(key.as_str(), &bytes)?)?;
    let name = space.writable_manifest()?.name;
    let request = CommitRequest::new(
        Op::ContextSet,
        SubjectContext::new(Op::ContextSet, 1, &name).default_subject()?,
        vec![crud::write(path, bytes)],
    );
    let result = Writer::new(space)
        .with_clock(clock)
        .commit(actor, grant, &request)?;
    Ok(WriteResult {
        value: entry,
        batch: result.batch,
        commits: result.commits,
    })
}

/// Delete entries, including expired ones, in one permission-checked Commit.
///
/// Context is Agent scratch space; deletion does not require confirmation.
///
/// # Errors
/// Returns [`Error::Permission`] for an unbound Grant or denied path,
/// [`Error::NotFound`] for a missing key, [`Error::Validation`] for invalid or
/// duplicate keys, an empty request, or symlink paths. Also returns filesystem
/// errors and any [`Writer::commit`] error, including [`Error::Published`].
pub fn delete(
    space: &Space,
    keys: &[&str],
    actor: &Actor,
    grant: &Grant,
) -> Result<WriteResult<()>, Error> {
    crud::authorize(space, actor, grant)?;
    let _lock = space.lock_writes()?;
    let mut seen = HashSet::new();
    let mut changes = vec![];
    for key in keys {
        let path = ContextKey::parse(key)?.path();
        if !seen.insert(path.clone()) {
            return Err(Error::Validation("duplicate Context key in delete".into()));
        }
        grant.check(&[PathChange {
            path: path.clone(),
            kind: ChangeKind::Deleted,
        }])?;
        crud::read(space.root(), &path)?;
        changes.push(FileChange::Delete { path });
    }
    let name = space.writable_manifest()?.name;
    // The scratch-space API deliberately exempts Context deletion, without
    // weakening the Writer's confirmation rule for arbitrary prepared diffs.
    let request = CommitRequest::new(
        Op::ContextDelete,
        SubjectContext::new(Op::ContextDelete, keys.len(), &name).default_subject()?,
        changes,
    )
    .with_deletes_confirmed(true);
    let result = Writer::new(space).commit(actor, grant, &request)?;
    Ok(WriteResult {
        value: (),
        batch: result.batch,
        commits: result.commits,
    })
}

fn check_space_cap(space: &Space, replaced: &ContextKey, bytes: usize) -> Result<(), Error> {
    let mut total = u64::try_from(bytes).map_err(|error| Error::Validation(error.to_string()))?;
    for name in crud::entries(space.root(), "context")? {
        let Some(stem) = name.strip_suffix(".md") else {
            continue;
        };
        let key = ContextKey::parse(stem)?;
        if key == *replaced {
            continue;
        }
        let path = crud::path(space.root(), &key.path())?;
        total = total
            .checked_add(fs::metadata(path)?.len())
            .ok_or_else(|| Error::Validation("context files exceed 2 MiB".into()))?;
    }
    if total > SPACE_MAX_BYTES {
        return Err(Error::Validation("context files exceed 2 MiB".into()));
    }
    Ok(())
}

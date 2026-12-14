//! Repository-backed Space handle with a format-only write gate.
//!
//! `ensure_writable` is the mandatory format preflight of
//! [`crate::commit::Writer`], not an authorization decision or a mutation API.

use std::{
    fs,
    path::{Path, PathBuf},
};

use git2::{ObjectFormat, Repository};

use crate::{Error, FORMAT, FormatState, ListManifest, SpaceManifest};

/// Settings for a new Space.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceInput {
    /// Human-readable name.
    pub name: String,
    /// Decorative icon.
    pub icon: String,
    /// Decorative color.
    pub color: String,
    /// Require confirmation for Agent deletions.
    pub confirm_deletes: bool,
}

/// Profile discovery information for a Space.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceSummary {
    /// Stable identity.
    pub id: ulid::Ulid,
    /// Display name.
    pub name: String,
    /// Profile-scoped directory slug.
    pub slug: String,
    /// The Space or one of its Lists has a future format; it can be opened
    /// and read, but not written.
    pub read_only: bool,
}

/// Create a human-owned Space, publishing its root Commit before its Profile reference.
///
/// Failure can leave an orphan directory, but never a dangling Profile reference.
/// The whole operation holds the Profile lock, so concurrent creates through
/// any handle choose distinct slugs and keep every reference. It takes no
/// Space write lock: the root Commit goes into a directory this call has just
/// reserved, which no other core writer can know yet.
///
/// # Errors
/// Returns [`Error::Permission`] for an Agent before any directory is
/// created; filesystem or repository errors if the Profile cannot be locked
/// or reread, or the Space cannot be reserved or initialized; any
/// [`crate::Writer::commit`] error for the root Commit; and [`Error::Published`] when the root Commit is live but the Profile
/// manifest could not be saved.
pub fn create(
    profile: &mut crate::profile::Profile,
    input: SpaceInput,
    actor: &crate::Actor,
) -> Result<crate::WriteResult<Space>, Error> {
    let id = ulid::Ulid::generate();
    let grant = crate::Grant::implicit_human(id, actor.identity())?;
    let lock = profile.lock()?;
    let current = profile.current(&lock)?;
    // A failed create can leave an unregistered directory; case-insensitive
    // filesystems alias names that differ only by case.
    let mut used: Vec<String> = current
        .spaces
        .iter()
        .map(|space| space.slug.to_ascii_lowercase())
        .collect();
    for entry in fs::read_dir(&profile.paths().data)? {
        let name = entry?.file_name().to_string_lossy().to_ascii_lowercase();
        if name != "mrlstr.toml" && !name.starts_with('.') {
            used.push(name);
        }
    }
    let used: Vec<_> = used.iter().map(String::as_str).collect();
    let slug = crate::slug::derive(&input.name, crate::slug::SlugKind::Space, &used);
    let root = profile.paths().data.join(&slug);
    let manifest = SpaceManifest {
        format: FORMAT,
        id,
        name: input.name,
        icon: input.icon,
        color: input.color,
        confirm_deletes: input.confirm_deletes,
    };
    let bytes = manifest.to_toml()?.into_bytes();
    // Reserve the directory, including orphan paths not listed by the Profile.
    fs::create_dir(&root)?;
    crate::repository::init(&root)?;
    fs::write(root.join("_space.toml"), &bytes)?;
    let space = Space::open(&root)?;
    let request = crate::CommitRequest::new(
        crate::Op::InitSpace,
        crate::SubjectContext::new(crate::Op::InitSpace, 1, &manifest.name).default_subject()?,
        vec![crate::FileChange::Write {
            path: "_space.toml".into(),
            bytes,
        }],
    );
    let result = crate::Writer::new(&space).commit(actor, &grant, &request)?;
    let oid = crate::crud::single_commit(&result)?;
    let reference = crate::SpaceReference {
        name: manifest.name,
        slug: slug.clone(),
        path: slug.into(),
    };
    profile
        .update_locked(&lock, |next| {
            next.spaces.push(reference);
            Ok(())
        })
        .map_err(|source| Error::Published {
            oid,
            batch: result.batch,
            source: Box::new(source),
        })?;
    Ok(crate::WriteResult {
        value: space,
        batch: result.batch,
        commits: result.commits,
    })
}

/// Find a Space by manifest ULID rather than its mutable slug.
///
/// A human Actor may open any Space of its Profile and passes `None`. An
/// Agent's handle is only opened on a granted repository (ADR 0004), so an
/// Agent must present a Grant bound to itself and to `id`; that check runs
/// before any Space is scanned, so a denial does not reveal whether `id` exists.
///
/// # Errors
/// Returns [`Error::Permission`] with an empty path and level `none` for an
/// Agent without a matching Grant, [`Error::NotFound`] if no registered Space
/// has `id`, and [`Error::Validation`], [`Error::Format`], repository, or
/// filesystem errors for invalid Profile paths. Other Spaces that fail to
/// open are skipped; their first error is returned only when `id` is found
/// nowhere, so one damaged Space never hides a healthy one.
pub fn open(
    profile: &crate::profile::Profile,
    id: ulid::Ulid,
    actor: &crate::Actor,
    grant: Option<&crate::Grant>,
) -> Result<Space, Error> {
    require_grant(id, actor, grant)?;
    profile.manifest().validate_paths(&profile.paths().data)?;
    let mut failure = None;
    for reference in &profile.manifest().spaces {
        // A damaged Space elsewhere in the Profile must not hide this one,
        // nor tell an Agent that an ungranted Space is damaged.
        let space = match Space::open(&profile.paths().data.join(&reference.path)) {
            Ok(space) => space,
            Err(error) => {
                failure.get_or_insert(error);
                continue;
            }
        };
        if identity(space.state()) == Some(id) {
            return Ok(space);
        }
    }
    Err(failure.unwrap_or(Error::NotFound))
}

/// Discover the Profile Spaces the Actor may open.
///
/// A human Actor sees every Space. An Agent sees only Spaces named by a Grant
/// bound to that Agent; Grants bound to other Actors are ignored.
///
/// Discovery is a read, so future-format Spaces are listed with
/// [`SpaceSummary::read_only`] set. A Space whose identity cannot be read (a
/// missing or invalid repository or manifest, or an id that is not a
/// canonical ULID) is skipped, so one damaged Space never hides the others.
///
/// # Errors
/// Returns [`Error::Validation`] or filesystem errors for invalid Profile paths.
pub fn list(
    profile: &crate::profile::Profile,
    actor: &crate::Actor,
    grants: &[crate::Grant],
) -> Result<Vec<SpaceSummary>, Error> {
    profile.manifest().validate_paths(&profile.paths().data)?;
    let human = actor.identity().kind() == crate::ActorKind::Human;
    let granted = |id: ulid::Ulid| {
        human
            || grants
                .iter()
                .any(|grant| grant.actor() == actor.identity() && grant.space_id() == id)
    };
    let mut summaries = vec![];
    for reference in &profile.manifest().spaces {
        let Ok(space) = Space::open(&profile.paths().data.join(&reference.path)) else {
            continue;
        };
        let Some(id) = identity(space.state()) else {
            continue;
        };
        if granted(id) {
            summaries.push(SpaceSummary {
                id,
                name: reference.name.clone(),
                slug: reference.slug.clone(),
                read_only: space.is_read_only(),
            });
        }
    }
    Ok(summaries)
}

/// An Agent may reach a Space only through a Grant bound to it and to `id`.
fn require_grant(
    id: ulid::Ulid,
    actor: &crate::Actor,
    grant: Option<&crate::Grant>,
) -> Result<(), Error> {
    if actor.identity().kind() == crate::ActorKind::Agent
        && !grant.is_some_and(|grant| grant.actor() == actor.identity() && grant.space_id() == id)
    {
        return Err(Error::Permission {
            path: String::new(),
            level: crate::RuleLevel::None,
        });
    }
    Ok(())
}

/// The Space ULID from a supported manifest or the raw `id` of a future one.
fn identity(state: &FormatState<SpaceManifest>) -> Option<ulid::Ulid> {
    match state {
        FormatState::Supported(manifest) => Some(manifest.id),
        FormatState::ReadOnly { raw, .. } => raw
            .get("id")
            .and_then(toml::Value::as_str)
            .and_then(|id| crate::domain::parse_canonical_ulid(id).ok()),
    }
}

/// An opened SHA-256 Space repository with immutable format state.
#[derive(Debug)]
pub struct Space {
    root: PathBuf,
    state: FormatState<SpaceManifest>,
}

impl Space {
    /// Open an exact Space repository and detect unsupported manifest formats.
    ///
    /// # Errors
    /// Rejects invalid repositories, paths, supported manifests, or unknown
    /// lower formats. Higher formats succeed with a read-only handle.
    pub fn open(path: &Path) -> Result<Self, Error> {
        let root = path.canonicalize()?;
        let repository = Repository::open(&root)?;
        if repository.object_format() != ObjectFormat::Sha256
            || repository
                .workdir()
                .is_none_or(|workdir| workdir.canonicalize().ok().as_ref() != Some(&root))
        {
            return Err(Error::Validation(
                "space must be an exact SHA-256 worktree root".into(),
            ));
        }
        let state = read_state(&root)?;
        Ok(Self { root, state })
    }

    /// Canonical worktree root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Space ULID, unless the manifest is an opaque future format.
    pub const fn id(&self) -> Option<ulid::Ulid> {
        match &self.state {
            FormatState::Supported(manifest) => Some(manifest.id),
            FormatState::ReadOnly { .. } => None,
        }
    }

    /// Initial manifest state; future content is available only as opaque TOML.
    pub const fn state(&self) -> &FormatState<SpaceManifest> {
        &self.state
    }

    /// Whether open detected a higher format in this Space or one of its Lists.
    pub const fn is_read_only(&self) -> bool {
        self.state.is_read_only()
    }

    /// Take the Space-wide exclusive write lock.
    ///
    /// Blocks until every other holder, in this or another process, drops its
    /// guard. Holding it across validation and publication serializes writers
    /// that check state the Writer cannot (such as the Context Entry Space
    /// cap); the Writer's compare-and-swap on HEAD still catches writers that
    /// ignore the lock, such as external Git commits. The lock file
    /// `mrlstr-write.lock` in the Git directory is created if missing and never
    /// removed, because deleting it would let two holders lock different files.
    ///
    /// # Errors
    /// Returns repository errors if the Git directory cannot be found and
    /// filesystem errors if the lock file cannot be opened or locked.
    pub fn lock_writes(&self) -> Result<SpaceWriteLock, Error> {
        lock_root(&self.root)
    }

    /// Reject writes before touching files, the Git index, or history.
    ///
    /// # Errors
    /// As [`Self::writable_manifest`].
    /// This format-only gate does not authorize the Actor or perform a write.
    pub fn ensure_writable(&self) -> Result<(), Error> {
        self.writable_manifest().map(drop)
    }

    /// Reread `_space.toml` for a write and return it.
    ///
    /// # Errors
    /// Returns [`Error::Format`] for future manifests, including external format
    /// changes after open, and [`Error::Validation`] if the manifest `id`
    /// differs from the one read at open: a Space `id` is immutable, and a
    /// Grant is checked against the `id` this handle cached. Filesystem and
    /// validation errors also prevent writes.
    pub fn writable_manifest(&self) -> Result<SpaceManifest, Error> {
        self.state.ensure_writable()?;
        match read_state(&self.root)? {
            FormatState::Supported(manifest) if self.id() == Some(manifest.id) => Ok(manifest),
            FormatState::Supported(_) => Err(Error::Validation(
                "space manifest id changed since open; reopen the space".into(),
            )),
            FormatState::ReadOnly { found, .. } => Err(Error::Format {
                found,
                supported: FORMAT,
            }),
        }
    }
}

/// Exclusive Space write lock; released when dropped.
#[derive(Debug)]
pub struct SpaceWriteLock {
    _file: fs::File,
}

const WRITE_LOCK_FILE: &str = "mrlstr-write.lock";

/// [`Space::lock_writes`] for a repository root that has not been opened yet.
pub(crate) fn lock_root(root: &Path) -> Result<SpaceWriteLock, Error> {
    let git_dir = Repository::open(root)?.path().to_path_buf();
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(git_dir.join(WRITE_LOCK_FILE))?;
    file.lock()?;
    Ok(SpaceWriteLock { _file: file })
}

/// The root of the registered Space with `id`, found from `_space.toml`
/// alone, so a writer can take the lock before [`Space::open`] scans List
/// manifests that a locked writer may be replacing.
///
/// Applies the same Agent Grant check as [`open`]. A `_space.toml` that
/// does not parse may be mid-rewrite, so it is reread under that Space's lock
/// before it counts as an error.
pub(crate) fn locate(
    profile: &crate::profile::Profile,
    id: ulid::Ulid,
    actor: &crate::Actor,
    grant: Option<&crate::Grant>,
) -> Result<PathBuf, Error> {
    require_grant(id, actor, grant)?;
    profile.manifest().validate_paths(&profile.paths().data)?;
    for reference in &profile.manifest().spaces {
        let root = profile.paths().data.join(&reference.path).canonicalize()?;
        let found = if let Ok(found) = manifest_identity(&root) {
            found
        } else {
            let _lock = lock_root(&root)?;
            manifest_identity(&root)?
        };
        if found == Some(id) {
            return Ok(root);
        }
    }
    Err(Error::NotFound)
}

fn manifest_identity(root: &Path) -> Result<Option<ulid::Ulid>, Error> {
    let input = fs::read_to_string(contained(root, &root.join("_space.toml"))?)?;
    Ok(identity(&SpaceManifest::read(&input)?))
}

fn read_state(root: &Path) -> Result<FormatState<SpaceManifest>, Error> {
    let input = fs::read_to_string(contained(root, &root.join("_space.toml"))?)?;
    let state = SpaceManifest::read(&input)?;
    if state.is_read_only() {
        return Ok(state);
    }
    let lists = root.join("lists");
    let entries = match fs::read_dir(contained_optional(root, &lists)?) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(state),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        let entry = entry?;
        let path = contained(root, &entry.path())?;
        if !path.is_dir() {
            continue;
        }
        let manifest = path.join("_list.toml");
        let content = match fs::read_to_string(contained_optional(root, &manifest)?) {
            Ok(content) => content,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        if let FormatState::ReadOnly { found, .. } = ListManifest::read(&content)? {
            return Ok(FormatState::ReadOnly {
                found,
                raw: toml::from_str(&input)?,
            });
        }
    }
    Ok(state)
}

fn contained(root: &Path, path: &Path) -> Result<PathBuf, Error> {
    let resolved = path.canonicalize()?;
    if !resolved.starts_with(root) {
        return Err(Error::Validation("manifest path escapes Space".into()));
    }
    Ok(resolved)
}

fn contained_optional(root: &Path, path: &Path) -> Result<PathBuf, Error> {
    match contained(root, path) {
        Ok(path) => Ok(path),
        Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(path.to_path_buf())
        }
        Err(error) => Err(error),
    }
}

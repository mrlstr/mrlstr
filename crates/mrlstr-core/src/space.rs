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

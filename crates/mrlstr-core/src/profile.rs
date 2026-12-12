//! Profile-prefixed paths; credentials and indexes stay outside space repositories.

use std::path::{Path, PathBuf};

use crate::{Actor, Author, Error, FORMAT, ProfileManifest};

/// An opened Profile; its manifest is outside every Space repository.
#[derive(Debug)]
pub struct Profile {
    manifest: ProfileManifest,
    paths: ProfilePaths,
}

impl Profile {
    /// Validated Profile settings and ordered Space references.
    pub const fn manifest(&self) -> &ProfileManifest {
        &self.manifest
    }

    /// Data and private state locations; opening does not create private state.
    pub const fn paths(&self) -> &ProfilePaths {
        &self.paths
    }

    pub(crate) fn save(&mut self, manifest: ProfileManifest) -> Result<(), Error> {
        manifest.validate_paths(&self.paths.data)?;
        atomic_write(
            &self.paths.data.join("mrlstr.toml"),
            &manifest.to_toml()?,
            true,
        )?;
        self.manifest = manifest;
        Ok(())
    }
}

/// Create a new Profile with explicit human attribution, never overwriting one.
///
/// # Errors
/// Returns [`Error::Validation`] for author settings that cannot form a Git
/// signature or for an existing Profile, and filesystem errors if the
/// manifest cannot be written; otherwise as [`open`].
pub fn create(path: &Path, author: Author) -> Result<Profile, Error> {
    let manifest = ProfileManifest {
        format: FORMAT,
        id: ulid::Ulid::generate(),
        author,
        spaces: vec![],
        templates: vec![],
    };
    Actor::human(&manifest).signature(crate::Clock::System)?;
    let bytes = manifest.to_toml()?;
    std::fs::create_dir_all(path)?;
    let target = path.join("mrlstr.toml");
    if target.try_exists()? {
        return Err(Error::Validation("profile already exists".into()));
    }
    atomic_write(&target, &bytes, false)?;
    open(path, &Actor::human(&manifest))
}

/// Open existing Profile settings; a missing manifest is not implicitly created.
///
/// # Errors
/// Returns [`Error::NotFound`] without a `mrlstr.toml`, [`Error::Validation`]
/// or [`Error::Format`] for an invalid manifest, invalid Space paths, or an
/// unavailable home directory, and filesystem errors otherwise.
pub fn open(path: &Path, _actor: &Actor) -> Result<Profile, Error> {
    let input = std::fs::read_to_string(path.join("mrlstr.toml")).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            Error::NotFound
        } else {
            error.into()
        }
    })?;
    let manifest = ProfileManifest::parse(&input)?;
    manifest.validate_paths(path)?;
    let data = path.canonicalize()?;
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .ok_or_else(|| Error::Validation("home directory is unavailable".into()))?;
    let name = data
        .file_name()
        .ok_or_else(|| Error::Validation("profile directory needs a name".into()))?;
    let state = PathBuf::from(home).join(".mrlstr").join(name);
    Ok(Profile {
        manifest,
        paths: ProfilePaths { data, state },
    })
}

fn atomic_write(path: &Path, value: &str, replace: bool) -> Result<(), Error> {
    use std::io::Write as _;
    let parent = path
        .parent()
        .ok_or_else(|| Error::Validation("profile manifest needs a parent".into()))?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(value.as_bytes())?;
    temporary.as_file().sync_all()?;
    let result = if replace {
        temporary.persist(path)
    } else {
        temporary.persist_noclobber(path)
    };
    result.map_err(|error| Error::Io(error.error))?;
    Ok(())
}

/// Paths belonging to exactly one selected profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfilePaths {
    /// Profile directory containing its manifest and space directories.
    pub data: PathBuf,
    /// Profile-private state directory containing grants and the index.
    pub state: PathBuf,
}

impl ProfilePaths {
    /// Construct default roots beneath a user's home for one profile name.
    ///
    /// # Errors
    /// Rejects empty names, traversal, separators, and non-portable name characters.
    pub fn under_home(home: &Path, profile: &str) -> Result<Self, &'static str> {
        if profile.is_empty()
            || !profile
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        {
            return Err(
                "profile name must contain only ASCII letters, digits, hyphens, or underscores",
            );
        }
        Ok(Self {
            data: home.join("MrLister").join(profile),
            state: home.join(".mrlstr").join(profile),
        })
    }
}

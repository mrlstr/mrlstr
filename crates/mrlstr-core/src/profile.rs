//! Profile-prefixed paths; credentials and indexes stay outside space repositories.

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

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

    /// Move private state under `root/<data basename>` instead of
    /// `~/.mrlstr/<data basename>`, so tests can use a throwaway state root.
    #[doc(hidden)]
    #[cfg(feature = "test-seams")]
    #[must_use]
    pub fn with_state_root(mut self, root: &Path) -> Self {
        if let Some(name) = self.paths.data.file_name() {
            self.paths.state = root.join(name);
        }
        self
    }

    /// Take the Profile-wide exclusive lock that serializes manifest changes.
    ///
    /// Blocks until every other holder, in this or another process, drops its
    /// guard. The lock file `mrlstr.toml.lock` is created if missing and never
    /// removed, because deleting it would let two holders lock different files.
    ///
    /// # Errors
    /// Returns filesystem errors if the lock file cannot be opened or locked.
    pub fn lock(&self) -> Result<ProfileLock, Error> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.paths.data.join(LOCK_FILE))?;
        file.lock()?;
        Ok(ProfileLock {
            data: self.paths.data.clone(),
            _file: file,
        })
    }

    /// Take the Profile lock, giving up after `timeout`.
    ///
    /// Polls [`std::fs::File::try_lock`] until it succeeds or `timeout` has
    /// passed, so a caller that must not block forever (the MCP server's
    /// startup, a UI thread) can fail and report instead. A zero timeout
    /// tries exactly once.
    ///
    /// # Errors
    /// Returns [`Error::Io`] with kind [`std::io::ErrorKind::WouldBlock`]
    /// when another holder still has the lock at the deadline, and
    /// filesystem errors if the lock file cannot be opened or locked.
    pub fn try_lock(&self, timeout: Duration) -> Result<ProfileLock, Error> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.paths.data.join(LOCK_FILE))?;
        let deadline = Instant::now() + timeout;
        loop {
            match file.try_lock() {
                Ok(()) => {
                    return Ok(ProfileLock {
                        data: self.paths.data.clone(),
                        _file: file,
                    });
                }
                Err(std::fs::TryLockError::WouldBlock) => {}
                Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
            }
            // Checked before and after the sleep so no retry runs past the
            // deadline, even when the thread wakes late.
            let now = Instant::now();
            if now >= deadline {
                return Err(held_elsewhere());
            }
            std::thread::sleep(LOCK_POLL.min(deadline - now));
            if Instant::now() >= deadline {
                return Err(held_elsewhere());
            }
        }
    }
    /// Change the manifest under the Profile lock; see [`Self::update_locked`].
    ///
    /// # Errors
    /// As [`Self::lock`] and [`Self::update_locked`].
    pub fn update(
        &mut self,
        change: impl FnOnce(&mut ProfileManifest) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let lock = self.lock()?;
        self.update_locked(&lock, change)
    }

    /// Reread `mrlstr.toml`, apply `change` to it, and persist it atomically.
    ///
    /// Rereading under the lock means a change made through another handle is
    /// kept rather than overwritten by this handle's cached copy. On success
    /// the cached manifest is the one written; on failure it is unchanged.
    ///
    /// # Errors
    /// Returns [`Error::Validation`] for a lock taken on another Profile or an
    /// invalid result, [`Error::NotFound`] without a manifest, any error from
    /// `change`, and parse or filesystem errors.
    pub fn update_locked(
        &mut self,
        lock: &ProfileLock,
        change: impl FnOnce(&mut ProfileManifest) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let mut manifest = self.current(lock)?;
        change(&mut manifest)?;
        manifest.validate_paths(&self.paths.data)?;
        atomic_write(&self.paths.data.join(MANIFEST), &manifest.to_toml()?, true)?;
        self.manifest = manifest;
        Ok(())
    }

    /// The manifest on disk, read while holding the lock.
    pub(crate) fn current(&self, lock: &ProfileLock) -> Result<ProfileManifest, Error> {
        if lock.data != self.paths.data {
            return Err(Error::Validation(
                "profile lock belongs to another Profile".into(),
            ));
        }
        read_manifest(&self.paths.data)
    }
}

/// Exclusive Profile lock; released when dropped. Taken by
/// [`Profile::lock`] (blocking) or [`Profile::try_lock`] (with a timeout).
#[derive(Debug)]
pub struct ProfileLock {
    data: PathBuf,
    _file: std::fs::File,
}

const MANIFEST: &str = "mrlstr.toml";
/// Lock file beside the Profile manifest; never a Space slug.
pub(crate) const LOCK_FILE: &str = "mrlstr.toml.lock";
/// How often [`Profile::try_lock`] retries while waiting.
const LOCK_POLL: Duration = Duration::from_millis(20);

fn held_elsewhere() -> Error {
    Error::Io(std::io::Error::new(
        std::io::ErrorKind::WouldBlock,
        "profile is locked by another holder",
    ))
}

fn read_manifest(path: &Path) -> Result<ProfileManifest, Error> {
    let input = std::fs::read_to_string(path.join(MANIFEST)).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            Error::NotFound
        } else {
            error.into()
        }
    })?;
    ProfileManifest::parse(&input)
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
    let target = path.join(MANIFEST);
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
    let manifest = read_manifest(path)?;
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

pub(crate) fn create_private_dir(path: &Path) -> Result<(), Error> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
        let parent = path
            .parent()
            .ok_or_else(|| Error::Validation("private state needs a parent".into()))?;
        for directory in [parent, path] {
            match std::fs::DirBuilder::new().mode(0o700).create(directory) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(path)?;
    Ok(())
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

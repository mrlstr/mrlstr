//! Profile-prefixed paths; credentials and indexes stay outside space repositories.

use std::path::{Path, PathBuf};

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

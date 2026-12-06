//! SHA-256 space repository initialization through vendored libgit2.

use std::path::Path;

use git2::{ObjectFormat, Repository, RepositoryInitOptions};

/// Initialize a space repository with SHA-256 object IDs and a main branch.
///
/// # Errors
/// Returns a libgit2 error if initialization or local configuration fails.
pub fn init(path: &Path) -> Result<Repository, git2::Error> {
    let mut options = RepositoryInitOptions::new();
    options
        .object_format(ObjectFormat::Sha256)
        .initial_head("main")?;
    let repository = Repository::init_opts(path, &options)?;
    let mut config = repository.config()?;
    config.set_bool("core.autocrlf", false)?;
    #[cfg(windows)]
    config.set_bool("core.longpaths", true)?;
    Ok(repository)
}

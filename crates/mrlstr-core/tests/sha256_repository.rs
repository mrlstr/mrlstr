//! Real libgit2 SHA-256 commit round trip, without system git or user configuration.

use std::{error::Error, fs, path::Path};

use git2::{ObjectFormat, Repository, Signature};

#[test]
fn initialized_space_commits_one_file_with_a_64_character_oid() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let repository = mrlstr_core::repository::init(directory.path())?;
    assert_eq!(repository.object_format(), ObjectFormat::Sha256);
    assert_eq!(
        repository.config()?.get_string("extensions.objectformat")?,
        "sha256"
    );
    fs::write(directory.path().join("item.md"), "# First item\n")?;

    let mut index = repository.index()?;
    index.add_path(Path::new("item.md"))?;
    index.write()?;
    let tree_id = index.write_tree()?;
    let tree = repository.find_tree(tree_id)?;
    let signature = Signature::now("M0 test fixture", "fixture@mrlstr.local")?;
    let oid = repository.commit(
        Some("HEAD"),
        &signature,
        &signature,
        "Add first item",
        &tree,
        &[],
    )?;

    let hex = oid.to_string();
    assert_eq!(hex.len(), 64);
    assert!(hex.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let reopened = Repository::open(directory.path())?;
    let commit = reopened.find_commit(oid)?;
    assert_eq!(commit.tree()?.len(), 1);
    let committed_tree = commit.tree()?;
    let entry = committed_tree
        .get_name("item.md")
        .ok_or("missing committed file")?;
    let blob = reopened.find_blob(entry.id())?;
    assert_eq!(blob.content(), b"# First item\n");
    Ok(())
}

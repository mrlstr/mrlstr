//! Real SHA-256 repositories enforce the forward-format write gate.

use std::{error::Error as StdError, fs};

use mrlstr_core::{
    Error, FORMAT, SpaceManifest,
    format::{FormatState, migrate},
    space,
};

const SPACE: &str = "color = \"blue\"\nconfirm_deletes = true\nformat = 1\nicon = \"home\"\nid = \"01ARZ3NDEKTSV4RRFFQ69G5FAW\"\nname = \"Home\"\n";

#[test]
fn format_policy_opens_future_space_read_only_without_writing() -> Result<(), Box<dyn StdError>> {
    let directory = tempfile::tempdir()?;
    let repository = mrlstr_core::repository::init(directory.path())?;
    fs::write(directory.path().join("_space.toml"), SPACE)?;
    let current = space::Space::open(directory.path())?;
    assert!(!current.is_read_only());
    current.ensure_writable()?;
    assert!(
        repository.head().is_err(),
        "open/gate never creates a Commit"
    );

    let future = SPACE.replace("format = 1", "format = 2\nnew_key = { arbitrary = true }");
    fs::write(directory.path().join("_space.toml"), &future)?;
    let opened = space::Space::open(directory.path())?;
    assert!(opened.is_read_only());
    assert!(matches!(
        opened.state(),
        FormatState::ReadOnly { found: 2, .. }
    ));
    assert!(matches!(
        opened.ensure_writable(),
        Err(Error::Format {
            found: 2,
            supported: 1
        })
    ));
    assert_eq!(
        fs::read_to_string(directory.path().join("_space.toml"))?,
        future
    );
    assert!(repository.head().is_err());
    assert!(matches!(
        current.ensure_writable(),
        Err(Error::Format {
            found: 2,
            supported: 1
        })
    ));
    Ok(())
}

#[test]
fn migration_seam_is_noop_for_one_and_rejects_unknown_formats() -> Result<(), Box<dyn StdError>> {
    assert_eq!(migrate(1)?, FORMAT);
    for found in [0, 2, u32::MAX] {
        assert!(
            matches!(migrate(found), Err(Error::Format { found: actual, supported: 1 }) if actual == found)
        );
    }
    assert!(matches!(
        SpaceManifest::parse(&SPACE.replace("format = 1", "format = 0")),
        Err(Error::Format {
            found: 0,
            supported: 1
        })
    ));
    let future = SpaceManifest::read("format = 9\nfuture = { arbitrary = true }\n")?;
    assert!(matches!(future, FormatState::ReadOnly { found: 9, .. }));
    assert!(mrlstr_core::ProfileManifest::read("format = 2\nfuture = true\n")?.is_read_only());
    assert!(mrlstr_core::ListManifest::read("format = 2\nfuture = true\n")?.is_read_only());
    Ok(())
}

#[test]
fn higher_list_format_also_closes_the_space_write_gate() -> Result<(), Box<dyn StdError>> {
    let directory = tempfile::tempdir()?;
    mrlstr_core::repository::init(directory.path())?;
    fs::write(directory.path().join("_space.toml"), SPACE)?;
    let list = directory.path().join("lists/reading");
    fs::create_dir_all(&list)?;
    fs::write(list.join("_list.toml"), "format = 2\nunknown = true\n")?;
    let opened = space::Space::open(directory.path())?;
    assert!(opened.is_read_only());
    assert!(matches!(
        opened.ensure_writable(),
        Err(Error::Format {
            found: 2,
            supported: 1
        })
    ));
    Ok(())
}

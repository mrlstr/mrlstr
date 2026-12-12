//! Public CRUD acceptance tests against authoritative files and real history.
mod common;

use common::{TestResult, agent};
use mrlstr_core::{Actor, Author, Error, Grant, SpaceInput, profile, space};

#[test]
fn profile_create_open_and_space_creation() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("profile");
    let mut profile = profile::create(
        &path,
        Author {
            name: "Alex".into(),
            email: "alex@laptop".into(),
        },
    )?;
    let actor = Actor::human(profile.manifest());
    assert_eq!(profile::open(&path, &actor)?.manifest(), profile.manifest());
    assert!(matches!(
        profile::open(&dir.path().join("missing"), &actor),
        Err(Error::NotFound)
    ));
    let input = || SpaceInput {
        name: "Home".into(),
        icon: "home".into(),
        color: "blue".into(),
        confirm_deletes: true,
    };
    assert!(matches!(
        space::create(&mut profile, input(), &agent()),
        Err(Error::Permission { .. })
    ));
    let created = space::create(&mut profile, input(), &actor)?;
    let id = created.value.id().ok_or("space id")?;
    assert_eq!(created.commits.len(), 1);
    assert_eq!(space::open(&profile, id, &actor)?.id(), Some(id));
    assert_eq!(space::list(&profile, &actor)?[0].slug, "home");
    Grant::implicit_human(id, actor.identity())?;
    let reopened = profile::open(&path, &actor)?;
    assert_eq!(reopened.manifest().spaces.len(), 1);
    assert!(!path.join(".git").exists());
    assert_eq!(
        std::fs::read_dir(&path)?.count(),
        2,
        "atomic temporary file removed"
    );
    Ok(())
}

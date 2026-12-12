//! Public CRUD acceptance tests against authoritative files and real history.
mod common;

use common::{TestResult, agent};
use mrlstr_core::{Actor, Author, Error, Grant, SpaceInput, profile, space};

#[test]
fn list_crud_and_slug_collisions() -> TestResult {
    use mrlstr_core::{CommitMeta, Kind, ListInput, ListSchema, Op, list};
    let fixture = common::Fixture::initialized()?;
    let actor = common::human();
    let grant = common::human_grant();
    let input = || ListInput {
        name: "Reading".into(),
        kind: Kind::Checklist,
        fields: vec![],
        commit_template: None,
    };
    let first = list::create(&fixture.space, input(), &actor, &grant)?;
    let id = first.value.manifest.id;
    assert_eq!(first.value.slug, "reading");
    assert_eq!(
        list::create(&fixture.space, input(), &actor, &grant)?
            .value
            .slug,
        "reading-2"
    );
    let schema = list::update_schema(
        &fixture.space,
        id,
        ListSchema {
            name: None,
            fields: vec![],
            commit_template: Some("{op} custom".into()),
        },
        &actor,
        &grant,
    )?;
    assert_eq!(
        CommitMeta::read(&fixture.space, &schema.commits[0])?.op,
        Op::UpdateListSchema
    );
    let renamed = list::rename(&fixture.space, id, "Books", &actor, &grant)?;
    assert_eq!(renamed.value.manifest.id, id);
    assert_eq!(renamed.value.slug, "books");
    assert_eq!(list::all(&fixture.space, &actor, &grant)?.len(), 2);
    list::delete(&fixture.space, id, &actor, &grant)?;
    assert!(matches!(
        list::get(&fixture.space, id, &actor, &grant),
        Err(Error::NotFound)
    ));
    assert_eq!(fixture.commit_count()?, 6);
    fixture.assert_clean()
}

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

//! Public CRUD acceptance tests against authoritative files and real history.
mod common;

use common::{TestResult, agent};
use mrlstr_core::{Actor, Author, Error, Grant, SpaceInput, profile, space};

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "the acceptance gate verifies one continuous CRUD journey"
)]
fn crud_space_list_field_item() -> TestResult {
    use mrlstr_core::{
        Field, FieldType, FieldValue, ItemInput, ItemPatch, Kind, ListInput, ListSchema, item, list,
    };
    use std::collections::BTreeMap;
    let fixture = common::Fixture::initialized()?;
    let actor = common::human();
    let grant = common::human_grant();
    let field = Field {
        key: "status".into(),
        name: "Status".into(),
        field_type: FieldType::Text,
        options: None,
        sort: None,
        secret: false,
    };
    let created = list::create(
        &fixture.space,
        ListInput {
            name: "Reading".into(),
            kind: Kind::Checklist,
            fields: vec![field.clone()],
            commit_template: None,
        },
        &actor,
        &grant,
    )?;
    let list_id = created.value.manifest.id;
    let added = item::add_with_clock(
        &fixture.space,
        list_id,
        ["One", "Two", "Three"]
            .map(|title| ItemInput {
                title: title.into(),
                fields: BTreeMap::from([("status".into(), FieldValue::Text("new".into()))]),
                ..ItemInput::default()
            })
            .to_vec(),
        &actor,
        &grant,
        common::FIXED,
    )?;
    assert_eq!(fixture.commit_count()?, 3);
    let ids: Vec<_> = added.value.iter().map(|item| item.id).collect();
    assert_eq!(
        item::all(&fixture.space, list_id, &actor, &grant)?
            .iter()
            .map(|item| item.id)
            .collect::<Vec<_>>(),
        ids
    );
    assert_eq!(added.value[0].created, "2026-11-30T00:53:20Z");
    let update = ItemPatch {
        id: ids[0],
        title: Some("Edited".into()),
        ..ItemPatch::new(ids[0])
    };
    item::update(
        &fixture.space,
        list_id,
        vec![update.clone()],
        &actor,
        &grant,
    )?;
    let before = fixture.head()?;
    assert!(
        matches!(item::update(&fixture.space, list_id, vec![update], &actor, &grant), Err(Error::Validation(message)) if message == "no changes to commit")
    );
    assert_eq!(fixture.head()?, before);
    let incompatible = Field {
        field_type: FieldType::Number,
        ..field.clone()
    };
    assert!(matches!(
        list::update_schema(
            &fixture.space,
            list_id,
            ListSchema {
                name: None,
                fields: vec![incompatible],
                commit_template: None
            },
            &actor,
            &grant
        ),
        Err(Error::Validation(_))
    ));
    assert_eq!(fixture.head()?, before);
    let secret = Field {
        secret: true,
        ..field
    };
    assert!(
        matches!(list::update_schema(&fixture.space, list_id, ListSchema { name: None, fields: vec![secret], commit_template: None }, &actor, &grant), Err(Error::Validation(message)) if message == "cannot mark a field secret until encryption exists")
    );
    let agent_grant = common::agent_grant(mrlstr_core::GrantLevel::Write);
    assert!(matches!(
        item::delete(&fixture.space, list_id, &[ids[2]], &agent(), &agent_grant),
        Err(Error::ConfirmationRequired { .. })
    ));
    item::delete(&fixture.space, list_id, &[ids[2]], &actor, &grant)?;
    let before = fixture.commit_count()?;
    let schema = list::update_schema(
        &fixture.space,
        list_id,
        ListSchema {
            name: None,
            fields: vec![],
            commit_template: None,
        },
        &actor,
        &grant,
    )?;
    assert_eq!(fixture.commit_count()?, before + 1);
    assert_eq!(schema.commits.len(), 1);
    assert!(
        item::all(&fixture.space, list_id, &actor, &grant)?
            .iter()
            .all(|item| item.fields.is_empty())
    );
    let renamed = list::rename(&fixture.space, list_id, "Books", &actor, &grant)?;
    assert_eq!(fixture.commit_count()?, before + 2);
    assert_eq!(renamed.value.manifest.id, list_id);
    for id in &ids[..2] {
        assert!(
            fixture
                .root()
                .join(format!("lists/books/items/{id}.md"))
                .exists()
        );
    }
    assert!(!fixture.root().join("lists/reading").exists());
    let repo = fixture.repo()?;
    let commit = repo.find_commit(renamed.commits[0].to_git()?)?;
    let mut diff = repo.diff_tree_to_tree(
        Some(&commit.parent(0)?.tree()?),
        Some(&commit.tree()?),
        None,
    )?;
    diff.find_similar(Some(git2::DiffFindOptions::new().renames(true)))?;
    assert_eq!(
        diff.deltas()
            .filter(|delta| delta.status() == git2::Delta::Renamed)
            .count(),
        3
    );
    list::delete(&fixture.space, list_id, &actor, &grant)?;
    assert_eq!(fixture.commit_count()?, before + 3);
    fixture.assert_clean()
}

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

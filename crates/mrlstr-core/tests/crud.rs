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
        Field, FieldType, FieldValue, ItemInput, ItemPatch, Kind, ListInput, ListSchema, Op, item,
        list,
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
    let mut walk = repo.revwalk()?;
    walk.push_head()?;
    let ops = walk
        .map(|oid| Ok(mrlstr_core::CommitMeta::from_commit(&repo.find_commit(oid?)?)?.op))
        .collect::<Result<Vec<_>, Error>>()?;
    assert_eq!(
        ops,
        [
            Op::DeleteList,
            Op::RenameList,
            Op::UpdateListSchema,
            Op::DeleteItems,
            Op::UpdateItems,
            Op::AddItems,
            Op::CreateList,
            Op::InitSpace
        ]
    );
    fixture.assert_clean()
}

#[test]
fn reads_require_actor_and_space_bound_grants() -> TestResult {
    use mrlstr_core::{GrantLevel, item, list};
    let fixture = common::Fixture::with_list()?;
    let list_id = mrlstr_core::ListManifest::parse(common::LIST_TOML)?.id;
    let id = common::ITEM_ID.parse()?;
    let reader = Grant::default_rules(common::space_id(), agent().identity(), GrantLevel::Read);
    assert_eq!(list::all(&fixture.space, &agent(), &reader)?.len(), 1);
    assert_eq!(
        item::get(&fixture.space, list_id, id, &agent(), &reader)?.id,
        id
    );
    assert!(matches!(
        list::all(&fixture.space, &common::human(), &reader),
        Err(Error::Permission { .. })
    ));
    let wrong = Grant::default_rules(ulid::Ulid::generate(), agent().identity(), GrantLevel::Read);
    assert!(matches!(
        item::all(&fixture.space, list_id, &agent(), &wrong),
        Err(Error::Permission { .. })
    ));
    assert!(matches!(
        item::delete(&fixture.space, list_id, &[id], &agent(), &reader),
        Err(Error::Permission { .. })
    ));
    fixture.assert_clean()
}

#[test]
fn item_patches_set_unset_sort_and_compatible_schema_types() -> TestResult {
    use mrlstr_core::{
        Field, FieldType, FieldValue, ItemInput, ItemPatch, Kind, ListInput, ListSchema, item, list,
    };
    use std::collections::BTreeMap;
    let fixture = common::Fixture::initialized()?;
    let actor = common::human();
    let grant = common::human_grant();
    let field = Field {
        key: "link".into(),
        name: "Link".into(),
        field_type: FieldType::Text,
        options: None,
        sort: None,
        secret: false,
    };
    let id = list::create(
        &fixture.space,
        ListInput {
            name: "Links".into(),
            kind: Kind::Checklist,
            fields: vec![field.clone()],
            commit_template: None,
        },
        &actor,
        &grant,
    )?
    .value
    .manifest
    .id;
    let items = item::add(
        &fixture.space,
        id,
        vec![
            ItemInput {
                title: "First".into(),
                ..ItemInput::default()
            },
            ItemInput {
                title: "Second".into(),
                ..ItemInput::default()
            },
        ],
        &actor,
        &grant,
    )?
    .value;
    let patch = ItemPatch {
        fields: BTreeMap::from([(
            "link".into(),
            Some(FieldValue::Text("https://example.invalid".into())),
        )]),
        done: Some(true),
        body: Some("Notes\r\n".into()),
        sort: Some("ZV".into()),
        ..ItemPatch::new(items[1].id)
    };
    let result = item::update(&fixture.space, id, vec![patch], &actor, &grant)?;
    assert_eq!(result.commits.len(), 1);
    assert_eq!(result.value[0].body, "Notes\n");
    assert_eq!(
        item::all(&fixture.space, id, &actor, &grant)?[0].id,
        items[1].id
    );
    list::update_schema(
        &fixture.space,
        id,
        ListSchema {
            name: None,
            fields: vec![Field {
                field_type: FieldType::Url,
                ..field
            }],
            commit_template: None,
        },
        &actor,
        &grant,
    )?;
    assert!(matches!(
        item::get(&fixture.space, id, items[1].id, &actor, &grant)?.fields["link"],
        FieldValue::Url(_)
    ));
    item::update(
        &fixture.space,
        id,
        vec![ItemPatch {
            fields: BTreeMap::from([("link".into(), None)]),
            ..ItemPatch::new(items[1].id)
        }],
        &actor,
        &grant,
    )?;
    assert_eq!(
        item::get(&fixture.space, id, items[1].id, &actor, &grant)?
            .fields
            .len(),
        0
    );
    fixture.assert_clean()
}

#[test]
fn invalid_patch_batch_never_publishes_the_valid_patch() -> TestResult {
    use mrlstr_core::{ItemInput, ItemPatch, item};
    let fixture = common::Fixture::with_list()?;
    let actor = common::human();
    let grant = common::human_grant();
    let id = mrlstr_core::ListManifest::parse(common::LIST_TOML)?.id;
    let existing = common::ITEM_ID.parse()?;
    let added = item::add(
        &fixture.space,
        id,
        vec![ItemInput {
            title: "Second".into(),
            ..ItemInput::default()
        }],
        &actor,
        &grant,
    )?
    .value[0]
        .id;
    let before = fixture.head()?;
    assert!(matches!(
        item::update(
            &fixture.space,
            id,
            vec![
                ItemPatch {
                    title: Some("Ambiguous".into()),
                    ..ItemPatch::new(existing)
                },
                ItemPatch::new(existing)
            ],
            &actor,
            &grant
        ),
        Err(Error::Validation(_))
    ));
    assert!(matches!(
        item::update(
            &fixture.space,
            id,
            vec![
                ItemPatch {
                    title: Some("Changed".into()),
                    ..ItemPatch::new(existing)
                },
                ItemPatch {
                    title: Some(String::new()),
                    ..ItemPatch::new(added)
                }
            ],
            &actor,
            &grant
        ),
        Err(Error::Validation(_))
    ));
    assert_eq!(fixture.head()?, before);
    assert_eq!(
        item::get(&fixture.space, id, existing, &actor, &grant)?.title,
        "First"
    );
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
    assert_eq!(
        CommitMeta::read(&fixture.space, &renamed.commits[0])?.subject,
        "rename_list: 1 list in Books"
    );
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
    let original = std::fs::read(path.join("mrlstr.toml"))?;
    assert!(
        profile::create(
            &path,
            Author {
                name: "Other".into(),
                email: "other@host".into()
            }
        )
        .is_err()
    );
    assert_eq!(std::fs::read(path.join("mrlstr.toml"))?, original);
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

#[test]
fn failed_profile_registration_reports_the_published_orphan_space() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut profile = profile::create(
        dir.path(),
        Author {
            name: "Alex".into(),
            email: "alex@laptop".into(),
        },
    )?;
    let actor = Actor::human(profile.manifest());
    std::fs::remove_file(dir.path().join("mrlstr.toml"))?;
    std::fs::create_dir(dir.path().join("mrlstr.toml"))?;
    let result = space::create(
        &mut profile,
        SpaceInput {
            name: "Orphan".into(),
            icon: String::new(),
            color: String::new(),
            confirm_deletes: true,
        },
        &actor,
    );
    let Err(Error::Published { oid, .. }) = result else {
        return Err(format!("expected Published, got {result:?}").into());
    };
    assert_eq!(profile.manifest().spaces.len(), 0);
    let repo = git2::Repository::open(dir.path().join("orphan"))?;
    assert_eq!(
        repo.head()?.peel_to_commit()?.id().to_string(),
        oid.as_str()
    );
    assert_eq!(
        std::fs::read_dir(dir.path())?.count(),
        2,
        "failed atomic save cleans temporary file"
    );
    Ok(())
}

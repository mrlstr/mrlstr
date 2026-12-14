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
            completable: false,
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
                completable: false,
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
        matches!(list::update_schema(&fixture.space, list_id, ListSchema { completable: false, name: None, fields: vec![secret], commit_template: None }, &actor, &grant), Err(Error::Validation(message)) if message == "cannot change Field secrecy until encryption exists")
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
            completable: false,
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
fn completable_schema_narrowing_requires_no_done_values() -> TestResult {
    use mrlstr_core::{ItemInput, ItemPatch, Kind, ListInput, ListSchema, item, list};
    let fixture = common::Fixture::initialized()?;
    let actor = common::human();
    let grant = common::human_grant();
    let created = list::create(
        &fixture.space,
        ListInput {
            name: "Completable".into(),
            kind: Kind::Table,
            completable: true,
            fields: vec![],
            commit_template: None,
        },
        &actor,
        &grant,
    )?;
    let id = created.value.manifest.id;
    let flip = |completable| {
        list::update_schema(
            &fixture.space,
            id,
            ListSchema {
                name: None,
                completable,
                fields: vec![],
                commit_template: None,
            },
            &actor,
            &grant,
        )
    };
    flip(false)?;
    flip(true)?;
    let added = item::add(
        &fixture.space,
        id,
        vec![
            ItemInput {
                title: "Not applicable".into(),
                ..ItemInput::default()
            },
            ItemInput {
                title: "Incomplete".into(),
                done: Some(false),
                ..ItemInput::default()
            },
        ],
        &actor,
        &grant,
    )?;
    let item_id = added.value[1].id;
    for done in [false, true] {
        if done {
            item::update(
                &fixture.space,
                id,
                vec![ItemPatch {
                    done: Some(Some(true)),
                    ..ItemPatch::new(item_id)
                }],
                &actor,
                &grant,
            )?;
        }
        let before = fixture.head()?;
        assert!(
            matches!(flip(false), Err(Error::Validation(message)) if message == "done is allowed only for Checklist Lists until opt-in is specified")
        );
        assert_eq!(fixture.head()?, before);
        assert_eq!(
            item::get(&fixture.space, id, item_id, &actor, &grant)?.done,
            Some(done)
        );
        fixture.assert_clean()?;
    }
    item::update(
        &fixture.space,
        id,
        vec![ItemPatch {
            done: Some(None),
            ..ItemPatch::new(item_id)
        }],
        &actor,
        &grant,
    )?;
    flip(false)?;
    assert!(
        !list::get(&fixture.space, id, &actor, &grant)?
            .manifest
            .is_completable()
    );
    assert!(
        item::all(&fixture.space, id, &actor, &grant)?
            .iter()
            .all(|item| item.done.is_none())
    );
    fixture.assert_clean()
}

#[test]
fn checklist_schema_can_clear_explicit_completion_with_done_values() -> TestResult {
    use mrlstr_core::{ItemPatch, ListSchema, item, list};
    let fixture = common::Fixture::with_list()?;
    let actor = common::human();
    let grant = common::human_grant();
    let manifest = mrlstr_core::ListManifest::parse(common::LIST_TOML)?;
    item::update(
        &fixture.space,
        manifest.id,
        vec![ItemPatch {
            done: Some(Some(false)),
            ..ItemPatch::new(common::ITEM_ID.parse()?)
        }],
        &actor,
        &grant,
    )?;
    let items = item::all(&fixture.space, manifest.id, &actor, &grant)?;
    assert!(items.iter().any(|item| item.done.is_some()));
    for completable in [true, false] {
        let updated = list::update_schema(
            &fixture.space,
            manifest.id,
            ListSchema {
                name: None,
                completable,
                fields: manifest.fields.clone(),
                commit_template: None,
            },
            &actor,
            &grant,
        )?;
        assert_eq!(updated.value.manifest.completable, completable);
        assert!(updated.value.manifest.is_completable());
        assert_eq!(
            item::all(&fixture.space, manifest.id, &actor, &grant)?,
            items
        );
    }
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
            completable: false,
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
        done: Some(Some(true)),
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
            completable: false,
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
        completable: false,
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
            completable: false,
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
    assert_eq!(space::open(&profile, id, &actor, None)?.id(), Some(id));
    assert_eq!(space::list(&profile, &actor, &[])?[0].slug, "home");
    Grant::implicit_human(id, actor.identity())?;
    let reopened = profile::open(&path, &actor)?;
    assert_eq!(reopened.manifest().spaces.len(), 1);
    assert!(!path.join(".git").exists());
    let mut names = std::fs::read_dir(&path)?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<std::io::Result<Vec<_>>>()?;
    names.sort();
    assert_eq!(
        names,
        ["home", "mrlstr.toml", "mrlstr.toml.lock"],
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
    // A registered Space path that became a link out of the Profile after it
    // was opened: the reread manifest can no longer be saved.
    let outside = tempfile::tempdir()?;
    let manifest = dir.path().join("mrlstr.toml");
    let link = "\n[[spaces]]\nname = \"Link\"\npath = \"link\"\nslug = \"link\"\n";
    std::fs::write(&manifest, std::fs::read_to_string(&manifest)? + link)?;
    common::link_dir(outside.path(), &dir.path().join("link"))?;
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
    let saved = mrlstr_core::ProfileManifest::parse(&std::fs::read_to_string(&manifest)?)?;
    assert_eq!(saved.spaces.len(), 1, "the reference is not added");
    assert_eq!(
        std::fs::read_dir(dir.path())?.count(),
        4,
        "manifest, lock, link, and orphan only"
    );
    Ok(())
}

const PRIVATE_LIST: &str =
    "format = 1\nid = \"01ARZ3NDEKTSV4RRFFQ69G5FB0\"\nkind = \"checklist\"\nname = \"Private\"\n";
const PRIVATE_ITEM: &str = "01ARZ3NDEKTSV4RRFFQ69G5FB1";

/// Fixture with `lists/reading` (one Item) and `lists/private` (one Item).
fn two_lists() -> TestResult<common::Fixture> {
    let fixture = common::Fixture::with_list()?;
    let item = String::from_utf8(common::item("Hidden"))?.replace(common::ITEM_ID, PRIVATE_ITEM);
    fixture.writer().commit(
        &common::human(),
        &common::human_grant(),
        &common::request(
            mrlstr_core::Op::CreateList,
            vec![
                common::write("lists/private/_list.toml", PRIVATE_LIST),
                common::write(&format!("lists/private/items/{PRIVATE_ITEM}.md"), item),
            ],
        ),
    )?;
    Ok(fixture)
}

fn agent_rules(rules: Vec<mrlstr_core::PathRule>) -> TestResult<Grant> {
    Ok(Grant::new(
        common::space_id(),
        agent().identity(),
        mrlstr_core::GrantLevel::Read,
        rules,
        false,
    )?)
}

#[test]
fn reads_apply_grant_path_rules() -> TestResult {
    use mrlstr_core::{PathRule, RuleLevel, item, list};
    let fixture = two_lists()?;
    let reading = mrlstr_core::ListManifest::parse(common::LIST_TOML)?.id;
    let private = mrlstr_core::ListManifest::parse(PRIVATE_LIST)?.id;
    let hidden: ulid::Ulid = PRIVATE_ITEM.parse()?;
    let grant = agent_rules(vec![
        PathRule::new("lists/**", RuleLevel::Read),
        PathRule::new("lists/private/**", RuleLevel::None),
    ])?;
    let slugs: Vec<_> = list::all(&fixture.space, &agent(), &grant)?
        .into_iter()
        .map(|list| list.slug)
        .collect();
    assert_eq!(slugs, ["reading"]);
    assert!(matches!(
        list::get(&fixture.space, private, &agent(), &grant),
        Err(Error::Permission { path, level: RuleLevel::None }) if path == "lists/private/_list.toml"
    ));
    assert_eq!(item::all(&fixture.space, private, &agent(), &grant)?, []);
    assert!(matches!(
        item::get(&fixture.space, private, hidden, &agent(), &grant),
        Err(Error::Permission { path, level: RuleLevel::None })
            if path == format!("lists/private/items/{PRIVATE_ITEM}.md")
    ));
    assert_eq!(
        item::all(&fixture.space, reading, &agent(), &grant)?.len(),
        1
    );

    let items_only = agent_rules(vec![
        PathRule::new("lists/**", RuleLevel::Read),
        PathRule::new("lists/reading/_list.toml", RuleLevel::None),
    ])?;
    assert!(matches!(
        list::get(&fixture.space, reading, &agent(), &items_only),
        Err(Error::Permission { path, .. }) if path == "lists/reading/_list.toml"
    ));
    let slugs: Vec<_> = list::all(&fixture.space, &agent(), &items_only)?
        .into_iter()
        .map(|list| list.slug)
        .collect();
    assert_eq!(slugs, ["private"]);
    assert_eq!(
        item::all(&fixture.space, reading, &agent(), &items_only)?.len(),
        1
    );
    let id = common::ITEM_ID.parse()?;
    assert_eq!(
        item::get(&fixture.space, reading, id, &agent(), &items_only)?.id,
        id
    );

    let human = common::human_grant();
    assert_eq!(
        list::all(&fixture.space, &common::human(), &human)?.len(),
        2
    );
    assert_eq!(
        item::get(&fixture.space, private, hidden, &common::human(), &human)?.id,
        hidden
    );
    fixture.assert_clean()
}

#[test]
fn agent_space_discovery_requires_a_bound_grant() -> TestResult {
    use mrlstr_core::{GrantLevel, RuleLevel};
    let dir = tempfile::tempdir()?;
    let mut profile = profile::create(
        dir.path(),
        Author {
            name: "Alex".into(),
            email: "alex@laptop".into(),
        },
    )?;
    let human = Actor::human(profile.manifest());
    let input = |name: &str| SpaceInput {
        name: name.into(),
        icon: String::new(),
        color: String::new(),
        confirm_deletes: true,
    };
    let a = space::create(&mut profile, input("A"), &human)?
        .value
        .id()
        .ok_or("id")?;
    let b = space::create(&mut profile, input("B"), &human)?
        .value
        .id()
        .ok_or("id")?;
    let granted = Grant::default_rules(a, agent().identity(), GrantLevel::Read);
    let other_actor = Grant::default_rules(
        b,
        mrlstr_core::ActorId::new(mrlstr_core::ActorKind::Agent, ulid::Ulid::generate()),
        GrantLevel::Read,
    );
    let ids: Vec<_> = space::list(&profile, &agent(), &[granted.clone(), other_actor.clone()])?
        .into_iter()
        .map(|summary| summary.id)
        .collect();
    assert_eq!(ids, [a]);
    assert_eq!(space::list(&profile, &human, &[])?.len(), 2);
    assert_eq!(
        space::open(&profile, a, &agent(), Some(&granted))?.id(),
        Some(a)
    );
    let denied = |result: Result<mrlstr_core::Space, Error>| matches!(result, Err(Error::Permission { path, level: RuleLevel::None }) if path.is_empty());
    assert!(denied(space::open(&profile, b, &agent(), Some(&granted))));
    assert!(denied(space::open(
        &profile,
        b,
        &agent(),
        Some(&other_actor)
    )));
    assert!(denied(space::open(&profile, a, &agent(), None)));
    assert!(denied(space::open(
        &profile,
        ulid::Ulid::generate(),
        &agent(),
        None
    )));
    assert_eq!(space::open(&profile, b, &human, None)?.id(), Some(b));
    Ok(())
}

#[test]
fn sort_patches_must_be_base62_fractional_keys() -> TestResult {
    use mrlstr_core::{ItemPatch, item};
    let fixture = common::Fixture::with_list()?;
    let list_id = mrlstr_core::ListManifest::parse(common::LIST_TOML)?.id;
    let id = common::ITEM_ID.parse()?;
    let before = fixture.head()?;
    let result = item::update(
        &fixture.space,
        list_id,
        vec![ItemPatch {
            sort: Some("a-".into()),
            ..ItemPatch::new(id)
        }],
        &common::human(),
        &common::human_grant(),
    );
    assert!(
        matches!(result, Err(Error::Validation(ref message)) if message == "sort must be a base-62 fractional key"),
        "{result:?}"
    );
    assert_eq!(fixture.head()?, before);
    fixture.assert_clean()
}

#[test]
fn add_skips_hand_edited_non_base62_sort_keys() -> TestResult {
    use mrlstr_core::{ItemInput, item};
    let fixture = common::Fixture::with_list()?;
    let list_id = mrlstr_core::ListManifest::parse(common::LIST_TOML)?.id;
    let hand_edited = "01ARZ3NDEKTSV4RRFFQ69G5FB2";
    let bytes = String::from_utf8(common::item("Edited"))?
        .replace(common::ITEM_ID, hand_edited)
        .replace("sort: \"a0\"", "sort: \"zz~\"");
    fixture.writer().commit(
        &common::human(),
        &common::human_grant(),
        &common::request(
            mrlstr_core::Op::AddItems,
            vec![common::write(
                &format!("lists/reading/items/{hand_edited}.md"),
                bytes,
            )],
        ),
    )?;
    let input = || {
        vec![ItemInput {
            title: "Next".into(),
            ..ItemInput::default()
        }]
    };
    let actor = common::human();
    let grant = common::human_grant();
    let added = item::add(&fixture.space, list_id, input(), &actor, &grant)?;
    assert_eq!(
        added.value[0].sort, "a1",
        "appends after the greatest valid key"
    );

    // With no valid key left, ordering starts fresh instead of failing.
    let ids: Vec<_> = item::all(&fixture.space, list_id, &actor, &grant)?
        .into_iter()
        .map(|item| item.id)
        .filter(|id| id.to_string() != hand_edited)
        .collect();
    item::delete(&fixture.space, list_id, &ids, &actor, &grant)?;
    let added = item::add(&fixture.space, list_id, input(), &actor, &grant)?;
    assert_eq!(added.value[0].sort, "a0");
    fixture.assert_clean()
}

#[test]
fn space_slugs_avoid_unregistered_directories() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut profile = profile::create(
        dir.path(),
        Author {
            name: "Alex".into(),
            email: "alex@laptop".into(),
        },
    )?;
    let actor = Actor::human(profile.manifest());
    std::fs::create_dir(dir.path().join("reading"))?;
    std::fs::create_dir(dir.path().join("READING-2"))?;
    let created = space::create(
        &mut profile,
        SpaceInput {
            name: "Reading".into(),
            icon: String::new(),
            color: String::new(),
            confirm_deletes: true,
        },
        &actor,
    )?;
    assert_eq!(profile.manifest().spaces[0].slug, "reading-3");
    assert!(created.value.root().ends_with("reading-3"));
    Ok(())
}

#[test]
fn done_patches_set_and_clear_completion() -> TestResult {
    use mrlstr_core::{ItemPatch, item};
    let fixture = common::Fixture::with_list()?;
    let list_id = mrlstr_core::ListManifest::parse(common::LIST_TOML)?.id;
    let id = common::ITEM_ID.parse()?;
    let actor = common::human();
    let grant = common::human_grant();
    let patch = |done| ItemPatch {
        done: Some(done),
        ..ItemPatch::new(id)
    };
    item::update(
        &fixture.space,
        list_id,
        vec![patch(Some(true))],
        &actor,
        &grant,
    )?;
    assert_eq!(
        item::get(&fixture.space, list_id, id, &actor, &grant)?.done,
        Some(true)
    );
    item::update(&fixture.space, list_id, vec![patch(None)], &actor, &grant)?;
    assert_eq!(
        item::get(&fixture.space, list_id, id, &actor, &grant)?.done,
        None
    );
    fixture.assert_clean()
}

fn author() -> Author {
    Author {
        name: "Alex".into(),
        email: "alex@laptop".into(),
    }
}

fn space_input(name: &str) -> SpaceInput {
    SpaceInput {
        name: name.into(),
        icon: String::new(),
        color: String::new(),
        confirm_deletes: true,
    }
}

fn registered_slugs(path: &std::path::Path, actor: &Actor) -> TestResult<Vec<String>> {
    Ok(profile::open(path, actor)?
        .manifest()
        .spaces
        .iter()
        .map(|space| space.slug.clone())
        .collect())
}

#[test]
fn concurrent_space_creation_keeps_both_references() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut first = profile::create(dir.path(), author())?;
    let actor = Actor::human(first.manifest());
    let mut second = profile::open(dir.path(), &actor)?;
    space::create(&mut first, space_input("Home"), &actor)?;
    space::create(&mut second, space_input("Work"), &actor)?;
    assert_eq!(registered_slugs(dir.path(), &actor)?, ["home", "work"]);
    assert_eq!(
        second.manifest().spaces.len(),
        2,
        "the handle caches the manifest it wrote"
    );
    Ok(())
}

#[test]
fn parallel_space_creation_assigns_distinct_slugs() -> TestResult {
    let dir = tempfile::tempdir()?;
    let profile = profile::create(dir.path(), author())?;
    let actor = Actor::human(profile.manifest());
    let results: Vec<Result<String, String>> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    let mut handle =
                        profile::open(dir.path(), &actor).map_err(|error| error.to_string())?;
                    space::create(&mut handle, space_input("Same"), &actor)
                        .map_err(|error| error.to_string())?;
                    Ok::<_, String>(String::new())
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| {
                handle
                    .join()
                    .map_err(|_| "thread panicked".to_owned())
                    .and_then(|result| result)
            })
            .collect()
    });
    for result in results {
        result?;
    }
    let mut slugs = registered_slugs(dir.path(), &actor)?;
    slugs.sort();
    assert_eq!(slugs, ["same", "same-2", "same-3", "same-4"]);
    Ok(())
}

#[test]
fn field_secrecy_flips_require_no_existing_values() -> TestResult {
    use mrlstr_core::{
        Field, FieldType, FieldValue, ItemInput, ItemPatch, Kind, ListInput, ListSchema, Op, item,
        list,
    };
    use std::collections::BTreeMap;
    let fixture = common::Fixture::initialized()?;
    let actor = common::human();
    let grant = common::human_grant();
    let field = |secret| Field {
        key: "note".into(),
        name: "Note".into(),
        field_type: FieldType::Text,
        options: None,
        sort: None,
        secret,
    };
    let list_id = list::create(
        &fixture.space,
        ListInput {
            completable: false,
            name: "Notes".into(),
            kind: Kind::Checklist,
            fields: vec![field(false)],
            commit_template: None,
        },
        &actor,
        &grant,
    )?
    .value
    .manifest
    .id;
    let plain = item::add(
        &fixture.space,
        list_id,
        vec![ItemInput {
            title: "Lookalike".into(),
            fields: BTreeMap::from([("note".into(), FieldValue::Text("age:hello".into()))]),
            ..ItemInput::default()
        }],
        &actor,
        &grant,
    )?
    .value[0]
        .id;
    let flip = |secret| {
        list::update_schema(
            &fixture.space,
            list_id,
            ListSchema {
                completable: false,
                name: None,
                fields: vec![field(secret)],
                commit_template: None,
            },
            &actor,
            &grant,
        )
    };
    let rejected = |result: Result<mrlstr_core::WriteResult<mrlstr_core::List>, Error>| matches!(result, Err(Error::Validation(ref message)) if message == "cannot change Field secrecy until encryption exists");

    let before = fixture.head()?;
    assert!(rejected(flip(true)), "nonsecret to secret with a value");
    assert_eq!(fixture.head()?, before);
    item::update(
        &fixture.space,
        list_id,
        vec![ItemPatch {
            fields: BTreeMap::from([("note".into(), None)]),
            ..ItemPatch::new(plain)
        }],
        &actor,
        &grant,
    )?;
    flip(true)?;

    let envelope_item = "01ARZ3NDEKTSV4RRFFQ69G5FC0";
    fixture.writer().commit(
        &actor,
        &grant,
        &common::request(
            Op::AddItems,
            vec![common::write(
                &format!("lists/notes/items/{envelope_item}.md"),
                format!(
                    "---\ncreated: \"2026-12-11T09:00:00Z\"\nid: \"{envelope_item}\"\nnote: \"age:cipher\"\nsort: \"a5\"\ntitle: \"Secret\"\n---\n"
                ),
            )],
        ),
    )?;
    let envelope_item = envelope_item.parse()?;
    let before = fixture.head()?;
    assert!(rejected(flip(false)), "secret to nonsecret with a value");
    assert_eq!(fixture.head()?, before);
    assert_eq!(
        item::get(&fixture.space, list_id, envelope_item, &actor, &grant)?.fields["note"],
        FieldValue::SecretEnvelope("age:cipher".into())
    );
    item::delete(&fixture.space, list_id, &[envelope_item], &actor, &grant)?;
    flip(false)?;
    fixture.assert_clean()
}

#[test]
fn discovery_lists_read_only_spaces() -> TestResult {
    use mrlstr_core::GrantLevel;
    let dir = tempfile::tempdir()?;
    let mut profile = profile::create(dir.path(), author())?;
    let human = Actor::human(profile.manifest());
    let mut ids = vec![];
    for name in ["A", "B", "C", "D"] {
        ids.push(
            space::create(&mut profile, space_input(name), &human)?
                .value
                .id()
                .ok_or("id")?,
        );
    }
    let manifest = dir.path().join("b").join("_space.toml");
    let future = std::fs::read_to_string(&manifest)?.replace("format = 1", "format = 2");
    std::fs::write(&manifest, future)?;
    let later = dir.path().join("c").join("lists").join("later");
    std::fs::create_dir_all(&later)?;
    std::fs::write(later.join("_list.toml"), "format = 2\n")?;
    std::fs::write(dir.path().join("d").join("_space.toml"), "not toml = [")?;

    let listed: Vec<_> = space::list(&profile, &human, &[])?
        .into_iter()
        .map(|summary| (summary.id, summary.slug, summary.read_only))
        .collect();
    assert_eq!(
        listed,
        [
            (ids[0], "a".to_owned(), false),
            (ids[1], "b".to_owned(), true),
            (ids[2], "c".to_owned(), true),
        ],
        "a Space without a readable id is skipped"
    );
    let granted = Grant::default_rules(ids[1], agent().identity(), GrantLevel::Read);
    let listed: Vec<_> = space::list(&profile, &agent(), &[granted])?
        .into_iter()
        .map(|summary| (summary.id, summary.read_only))
        .collect();
    assert_eq!(listed, [(ids[1], true)]);
    Ok(())
}

/// A damaged Space earlier in the Profile does not stop a later one from
/// opening, and an unknown id still ends in `NotFound`, not the damage.
#[test]
fn open_skips_damaged_spaces() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut profile = profile::create(dir.path(), author())?;
    let human = Actor::human(profile.manifest());
    let mut ids = vec![];
    for name in ["A", "B"] {
        ids.push(
            space::create(&mut profile, space_input(name), &human)?
                .value
                .id()
                .ok_or("id")?,
        );
    }
    std::fs::remove_dir_all(dir.path().join("a"))?;
    assert_eq!(
        space::open(&profile, ids[1], &human, None)?.id(),
        Some(ids[1])
    );
    assert!(matches!(
        space::open(&profile, ulid::Ulid::generate(), &human, None),
        Err(Error::Io(_))
    ));
    Ok(())
}

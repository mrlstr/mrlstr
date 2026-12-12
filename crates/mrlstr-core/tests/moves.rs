//! Moves preserve identity and report per-repository publication.
mod common;
use common::TestResult;
use mrlstr_core::{
    Actor, Author, Error, Grant, ItemInput, Kind, ListInput, ListRef, Space, SpaceInput, item,
    list, profile, space,
};

fn head(space: &Space) -> TestResult<String> {
    Ok(git2::Repository::open(space.root())?
        .head()?
        .peel_to_commit()?
        .id()
        .to_string())
}

fn count(space: &Space) -> TestResult<usize> {
    let repo = git2::Repository::open(space.root())?;
    let mut walk = repo.revwalk()?;
    walk.push_head()?;
    Ok(walk.count())
}

struct MoveFixture {
    _dir: tempfile::TempDir,
    profile: profile::Profile,
    actor: Actor,
    source: Space,
    target: Space,
    grants: [Grant; 2],
    from: ListRef,
    to: ListRef,
    id: ulid::Ulid,
}

impl MoveFixture {
    fn new() -> TestResult<Self> {
        let dir = tempfile::tempdir()?;
        let mut profile = profile::create(
            dir.path(),
            Author {
                name: "Alex".into(),
                email: "alex@laptop".into(),
            },
        )?;
        let actor = Actor::human(profile.manifest());
        let input = |name: &str| SpaceInput {
            name: name.into(),
            icon: String::new(),
            color: String::new(),
            confirm_deletes: true,
        };
        let source = space::create(&mut profile, input("Source"), &actor)?.value;
        let target = space::create(&mut profile, input("Target"), &actor)?.value;
        let source_id = source.id().ok_or("source id")?;
        let target_id = target.id().ok_or("target id")?;
        let grants = [
            Grant::implicit_human(source_id, actor.identity())?,
            Grant::implicit_human(target_id, actor.identity())?,
        ];
        let field = mrlstr_core::Field {
            key: "note".into(),
            name: "Note".into(),
            field_type: mrlstr_core::FieldType::Text,
            options: None,
            sort: None,
            secret: false,
        };
        let input = |name: &str| ListInput {
            completable: false,
            name: name.into(),
            kind: Kind::Checklist,
            fields: vec![field.clone()],
            commit_template: None,
        };
        let first = list::create(&source, input("First"), &actor, &grants[0])?
            .value
            .manifest
            .id;
        let second = list::create(&target, input("Second"), &actor, &grants[1])?
            .value
            .manifest
            .id;
        let id = item::add(
            &source,
            first,
            vec![ItemInput {
                title: "Keep".into(),
                fields: std::collections::BTreeMap::from([(
                    "note".into(),
                    mrlstr_core::FieldValue::Text("value".into()),
                )]),
                ..ItemInput::default()
            }],
            &actor,
            &grants[0],
        )?
        .value[0]
            .id;
        Ok(Self {
            _dir: dir,
            profile,
            actor,
            source,
            target,
            grants,
            from: ListRef {
                space_id: source_id,
                list_id: first,
            },
            to: ListRef {
                space_id: target_id,
                list_id: second,
            },
            id,
        })
    }

    fn run(&self, actor: &Actor, grants: &[Grant]) -> Result<mrlstr_core::MoveResult, Error> {
        item::move_to(&self.profile, self.from, self.to, &[self.id], actor, grants)
    }
}

#[test]
fn move_preflights_dirty_and_future_formats_on_both_sides() -> TestResult {
    let fixture = MoveFixture::new()?;
    let source_head = head(&fixture.source)?;
    let target_head = head(&fixture.target)?;
    for space in [&fixture.source, &fixture.target] {
        let manifest = space.root().join("_space.toml");
        let original = std::fs::read_to_string(&manifest)?;
        std::fs::write(&manifest, format!("{original}# external\n"))?;
        assert!(matches!(
            fixture.run(&fixture.actor, &fixture.grants),
            Err(Error::DirtyWorktree)
        ));
        std::fs::write(&manifest, original.replace("format = 1", "format = 9"))?;
        assert!(matches!(
            fixture.run(&fixture.actor, &fixture.grants),
            Err(Error::Format { found: 9, .. })
        ));
        std::fs::write(&manifest, &original)?;
        assert_eq!(head(&fixture.source)?, source_head);
        assert_eq!(head(&fixture.target)?, target_head);
    }
    Ok(())
}

#[test]
fn move_preflights_both_grants_and_source_deletion_confirmation() -> TestResult {
    use mrlstr_core::GrantLevel;
    let fixture = MoveFixture::new()?;
    let actor = common::agent();
    let source = fixture.from.space_id;
    let target = fixture.to.space_id;
    let grant = |id, level| Grant::default_rules(id, actor.identity(), level);
    let source_head = head(&fixture.source)?;
    let target_head = head(&fixture.target)?;
    for grants in [
        [
            grant(source, GrantLevel::Read),
            grant(target, GrantLevel::Write),
        ],
        [
            grant(source, GrantLevel::Write),
            grant(target, GrantLevel::Read),
        ],
    ] {
        assert!(matches!(
            fixture.run(&actor, &grants),
            Err(Error::Permission { .. })
        ));
    }
    let grants = [
        grant(source, GrantLevel::Write),
        grant(target, GrantLevel::Write),
    ];
    assert!(matches!(
        fixture.run(&actor, &grants),
        Err(Error::ConfirmationRequired { .. })
    ));
    assert_eq!(head(&fixture.source)?, source_head);
    assert_eq!(head(&fixture.target)?, target_head);
    Ok(())
}

#[test]
fn move_rejects_fields_absent_from_destination_schema() -> TestResult {
    let fixture = MoveFixture::new()?;
    list::update_schema(
        &fixture.target,
        fixture.to.list_id,
        mrlstr_core::ListSchema {
            completable: false,
            name: None,
            fields: vec![],
            commit_template: None,
        },
        &fixture.actor,
        &fixture.grants[1],
    )?;
    let before = head(&fixture.target)?;
    assert!(matches!(
        fixture.run(&fixture.actor, &fixture.grants),
        Err(Error::Validation(_))
    ));
    assert_eq!(head(&fixture.target)?, before);
    assert_eq!(
        item::get(
            &fixture.source,
            fixture.from.list_id,
            fixture.id,
            &fixture.actor,
            &fixture.grants[0]
        )?
        .fields
        .len(),
        1
    );
    Ok(())
}

#[test]
fn second_commit_failure_reports_partial_copy_without_rollback() -> TestResult {
    let fixture = MoveFixture::new()?;
    let before = head(&fixture.source)?;
    let lock = fixture.source.root().join(".git/refs/heads/main.lock");
    std::fs::write(&lock, "")?;
    let result = fixture.run(&fixture.actor, &fixture.grants)?;
    std::fs::remove_file(lock)?;
    assert!(result.partial);
    assert!(result.copied.is_some());
    assert!(result.deleted.is_none());
    assert!(matches!(
        result.failure.as_deref(),
        Some(Error::Repository(_))
    ));
    assert_eq!(head(&fixture.source)?, before);
    assert_eq!(
        result.copied.ok_or("copy")?.as_str(),
        head(&fixture.target)?
    );
    assert_eq!(
        item::get(
            &fixture.source,
            fixture.from.list_id,
            fixture.id,
            &fixture.actor,
            &fixture.grants[0]
        )?
        .id,
        fixture.id
    );
    assert_eq!(
        item::get(
            &fixture.target,
            fixture.to.list_id,
            fixture.id,
            &fixture.actor,
            &fixture.grants[1]
        )?
        .id,
        fixture.id
    );
    assert!(matches!(
        fixture.run(&fixture.actor, &fixture.grants),
        Err(Error::Conflict { .. })
    ));
    Ok(())
}

#[test]
fn postpublication_index_failures_preserve_both_live_oids() -> TestResult {
    for fail_copy in [true, false] {
        let fixture = MoveFixture::new()?;
        let side = if fail_copy {
            &fixture.target
        } else {
            &fixture.source
        };
        let lock = side.root().join(".git/index.lock");
        std::fs::write(&lock, "")?;
        let result = fixture.run(&fixture.actor, &fixture.grants)?;
        std::fs::remove_file(lock)?;
        assert!(result.partial);
        assert!(matches!(
            result.failure.as_deref(),
            Some(Error::Published { .. })
        ));
        assert_eq!(
            result.copied.ok_or("copy")?.as_str(),
            head(&fixture.target)?
        );
        if fail_copy {
            assert!(result.deleted.is_none());
            assert!(
                fixture
                    .source
                    .root()
                    .join(format!("lists/first/items/{}.md", fixture.id))
                    .exists()
            );
        } else {
            assert_eq!(
                result.deleted.ok_or("delete")?.as_str(),
                head(&fixture.source)?
            );
        }
    }
    Ok(())
}

#[test]
fn moves_preserve_ulids_and_share_one_batch() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut profile = profile::create(
        dir.path(),
        Author {
            name: "Alex".into(),
            email: "alex@laptop".into(),
        },
    )?;
    let actor = Actor::human(profile.manifest());
    let input = |name: &str| SpaceInput {
        name: name.into(),
        icon: String::new(),
        color: String::new(),
        confirm_deletes: false,
    };
    let a = space::create(&mut profile, input("A"), &actor)?.value;
    let b = space::create(&mut profile, input("B"), &actor)?.value;
    let a_id = a.id().ok_or("space id")?;
    let b_id = b.id().ok_or("space id")?;
    let grants = [
        Grant::implicit_human(a_id, actor.identity())?,
        Grant::implicit_human(b_id, actor.identity())?,
    ];
    let input = |name: &str| ListInput {
        completable: false,
        name: name.into(),
        kind: Kind::Checklist,
        fields: vec![],
        commit_template: None,
    };
    let first = list::create(&a, input("First"), &actor, &grants[0])?
        .value
        .manifest
        .id;
    let second = list::create(&a, input("Second"), &actor, &grants[0])?
        .value
        .manifest
        .id;
    let third = list::create(&b, input("Third"), &actor, &grants[1])?
        .value
        .manifest
        .id;
    let id = item::add(
        &a,
        first,
        vec![ItemInput {
            title: "Keep identity".into(),
            ..ItemInput::default()
        }],
        &actor,
        &grants[0],
    )?
    .value[0]
        .id;
    let from = ListRef {
        space_id: a_id,
        list_id: first,
    };
    let middle = ListRef {
        space_id: a_id,
        list_id: second,
    };
    let to = ListRef {
        space_id: b_id,
        list_id: third,
    };
    let before = count(&a)?;
    let same = item::move_to(&profile, from, middle, &[id], &actor, &grants)?;
    assert_eq!(count(&a)?, before + 1);
    assert!(!same.partial);
    assert_eq!(same.copied, same.deleted, "one Commit in one Space");
    let cross = item::move_to(&profile, middle, to, &[id], &actor, &grants)?;
    assert_eq!(count(&a)?, before + 2);
    assert_eq!(count(&b)?, 3);
    assert!(!cross.partial);
    let copied = cross.copied.ok_or("copy")?;
    let deleted = cross.deleted.ok_or("delete")?;
    assert_eq!(
        mrlstr_core::CommitMeta::read(&a, &deleted)?.batch,
        cross.batch
    );
    assert_eq!(
        mrlstr_core::CommitMeta::read(&b, &copied)?.batch,
        cross.batch
    );
    assert_eq!(item::get(&b, third, id, &actor, &grants[1])?.id, id);
    assert_eq!(item::all(&a, second, &actor, &grants[0])?.len(), 0);
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one fixture covers every secrecy and Space boundary of a move"
)]
fn moves_keep_secret_values_inside_their_space_and_secrecy() -> TestResult {
    use mrlstr_core::{CommitRequest, Field, FieldType, FieldValue, FileChange, Op, Writer};
    let dir = tempfile::tempdir()?;
    let mut profile = profile::create(
        dir.path(),
        Author {
            name: "Alex".into(),
            email: "alex@laptop".into(),
        },
    )?;
    let actor = Actor::human(profile.manifest());
    let input = |name: &str| SpaceInput {
        name: name.into(),
        icon: String::new(),
        color: String::new(),
        confirm_deletes: true,
    };
    let a = space::create(&mut profile, input("A"), &actor)?.value;
    let b = space::create(&mut profile, input("B"), &actor)?.value;
    let a_id = a.id().ok_or("space id")?;
    let b_id = b.id().ok_or("space id")?;
    let grants = [
        Grant::implicit_human(a_id, actor.identity())?,
        Grant::implicit_human(b_id, actor.identity())?,
    ];
    let make = |space: &Space, grant: &Grant, name: &str, secret: bool| {
        list::create(
            space,
            ListInput {
                completable: false,
                name: name.into(),
                kind: Kind::Checklist,
                fields: vec![Field {
                    key: "note".into(),
                    name: "Note".into(),
                    field_type: FieldType::Text,
                    options: None,
                    sort: None,
                    secret,
                }],
                commit_template: None,
            },
            &actor,
            grant,
        )
        .map(|created| created.value.manifest.id)
    };
    let a_plain = make(&a, &grants[0], "Plain", false)?;
    let a_vault = make(&a, &grants[0], "Vault", true)?;
    let a_vault2 = make(&a, &grants[0], "Vault 2", true)?;
    let b_plain = make(&b, &grants[1], "Plain", false)?;
    let b_vault = make(&b, &grants[1], "Vault", true)?;
    let lookalike = item::add(
        &a,
        a_plain,
        vec![ItemInput {
            title: "Lookalike".into(),
            fields: std::collections::BTreeMap::from([(
                "note".into(),
                FieldValue::Text("age:hello".into()),
            )]),
            ..ItemInput::default()
        }],
        &actor,
        &grants[0],
    )?
    .value[0]
        .id;
    let empty = item::add(
        &a,
        a_vault,
        vec![ItemInput {
            title: "Empty".into(),
            ..ItemInput::default()
        }],
        &actor,
        &grants[0],
    )?
    .value[0]
        .id;
    let secret: ulid::Ulid = "01ARZ3NDEKTSV4RRFFQ69G5FC1".parse()?;
    Writer::new(&a).commit(
        &actor,
        &grants[0],
        &CommitRequest::new(
            Op::AddItems,
            "add_items: secret fixture",
            vec![FileChange::Write {
                path: format!("lists/vault/items/{secret}.md"),
                bytes: format!(
                    "---\ncreated: \"2026-12-11T09:00:00Z\"\nid: \"{secret}\"\nnote: \"age:cipher\"\nsort: \"a5\"\ntitle: \"Secret\"\n---\n"
                )
                .into_bytes(),
            }],
        ),
    )?;
    let at = |space_id, list_id| ListRef { space_id, list_id };
    let across = "cannot move secret values across Spaces until re-encryption exists";
    let boundary = "cannot move a value between secret and non-secret Fields";
    for (id, from, to, message) in [
        (secret, at(a_id, a_vault), at(b_id, b_vault), across),
        (secret, at(a_id, a_vault), at(b_id, b_plain), across),
        (secret, at(a_id, a_vault), at(a_id, a_plain), boundary),
        (lookalike, at(a_id, a_plain), at(a_id, a_vault), boundary),
        (lookalike, at(a_id, a_plain), at(b_id, b_vault), boundary),
    ] {
        let heads = (head(&a)?, head(&b)?);
        let result = item::move_to(&profile, from, to, &[id], &actor, &grants);
        assert!(
            matches!(&result, Err(Error::Validation(found)) if found == message),
            "{result:?}"
        );
        assert_eq!((head(&a)?, head(&b)?), heads, "no Commit in either Space");
    }

    let same = item::move_to(
        &profile,
        at(a_id, a_vault),
        at(a_id, a_vault2),
        &[secret],
        &actor,
        &grants,
    )?;
    assert!(!same.partial);
    assert_eq!(
        item::get(&a, a_vault2, secret, &actor, &grants[0])?.fields["note"],
        FieldValue::SecretEnvelope("age:cipher".into()),
        "a same-Space move between secret Fields keeps the envelope"
    );
    let absent = item::move_to(
        &profile,
        at(a_id, a_vault),
        at(b_id, b_plain),
        &[empty],
        &actor,
        &grants,
    )?;
    assert!(!absent.partial, "an absent value crosses any boundary");
    assert_eq!(item::get(&b, b_plain, empty, &actor, &grants[1])?.id, empty);
    Ok(())
}

//! ADR 0004 pathspec rules evaluated against the actual tree diff.

mod common;

use common::{
    Fixture, LIST_TOML, SPACE_TOML, TestResult, agent, agent_grant, human, human_grant, item,
    item_path, request, space_id, write,
};
use mrlstr_core::{
    ChangeKind, Error, FileChange, Grant, GrantLevel, Op, PathChange, PathRule, RuleLevel,
};
use ulid::Ulid;

/// The default Agent rules followed by `extra`.
fn agent_grant_with(level: GrantLevel, extra: &[(&str, RuleLevel)]) -> Result<Grant, Error> {
    let mut rules = PathRule::defaults(level);
    rules.extend(
        extra
            .iter()
            .map(|(pattern, level)| PathRule::new(*pattern, *level)),
    );
    Grant::new(space_id(), agent().identity(), level, rules, false)
}

fn denied(result: Result<impl std::fmt::Debug, Error>, path: &str, level: RuleLevel) {
    match result {
        Err(Error::Permission {
            path: denied,
            level: found,
        }) => {
            assert_eq!(denied, path);
            assert_eq!(found, level);
        }
        other => panic!("expected Permission on {path}, got {other:?}"),
    }
}

/// A denied write leaves HEAD, the index, and the worktree unchanged.
fn assert_untouched(fixture: &Fixture, head: &str, count: usize) -> TestResult {
    assert_eq!(fixture.head()?, head);
    assert_eq!(fixture.commit_count()?, count);
    fixture.assert_clean()
}

#[test]
fn pathspec_actual_tree_diff() -> TestResult {
    let fixture = Fixture::with_list()?;
    let head = fixture.head()?;
    let write_grant = agent_grant(GrantLevel::Write);

    denied(
        fixture.writer().commit(
            &agent(),
            &write_grant,
            &request(
                Op::UpdateListSchema,
                vec![write(
                    "lists/reading/_list.toml",
                    LIST_TOML.replace("Reading", "Books"),
                )],
            ),
        ),
        "lists/reading/_list.toml",
        RuleLevel::Propose,
    );
    assert_untouched(&fixture, &head, 2)?;

    denied(
        fixture.writer().commit(
            &agent(),
            &write_grant,
            &request(
                Op::MigrateFormat,
                vec![write("_space.toml", SPACE_TOML.replace("Home", "Away"))],
            ),
        ),
        "_space.toml",
        RuleLevel::None,
    );
    assert_untouched(&fixture, &head, 2)?;

    for level in [GrantLevel::Read, GrantLevel::Propose] {
        let expected = RuleLevel::from(level);
        denied(
            fixture.writer().commit(
                &agent(),
                &agent_grant(level),
                &request(
                    Op::UpdateItems,
                    vec![write(&item_path("reading"), item("Edited"))],
                ),
            ),
            &item_path("reading"),
            expected,
        );
        assert_untouched(&fixture, &head, 2)?;
    }

    // context/** follows the Grant level: Read observes, never writes.
    denied(
        fixture.writer().commit(
            &agent(),
            &agent_grant(GrantLevel::Read),
            &request(Op::ContextSet, vec![write("context/notes.md", "shared\n")]),
        ),
        "context/notes.md",
        RuleLevel::Read,
    );
    assert_untouched(&fixture, &head, 2)?;
    let result = fixture.writer().commit(
        &agent(),
        &write_grant,
        &request(Op::ContextSet, vec![write("context/notes.md", "shared\n")]),
    )?;
    assert_eq!(
        result.value,
        vec![PathChange {
            path: "context/notes.md".into(),
            kind: ChangeKind::Added
        }]
    );

    let result = fixture.writer().commit(
        &agent(),
        &write_grant,
        &request(
            Op::UpdateItems,
            vec![write(&item_path("reading"), item("Edited"))],
        ),
    )?;
    assert_eq!(result.value[0].kind, ChangeKind::Modified);

    let new_item = format!(
        "lists/reading/items/{}.md",
        Ulid::from_string("01ARZ3NDEKTSV4RRFFQ69G5FAZ")?
    );
    fixture.writer().commit(
        &agent(),
        &write_grant,
        &request(Op::AddItems, vec![write(&new_item, item("Second"))]),
    )?;
    fixture.assert_clean()?;

    implicit_human_grant_allows_every_managed_path()?;
    rename_checks_both_old_and_new_paths()?;
    deletion_is_checked()?;
    grant_for_another_space_is_denied()
}

/// The human's implicit Grant writes every managed path, manifests included.
fn implicit_human_grant_allows_every_managed_path() -> TestResult {
    let fixture = Fixture::with_list()?;
    let grant = human_grant();
    assert_eq!(grant.actor(), human().identity());
    assert_eq!(grant.level_for("_space.toml")?, RuleLevel::Write);
    assert_eq!(
        grant.level_for("lists/reading/_list.toml")?,
        RuleLevel::Write
    );
    fixture.writer().commit(
        &human(),
        &grant,
        &request(
            Op::MigrateFormat,
            vec![
                write("_space.toml", SPACE_TOML.replace("Home", "Away")),
                write(
                    "lists/reading/_list.toml",
                    LIST_TOML.replace("Reading", "Books"),
                ),
            ],
        ),
    )?;
    fixture.assert_clean()
}

/// A rename is checked on both its old and new path.
fn rename_checks_both_old_and_new_paths() -> TestResult {
    let fixture = Fixture::with_list()?;
    let human_grant = human_grant();
    fixture.writer().commit(
        &human(),
        &human_grant,
        &request(
            Op::CreateList,
            vec![write(
                "lists/archive/_list.toml",
                LIST_TOML.replace("Reading", "Archive"),
            )],
        ),
    )?;
    let head = fixture.head()?;
    let rename = || {
        request(
            Op::MoveItems,
            vec![FileChange::Rename {
                from: item_path("reading"),
                to: item_path("archive"),
                bytes: item("First"),
            }],
        )
    };
    let source_locked =
        agent_grant_with(GrantLevel::Write, &[("lists/reading/**", RuleLevel::Read)])?;
    denied(
        fixture.writer().commit(&agent(), &source_locked, &rename()),
        &item_path("reading"),
        RuleLevel::Read,
    );
    assert_untouched(&fixture, &head, 3)?;

    let target_locked =
        agent_grant_with(GrantLevel::Write, &[("lists/archive/", RuleLevel::Propose)])?;
    denied(
        fixture.writer().commit(&agent(), &target_locked, &rename()),
        &item_path("archive"),
        RuleLevel::Propose,
    );
    assert_untouched(&fixture, &head, 3)?;

    let result = fixture
        .writer()
        .commit(&agent(), &agent_grant(GrantLevel::Write), &rename())?;
    assert_eq!(
        result.value,
        vec![PathChange {
            path: item_path("archive"),
            kind: ChangeKind::Renamed {
                from: item_path("reading")
            }
        }]
    );
    fixture.assert_clean()
}

/// A deletion is checked on the removed path.
fn deletion_is_checked() -> TestResult {
    let fixture = Fixture::with_list()?;
    let head = fixture.head()?;
    let delete = request(
        Op::DeleteList,
        vec![FileChange::Delete {
            path: "lists/reading/_list.toml".into(),
        }],
    );
    denied(
        fixture
            .writer()
            .commit(&agent(), &agent_grant(GrantLevel::Write), &delete),
        "lists/reading/_list.toml",
        RuleLevel::Propose,
    );
    assert_untouched(&fixture, &head, 2)
}

const ARCHIVE_ID: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAZ";

fn archive_toml() -> String {
    LIST_TOML
        .replace("Reading", "Archive")
        .replace("01ARZ3NDEKTSV4RRFFQ69G5FAX", ARCHIVE_ID)
}

/// A Write Agent adds an `lists/archive/_list.toml` and returns the fixture.
fn with_archive() -> TestResult<Fixture> {
    let fixture = Fixture::with_list()?;
    let result = fixture.writer().commit(
        &agent(),
        &agent_grant(GrantLevel::Write),
        &request(
            Op::CreateList,
            vec![write("lists/archive/_list.toml", archive_toml())],
        ),
    )?;
    assert_eq!(
        result.value,
        vec![PathChange {
            path: "lists/archive/_list.toml".into(),
            kind: ChangeKind::Added
        }]
    );
    Ok(fixture)
}

/// A Write Agent may add a List manifest (ADR 0004 exception); `level_for`
/// still reports Propose for disclosure.
#[test]
fn write_grant_adds_list_manifest() -> TestResult {
    let fixture = with_archive()?;
    let grant = agent_grant(GrantLevel::Write);
    assert_eq!(
        grant.level_for("lists/archive/_list.toml")?,
        RuleLevel::Propose
    );
    assert_eq!(
        grant.level_for("lists/never/_list.toml")?,
        RuleLevel::Propose
    );
    fixture.assert_clean()
}

/// Modifying, deleting, or renaming an existing manifest stays Propose.
#[test]
fn write_grant_cannot_modify_list_manifest() -> TestResult {
    let fixture = with_archive()?;
    let grant = agent_grant(GrantLevel::Write);
    let fresh = archive_toml();
    let head = fixture.head()?;
    // Modified stays Propose.
    denied(
        fixture.writer().commit(
            &agent(),
            &grant,
            &request(
                Op::UpdateListSchema,
                vec![write(
                    "lists/archive/_list.toml",
                    fresh.replace("Archive", "Box"),
                )],
            ),
        ),
        "lists/archive/_list.toml",
        RuleLevel::Propose,
    );
    assert_untouched(&fixture, &head, 3)?;

    // Renamed stays Propose on both paths.
    denied(
        fixture.writer().commit(
            &agent(),
            &grant,
            &request(
                Op::UpdateListSchema,
                vec![FileChange::Rename {
                    from: "lists/archive/_list.toml".into(),
                    to: "lists/box/_list.toml".into(),
                    bytes: fresh.clone().into_bytes(),
                }],
            ),
        ),
        "lists/archive/_list.toml",
        RuleLevel::Propose,
    );
    assert_untouched(&fixture, &head, 3)?;

    // Deleted stays Propose.
    denied(
        fixture.writer().commit(
            &agent(),
            &grant,
            &request(
                Op::DeleteList,
                vec![FileChange::Delete {
                    path: "lists/archive/_list.toml".into(),
                }],
            ),
        ),
        "lists/archive/_list.toml",
        RuleLevel::Propose,
    );
    assert_untouched(&fixture, &head, 3)?;
    fixture.assert_clean()
}

/// Adding a manifest whose ULID exists in HEAD, or one that does not decode,
/// gets no exception; neither does a path an explicit rule denies.
#[test]
fn write_grant_cannot_add_duplicate_list_ulid() -> TestResult {
    let fixture = with_archive()?;
    let grant = agent_grant(GrantLevel::Write);
    let fresh = archive_toml();
    let head = fixture.head()?;
    // Added under a new slug with the ULID of a List already in HEAD stays
    // Propose: a Write Agent cannot shadow an existing List.
    denied(
        fixture.writer().commit(
            &agent(),
            &grant,
            &request(
                Op::CreateList,
                vec![write(
                    "lists/reading-2/_list.toml",
                    LIST_TOML.replace("Reading", "Reading 2"),
                )],
            ),
        ),
        "lists/reading-2/_list.toml",
        RuleLevel::Propose,
    );
    assert_untouched(&fixture, &head, 3)?;

    // Two fresh manifests with one ULID in the same Commit: the second is
    // refused, so one Commit cannot publish a Space that no longer opens.
    let twin = fresh.replace(ARCHIVE_ID, "01ARZ3NDEKTSV4RRFFQ69G5FB2");
    denied(
        fixture.writer().commit(
            &agent(),
            &grant,
            &request(
                Op::CreateList,
                vec![
                    write("lists/twin-a/_list.toml", twin.clone()),
                    write("lists/twin-b/_list.toml", twin.replace("Archive", "Twin")),
                ],
            ),
        ),
        "lists/twin-b/_list.toml",
        RuleLevel::Propose,
    );
    assert_untouched(&fixture, &head, 3)?;

    // A manifest that only carries an id, without the rest of a supported
    // List manifest, is not fresh either.
    denied(
        fixture.writer().commit(
            &agent(),
            &grant,
            &request(
                Op::CreateList,
                vec![write(
                    "lists/bare/_list.toml",
                    "id = \"01ARZ3NDEKTSV4RRFFQ69G5FB3\"\n",
                )],
            ),
        ),
        "lists/bare/_list.toml",
        RuleLevel::Propose,
    );
    assert_untouched(&fixture, &head, 3)?;

    // A manifest that does not decode gets no exception either.
    denied(
        fixture.writer().commit(
            &agent(),
            &grant,
            &request(
                Op::CreateList,
                vec![write("lists/broken/_list.toml", "not = [toml")],
            ),
        ),
        "lists/broken/_list.toml",
        RuleLevel::Propose,
    );
    assert_untouched(&fixture, &head, 3)?;

    // An explicit narrower deny is never lifted by the exception.
    let locked = agent_grant_with(GrantLevel::Write, &[("lists/locked/", RuleLevel::Read)])?;
    denied(
        fixture.writer().commit(
            &agent(),
            &locked,
            &request(
                Op::CreateList,
                vec![write(
                    "lists/locked/_list.toml",
                    fresh
                        .replace("Archive", "Locked")
                        .replace(ARCHIVE_ID, "01ARZ3NDEKTSV4RRFFQ69G5FB1"),
                )],
            ),
        ),
        "lists/locked/_list.toml",
        RuleLevel::Read,
    );
    assert_untouched(&fixture, &head, 3)?;
    fixture.assert_clean()
}
#[test]
fn unchanged_bytes_produce_no_delta_and_are_not_checked() -> TestResult {
    let fixture = Fixture::with_list()?;
    let head = fixture.head()?;
    let grant = agent_grant(GrantLevel::Write);
    let result = fixture.writer().commit(
        &agent(),
        &grant,
        &request(
            Op::UpdateItems,
            vec![
                write("lists/reading/_list.toml", LIST_TOML),
                write(&item_path("reading"), item("Edited")),
            ],
        ),
    )?;
    assert_eq!(
        result.value,
        vec![PathChange {
            path: item_path("reading"),
            kind: ChangeKind::Modified
        }],
        "the identical manifest is neither allowed nor denied"
    );
    let head_after = fixture.head()?;
    assert_ne!(head_after, head);
    let only_unchanged = fixture.writer().commit(
        &agent(),
        &grant,
        &request(
            Op::UpdateListSchema,
            vec![write("lists/reading/_list.toml", LIST_TOML)],
        ),
    );
    assert!(
        matches!(only_unchanged, Err(Error::Validation(message)) if message == "no changes to commit")
    );
    assert_untouched(&fixture, &head_after, 3)
}

/// A Grant scoped to another Space is denied with an empty path.
fn grant_for_another_space_is_denied() -> TestResult {
    let fixture = Fixture::with_list()?;
    let head = fixture.head()?;
    let other = Grant::implicit_human(
        Ulid::from_string("01ARZ3NDEKTSV4RRFFQ69G5FB0")?,
        human().identity(),
    )?;
    let result = fixture.writer().commit(
        &human(),
        &other,
        &request(Op::ContextSet, vec![write("context/notes.md", "x\n")]),
    );
    denied(result, "", RuleLevel::None);
    assert_untouched(&fixture, &head, 2)
}

#[test]
fn rules_are_gitignore_style_and_last_match_wins() -> TestResult {
    let grant = agent_grant(GrantLevel::Write);
    assert_eq!(
        grant.level_for("lists/reading/items/x.md")?,
        RuleLevel::Write
    );
    assert_eq!(
        grant.level_for("lists/reading/_list.toml")?,
        RuleLevel::Propose
    );
    assert_eq!(grant.level_for("_list.toml")?, RuleLevel::Propose);
    assert_eq!(grant.level_for("_space.toml")?, RuleLevel::None);
    assert_eq!(grant.level_for("context/notes.md")?, RuleLevel::Write);
    assert_eq!(
        grant.level_for("notes.txt")?,
        RuleLevel::None,
        "unmatched is None"
    );
    assert_eq!(grant.level_for("other/lists/x.md")?, RuleLevel::None);

    let custom = agent_grant_with(
        GrantLevel::Read,
        &[
            ("lists/reading/items/*.md", RuleLevel::Write),
            ("/context/private.md", RuleLevel::None),
        ],
    )?;
    assert_eq!(
        custom.level_for("lists/reading/items/x.md")?,
        RuleLevel::Write
    );
    assert_eq!(
        custom.level_for("lists/reading/items/sub/x.md")?,
        RuleLevel::Read,
        "* stays in one directory"
    );
    assert_eq!(custom.level_for("lists/other/items/x.md")?, RuleLevel::Read);
    assert_eq!(custom.level_for("context/private.md")?, RuleLevel::None);
    assert_eq!(
        custom.level_for("context/public.md")?,
        RuleLevel::Read,
        "context/** follows the Grant level"
    );

    let reordered = agent_grant_with(GrantLevel::Write, &[("lists/**", RuleLevel::Write)])?;
    assert_eq!(
        reordered.level_for("lists/reading/_list.toml")?,
        RuleLevel::Write,
        "last match wins"
    );

    for pattern in [
        "!lists/**",
        "",
        "/",
        "lists/[a",
        "lists/[ab]/**",
        "lists/{a,b}/**",
        "lists/}",
        " lists/**",
        "\tlists/**",
    ] {
        assert!(
            matches!(
                agent_grant_with(GrantLevel::Write, &[(pattern, RuleLevel::Write)]),
                Err(Error::Validation(_))
            ),
            "{pattern:?}"
        );
    }
    assert!(!grant.reveal());
    Ok(())
}

#[test]
fn check_requires_write_on_every_path() -> TestResult {
    let grant = agent_grant(GrantLevel::Write);
    let ok = [PathChange {
        path: "context/a.md".into(),
        kind: ChangeKind::Deleted,
    }];
    grant.check(&ok)?;
    let mixed = [
        PathChange {
            path: "context/a.md".into(),
            kind: ChangeKind::Added,
        },
        PathChange {
            path: "lists/a/items/x.md".into(),
            kind: ChangeKind::Renamed {
                from: "_space.toml".into(),
            },
        },
    ];
    denied(grant.check(&mixed), "_space.toml", RuleLevel::None);
    Ok(())
}
#[test]
fn agents_cannot_hold_the_implicit_human_grant() -> TestResult {
    let fixture = Fixture::with_list()?;
    let head = fixture.head()?;
    assert!(matches!(
        Grant::implicit_human(space_id(), agent().identity()),
        Err(Error::Permission { .. })
    ));
    // An Agent presenting the human's Grant is denied before anything else.
    denied(
        fixture.writer().commit(
            &agent(),
            &human_grant(),
            &request(
                Op::MigrateFormat,
                vec![write("_space.toml", SPACE_TOML.replace("Home", "Away"))],
            ),
        ),
        "",
        RuleLevel::None,
    );
    assert_untouched(&fixture, &head, 2)
}

#[test]
fn grant_for_another_actor_is_denied() -> TestResult {
    let fixture = Fixture::with_list()?;
    let head = fixture.head()?;
    let other_agent: mrlstr_core::ActorId = "agent:01ARZ3NDEKTSV4RRFFQ69G5FB1".parse()?;
    let foreign = Grant::default_rules(space_id(), other_agent, GrantLevel::Write);
    denied(
        fixture.writer().commit(
            &agent(),
            &foreign,
            &request(Op::ContextSet, vec![write("context/notes.md", "x\n")]),
        ),
        "",
        RuleLevel::None,
    );
    denied(
        fixture.writer().commit(
            &human(),
            &agent_grant(GrantLevel::Write),
            &request(Op::ContextSet, vec![write("context/notes.md", "x\n")]),
        ),
        "",
        RuleLevel::None,
    );
    assert_untouched(&fixture, &head, 2)
}

#[test]
fn directory_rules_cover_everything_below() -> TestResult {
    let fixture = Fixture::with_list()?;
    let head = fixture.head()?;
    let target = item_path("reading");
    for (pattern, expected) in [
        ("/lists/reading", RuleLevel::None),
        ("reading", RuleLevel::None),
        ("lists/reading/", RuleLevel::None),
        ("items", RuleLevel::None),
        ("lists/reading/items", RuleLevel::Read),
    ] {
        let grant = agent_grant_with(GrantLevel::Write, &[(pattern, expected)])?;
        assert_eq!(grant.level_for(&target)?, expected, "{pattern}");
        denied(
            fixture.writer().commit(
                &agent(),
                &grant,
                &request(Op::UpdateItems, vec![write(&target, item("Edited"))]),
            ),
            &target,
            expected,
        );
        assert_untouched(&fixture, &head, 2)?;
    }
    let secret = agent_grant_with(GrantLevel::Write, &[("lists/secret*", RuleLevel::None)])?;
    assert_eq!(
        secret.level_for(&format!("lists/secret-a/items/{}.md", common::ITEM_ID))?,
        RuleLevel::None
    );
    assert_eq!(secret.level_for(&target)?, RuleLevel::Write);
    let file_only = agent_grant_with(GrantLevel::Write, &[("reading/", RuleLevel::None)])?;
    assert_eq!(file_only.level_for(&target)?, RuleLevel::None);
    assert_eq!(
        file_only.level_for("context/reading.md")?,
        RuleLevel::Write,
        "a trailing slash matches directories only"
    );
    Ok(())
}

fn object_count(fixture: &Fixture) -> TestResult<usize> {
    let repo = fixture.repo()?;
    let odb = repo.odb()?;
    let mut count = 0;
    odb.foreach(|_| {
        count += 1;
        true
    })?;
    Ok(count)
}

#[test]
fn denied_requests_write_no_objects() -> TestResult {
    let fixture = Fixture::with_list()?;
    let head = fixture.head()?;
    let before = object_count(&fixture)?;
    denied(
        fixture.writer().commit(
            &agent(),
            &agent_grant_with(GrantLevel::Read, &[("context/**", RuleLevel::Write)])?,
            &request(
                Op::UpdateItems,
                vec![
                    write("context/notes.md", "fine on its own\n"),
                    write(&item_path("reading"), item("Edited")),
                ],
            ),
        ),
        &item_path("reading"),
        RuleLevel::Read,
    );
    assert_eq!(
        object_count(&fixture)?,
        before,
        "no blob or tree was written"
    );
    let oversized = fixture.writer().commit(
        &agent(),
        &agent_grant(GrantLevel::Write),
        &request(
            Op::ContextSet,
            vec![write(
                "context/big.md",
                vec![b'x'; mrlstr_core::commit::MAX_CHANGE_BYTES + 1],
            )],
        ),
    );
    assert!(
        matches!(oversized, Err(Error::Validation(_))),
        "{oversized:?}"
    );
    let chunk = vec![b'x'; mrlstr_core::commit::MAX_CHANGE_BYTES];
    let too_many = (0..17)
        .map(|index| write(&format!("context/part-{index}.md"), chunk.clone()))
        .collect();
    let total = fixture.writer().commit(
        &agent(),
        &agent_grant(GrantLevel::Write),
        &request(Op::ContextSet, too_many),
    );
    assert!(matches!(total, Err(Error::Validation(_))), "{total:?}");
    assert_eq!(object_count(&fixture)?, before);
    assert_untouched(&fixture, &head, 2)
}

fn delete_item() -> mrlstr_core::CommitRequest {
    request(
        Op::DeleteItems,
        vec![FileChange::Delete {
            path: item_path("reading"),
        }],
    )
}

#[test]
fn agent_deletions_require_confirmation() -> TestResult {
    let fixture = Fixture::with_list()?;
    let head = fixture.head()?;
    let before = object_count(&fixture)?;
    let grant = agent_grant(GrantLevel::Write);
    let result = fixture.writer().commit(&agent(), &grant, &delete_item());
    match result {
        Err(Error::ConfirmationRequired { paths }) => {
            assert_eq!(paths, vec![item_path("reading")]);
        }
        other => return Err(format!("expected ConfirmationRequired, got {other:?}").into()),
    }
    assert_eq!(object_count(&fixture)?, before, "no object was written");
    assert_untouched(&fixture, &head, 2)?;
    assert!(fixture.root().join(item_path("reading")).exists());

    // A Context Entry deletion counts too.
    fixture.writer().commit(
        &agent(),
        &grant,
        &request(Op::ContextSet, vec![write("context/notes.md", "x\n")]),
    )?;
    let head = fixture.head()?;
    let context = fixture.writer().commit(
        &agent(),
        &grant,
        &request(
            Op::ContextDelete,
            vec![FileChange::Delete {
                path: "context/notes.md".into(),
            }],
        ),
    );
    assert!(
        matches!(&context, Err(Error::ConfirmationRequired { paths }) if paths == &["context/notes.md"]),
        "{context:?}"
    );
    assert_untouched(&fixture, &head, 3)?;

    let confirmed = fixture.writer().commit(
        &agent(),
        &grant,
        &delete_item().with_deletes_confirmed(true),
    )?;
    assert_eq!(confirmed.value[0].kind, ChangeKind::Deleted);
    assert!(!fixture.root().join(item_path("reading")).exists());
    fixture.assert_clean()
}

#[test]
fn human_deletions_need_no_confirmation() -> TestResult {
    let fixture = Fixture::with_list()?;
    fixture
        .writer()
        .commit(&human(), &human_grant(), &delete_item())?;
    assert!(!fixture.root().join(item_path("reading")).exists());
    fixture.assert_clean()
}

#[test]
fn agent_deletions_without_confirm_deletes_succeed() -> TestResult {
    let fixture = Fixture::with_list()?;
    fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(
            Op::MigrateFormat,
            vec![write(
                "_space.toml",
                SPACE_TOML.replace("confirm_deletes = true", "confirm_deletes = false"),
            )],
        ),
    )?;
    fixture
        .writer()
        .commit(&agent(), &agent_grant(GrantLevel::Write), &delete_item())?;
    assert!(!fixture.root().join(item_path("reading")).exists());
    fixture.assert_clean()
}

#[test]
fn agent_renames_are_not_deletions() -> TestResult {
    let fixture = Fixture::with_list()?;
    fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(
            Op::CreateList,
            vec![write(
                "lists/archive/_list.toml",
                LIST_TOML.replace("Reading", "Archive"),
            )],
        ),
    )?;
    let result = fixture.writer().commit(
        &agent(),
        &agent_grant(GrantLevel::Write),
        &request(
            Op::MoveItems,
            vec![FileChange::Rename {
                from: item_path("reading"),
                to: item_path("archive"),
                bytes: item("First"),
            }],
        ),
    )?;
    assert!(matches!(result.value[0].kind, ChangeKind::Renamed { .. }));
    fixture.assert_clean()
}

/// S0: the pathspec guard refuses `_space.toml` and any traversal, for every
/// Grant level, by both the rule table and the Writer, leaving HEAD untouched.
#[test]
fn pathspec_refuses_space_manifest_and_traversal() -> TestResult {
    let fixture = Fixture::with_list()?;
    let head = fixture.head()?;

    for level in [GrantLevel::Read, GrantLevel::Propose, GrantLevel::Write] {
        let grant = agent_grant(level);
        assert_eq!(
            grant.level_for("_space.toml")?,
            RuleLevel::None,
            "{level:?}"
        );
        denied(
            fixture.writer().commit(
                &agent(),
                &grant,
                &request(
                    Op::MigrateFormat,
                    vec![write("_space.toml", SPACE_TOML.replace("Home", "Away"))],
                ),
            ),
            "_space.toml",
            RuleLevel::None,
        );
        assert_untouched(&fixture, &head, 2)?;

        for path in [
            "../_space.toml",
            "lists/../_space.toml",
            "lists/reading/../../_space.toml",
            "lists/reading/../../../outside.md",
            "..",
            "lists/./reading/item.md",
            "/lists/reading/item.md",
            "lists\\reading\\..\\..\\_space.toml",
        ] {
            let result = fixture.writer().commit(
                &agent(),
                &grant,
                &request(Op::UpdateItems, vec![write(path, item("Edited"))]),
            );
            assert!(
                matches!(result, Err(Error::Validation(_) | Error::Permission { .. })),
                "{level:?} {path}: {result:?}"
            );
            if let Err(Error::Permission { path: named, .. }) = &result {
                assert!(named.starts_with(path) || named == "_space.toml", "{named}");
            }
            assert_untouched(&fixture, &head, 2)?;
        }
    }

    // The human's implicit Grant is not a bypass for traversal either.
    let result = fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(
            Op::UpdateItems,
            vec![write("lists/reading/../../_space.toml", item("Edited"))],
        ),
    );
    assert!(
        matches!(result, Err(Error::Validation(_) | Error::Permission { .. })),
        "{result:?}"
    );
    assert_untouched(&fixture, &head, 2)
}

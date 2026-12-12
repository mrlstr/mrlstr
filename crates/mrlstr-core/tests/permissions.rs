//! ADR 0004 pathspec rules evaluated against the actual tree diff.

mod common;

use common::{
    Fixture, LIST_TOML, SPACE_TOML, TestResult, agent, human, item, item_path, request, space_id,
    write,
};
use mrlstr_core::{
    ChangeKind, Error, FileChange, Grant, GrantLevel, Op, PathChange, PathRule, RuleLevel,
};
use ulid::Ulid;

fn agent_grant(level: GrantLevel) -> Grant {
    Grant::default_rules(space_id(), level)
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

    let result = fixture.writer().commit(
        &agent(),
        &agent_grant(GrantLevel::Read),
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
    fixture.assert_clean()
}

#[test]
fn implicit_human_grant_allows_every_managed_path() -> TestResult {
    let fixture = Fixture::with_list()?;
    let grant = Grant::implicit_human(space_id());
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

#[test]
fn rename_checks_both_old_and_new_paths() -> TestResult {
    let fixture = Fixture::with_list()?;
    let human_grant = Grant::implicit_human(space_id());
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
    let mut source_locked = agent_grant(GrantLevel::Write);
    source_locked
        .rules
        .push(PathRule::new("lists/reading/**", RuleLevel::Read));
    denied(
        fixture.writer().commit(&agent(), &source_locked, &rename()),
        &item_path("reading"),
        RuleLevel::Read,
    );
    assert_untouched(&fixture, &head, 3)?;

    let mut target_locked = agent_grant(GrantLevel::Write);
    target_locked
        .rules
        .push(PathRule::new("lists/archive/", RuleLevel::Propose));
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

#[test]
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

#[test]
fn grant_for_another_space_is_denied() -> TestResult {
    let fixture = Fixture::with_list()?;
    let head = fixture.head()?;
    let other = Grant::implicit_human(Ulid::from_string("01ARZ3NDEKTSV4RRFFQ69G5FB0")?);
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

    let mut custom = Grant::default_rules(space_id(), GrantLevel::Read);
    custom
        .rules
        .push(PathRule::new("lists/reading/items/*.md", RuleLevel::Write));
    custom
        .rules
        .push(PathRule::new("/context/private.md", RuleLevel::None));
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
    assert_eq!(custom.level_for("context/public.md")?, RuleLevel::Write);

    let mut reordered = Grant::default_rules(space_id(), GrantLevel::Write);
    reordered
        .rules
        .push(PathRule::new("lists/**", RuleLevel::Write));
    assert_eq!(
        reordered.level_for("lists/reading/_list.toml")?,
        RuleLevel::Write,
        "last match wins"
    );

    for pattern in ["!lists/**", "", "/", "lists/[a"] {
        let mut bad = Grant::default_rules(space_id(), GrantLevel::Write);
        bad.rules.push(PathRule::new(pattern, RuleLevel::Write));
        assert!(
            matches!(bad.level_for("x"), Err(Error::Validation(_))),
            "{pattern:?}"
        );
    }
    assert!(!grant.reveal);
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
    mrlstr_core::permission::check(&grant, &ok)?;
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

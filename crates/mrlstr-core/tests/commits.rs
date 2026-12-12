//! The commit seam through real SHA-256 repositories: trailers, Actors, OIDs,
//! the dirty-worktree rule, and empty diffs.

mod common;

use std::fs;

use common::{
    Fixture, LIST_TOML, SPACE_TOML, TestResult, agent, agent_grant, human, human_grant, item,
    item_path, request, write,
};
use git2::{ObjectFormat, Oid as GitOid, Repository};
use mrlstr_core::{
    Actor, ActorId, ActorKind, Batch, CommitMeta, CommitRequest, Error, FileChange, Grant,
    GrantLevel, Oid, Op, space::Space,
};
use ulid::Ulid;

#[test]
fn repo_init_sha256() -> TestResult {
    let dir = tempfile::tempdir()?;
    mrlstr_core::repository::init(dir.path())?;
    fs::write(dir.path().join("_space.toml"), SPACE_TOML)?;
    let space = Space::open(dir.path())?;
    let result = mrlstr_core::Writer::new(&space).commit(
        &human(),
        &human_grant(),
        &CommitRequest::new(
            Op::InitSpace,
            "init_space: 1 space in Home",
            vec![write("_space.toml", SPACE_TOML)],
        ),
    )?;
    let reopened = Repository::open(dir.path())?;
    assert_eq!(reopened.object_format(), ObjectFormat::Sha256);
    let head = reopened.head()?;
    assert_eq!(head.shorthand()?, "main");
    let commit = head.peel_to_commit()?;
    assert_eq!(commit.parent_count(), 0, "unborn HEAD gives a root Commit");
    assert_eq!(result.commits, vec![Oid::from_git(commit.id())?]);
    let tree = commit.tree()?;
    let entry = tree.get_name("_space.toml").ok_or("missing manifest")?;
    assert_eq!(
        reopened.find_blob(entry.id())?.content(),
        SPACE_TOML.as_bytes()
    );
    assert_eq!(commit.id().to_string().len(), 64);
    Space::open(dir.path())?.ensure_writable()?;
    Ok(())
}

#[test]
fn second_commit_has_one_parent_and_leaves_worktree_clean() -> TestResult {
    let fixture = Fixture::initialized()?;
    let first = fixture.head()?;
    fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(Op::ContextSet, vec![write("context/notes.md", "hello\n")]),
    )?;
    let repo = fixture.repo()?;
    let commit = repo.head()?.peel_to_commit()?;
    assert_eq!(commit.parent_count(), 1);
    assert_eq!(commit.parent_id(0)?.to_string(), first);
    assert_eq!(
        fs::read_to_string(fixture.root().join("context").join("notes.md"))?,
        "hello\n"
    );
    fixture.assert_clean()
}

#[test]
fn commit_actor_trailers() -> TestResult {
    let fixture = Fixture::initialized()?;
    let batch = Batch::from(Ulid::from_string("01JF00000000000000000BATCH")?);
    let cases: [(Actor, Grant, &str, &str, String); 2] = [
        (
            human(),
            human_grant(),
            "Alex",
            "alex@laptop",
            format!("human:{}", common::PROFILE_ID),
        ),
        (
            agent(),
            agent_grant(GrantLevel::Write),
            "Scout",
            "agent+01JF0000000000000000000AGT@mrlstr.local",
            format!("agent:{}", common::AGENT_ID),
        ),
    ];
    for (index, (actor, grant, name, email, identity)) in cases.into_iter().enumerate() {
        let result = fixture.writer().commit(
            &actor,
            &grant,
            &CommitRequest::new(
                Op::ContextSet,
                "context_set: 1 context entry in Home",
                vec![write("context/notes.md", format!("note {index}\n"))],
            )
            .with_batch(batch),
        )?;
        assert_eq!(result.batch, batch);
        let repo = fixture.repo()?;
        let commit = repo.find_commit(result.commits[0].to_git()?)?;
        for signature in [commit.author(), commit.committer()] {
            assert_eq!(signature.name(), Ok(name));
            assert_eq!(signature.email(), Ok(email));
            assert_eq!(signature.when().seconds(), 1_796_000_000);
        }
        let message = commit.message()?;
        assert_eq!(
            message,
            format!(
                "context_set: 1 context entry in Home\n\nMrLstr-Actor: {identity}\nMrLstr-Batch: 01JF00000000000000000BATCH\nMrLstr-Op: context_set\n"
            )
        );
        assert_eq!(message.matches("\n\n").count(), 1);
        assert!(message.lines().all(|line| line.trim_end() == line));
        let meta = CommitMeta::from_commit(&commit)?;
        assert_eq!(meta.actor, actor.identity());
        assert_eq!(meta.actor.to_string(), identity);
        assert_eq!(meta.batch, batch);
        assert_eq!(meta.op, Op::ContextSet);
        assert_eq!(meta.subject, "context_set: 1 context entry in Home");
        assert_eq!(meta.oid, result.commits[0]);
        assert_eq!(CommitMeta::read(&fixture.space, &meta.oid)?, meta);
    }
    let identity: ActorId = format!("agent:{}", common::AGENT_ID).parse()?;
    assert_eq!(identity.kind(), ActorKind::Agent);
    assert_eq!(identity.ulid().to_string(), common::AGENT_ID);
    assert_eq!(ActorId::new(ActorKind::Agent, identity.ulid()), identity);
    // The Commit Template reservation is validated with the subject rules.
    mrlstr_core::manifest::validate_commit_template("{op}: {count} {kind} in {list}")?;
    for template in [
        "{actor}",
        "{op}\n\nMrLstr-Actor: human:x",
        "{op}\t{list}",
        "{op",
    ] {
        assert!(
            mrlstr_core::manifest::validate_commit_template(template).is_err(),
            "{template:?}"
        );
    }
    for bad in [
        "robot:01JF0000000000000000000AGT",
        "agent:01jf0000000000000000000agt",
        "agent",
    ] {
        assert!(bad.parse::<ActorId>().is_err(), "{bad}");
    }
    Ok(())
}

#[test]
fn op_vocabulary_is_snake_case() -> TestResult {
    let all = [
        (Op::InitSpace, "init_space"),
        (Op::CreateList, "create_list"),
        (Op::UpdateListSchema, "update_list_schema"),
        (Op::RenameList, "rename_list"),
        (Op::DeleteList, "delete_list"),
        (Op::AddItems, "add_items"),
        (Op::UpdateItems, "update_items"),
        (Op::DeleteItems, "delete_items"),
        (Op::MoveItems, "move_items"),
        (Op::Revert, "revert"),
        (Op::UndoBatch, "undo_batch"),
        (Op::RestoreList, "restore_list"),
        (Op::ContextSet, "context_set"),
        (Op::ContextDelete, "context_delete"),
        (Op::MigrateFormat, "migrate_format"),
    ];
    for (op, text) in all {
        assert_eq!(op.to_string(), text);
        assert_eq!(text.parse::<Op>()?, op);
        assert_eq!(serde_json::to_string(&op)?, format!("\"{text}\""));
    }
    assert!("AddItems".parse::<Op>().is_err());
    Ok(())
}

#[test]
fn oid_64_chars_end_to_end() -> TestResult {
    let fixture = Fixture::initialized()?;
    let result = fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(Op::ContextSet, vec![write("context/notes.md", "x\n")]),
    )?;
    let oid = &result.commits[0];
    assert_eq!(oid.as_str().len(), 64);
    assert!(
        oid.as_str()
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    );
    assert_eq!(oid.as_str(), fixture.head()?);
    let parsed = GitOid::from_str_ext(oid.as_str(), ObjectFormat::Sha256)?;
    assert_eq!(parsed, fixture.repo()?.head()?.peel_to_commit()?.id());
    assert_eq!(oid.to_git()?, parsed);
    assert_eq!(oid.as_str().parse::<Oid>()?, *oid);
    let sha1_spelling = &oid.as_str()[..40];
    assert!(Oid::parse(sha1_spelling).is_err());
    assert!(Oid::parse(&oid.as_str().to_uppercase()).is_err());
    let meta = CommitMeta::read(&fixture.space, oid)?;
    assert_eq!(meta.oid.as_str().len(), 64);
    Ok(())
}

#[test]
fn empty_diff_is_rejected_without_a_commit() -> TestResult {
    let fixture = Fixture::initialized()?;
    let before = fixture.head()?;
    let result = fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(Op::InitSpace, vec![write("_space.toml", SPACE_TOML)]),
    );
    assert!(matches!(result, Err(Error::Validation(message)) if message == "no changes to commit"));
    let none = fixture
        .writer()
        .commit(&human(), &human_grant(), &request(Op::AddItems, vec![]));
    assert!(matches!(none, Err(Error::Validation(_))));
    assert_eq!(fixture.head()?, before);
    assert_eq!(fixture.commit_count()?, 1);
    fixture.assert_clean()
}

#[test]
fn dirty_worktree_tracked_modification_is_rejected_before_staging() -> TestResult {
    let fixture = Fixture::with_list()?;
    let before = fixture.head()?;
    let tracked = fixture.root().join("lists/reading/_list.toml");
    fs::write(&tracked, format!("{LIST_TOML}# external\n"))?;
    let result = fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(Op::ContextSet, vec![write("context/notes.md", "x\n")]),
    );
    assert!(matches!(result, Err(Error::DirtyWorktree)));
    assert_eq!(fixture.head()?, before);
    assert!(!fixture.root().join("context").exists());
    assert_eq!(
        fs::read_to_string(&tracked)?,
        format!("{LIST_TOML}# external\n"),
        "the external edit is never swept into a Commit"
    );
    let repo = fixture.repo()?;
    let statuses = repo.statuses(None)?;
    assert_eq!(statuses.len(), 1);
    assert_eq!(
        statuses.get(0).ok_or("status")?.status(),
        git2::Status::WT_MODIFIED
    );
    Ok(())
}

#[test]
fn dirty_worktree_staged_change_is_rejected() -> TestResult {
    let fixture = Fixture::with_list()?;
    let repo = fixture.repo()?;
    let mut index = repo.index()?;
    index.remove_path(std::path::Path::new(&item_path("reading")))?;
    index.write()?;
    let result = fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(Op::ContextSet, vec![write("context/notes.md", "x\n")]),
    );
    assert!(matches!(result, Err(Error::DirtyWorktree)));
    Ok(())
}

#[test]
fn dirty_worktree_untracked_inside_managed_paths_is_rejected() -> TestResult {
    let fixture = Fixture::with_list()?;
    let before = fixture.head()?;
    let stray = fixture.root().join("lists/reading/items/stray.md");
    fs::write(&stray, "external\n")?;
    let result = fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(Op::ContextSet, vec![write("context/notes.md", "x\n")]),
    );
    assert!(matches!(result, Err(Error::DirtyWorktree)));
    assert_eq!(fixture.head()?, before);
    fs::remove_file(&stray)?;

    fs::create_dir_all(fixture.root().join("context"))?;
    fs::write(fixture.root().join("context/other.md"), "external\n")?;
    let result = fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(Op::ContextSet, vec![write("context/notes.md", "x\n")]),
    );
    assert!(matches!(result, Err(Error::DirtyWorktree)));
    assert_eq!(fixture.head()?, before);
    Ok(())
}

#[test]
fn ignored_files_inside_managed_paths_are_still_dirty() -> TestResult {
    let fixture = Fixture::with_list()?;
    fs::write(fixture.root().join(".gitignore"), "lists/\n")?;
    fs::write(fixture.root().join("lists/reading/items/hidden.md"), "x\n")?;
    let result = fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(Op::ContextSet, vec![write("context/notes.md", "x\n")]),
    );
    assert!(matches!(result, Err(Error::DirtyWorktree)));
    Ok(())
}

#[test]
fn untracked_files_outside_managed_paths_are_allowed_and_kept() -> TestResult {
    let fixture = Fixture::with_list()?;
    fs::write(fixture.root().join("notes.txt"), "mine\n")?;
    fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(Op::ContextSet, vec![write("context/notes.md", "x\n")]),
    )?;
    let repo = fixture.repo()?;
    let tree = repo.head()?.peel_to_tree()?;
    assert!(tree.get_name("notes.txt").is_none(), "never swept in");
    assert_eq!(
        fs::read_to_string(fixture.root().join("notes.txt"))?,
        "mine\n"
    );
    Ok(())
}

#[test]
fn invalid_paths_are_rejected() -> TestResult {
    let fixture = Fixture::initialized()?;
    let grant = human_grant();
    for path in [
        "../escape.md",
        "lists/../_space.toml",
        "lists/reading/./_list.toml",
        "lists//_list.toml",
        "lists\\reading\\_list.toml",
        "/_space.toml",
        "notes.txt",
        ".git/config",
        "lists/Reading/_list.toml",
        "lists/reading/items/not-a-ulid.md",
        "lists/reading/items/01arz3ndektsv4rrffq69g5fay.md",
        "lists/reading/other.toml",
        "context/Bad Key.md",
        "context/nested/key.md",
        "context/con.md",
        "C:/_space.toml",
        "",
    ] {
        let result = fixture.writer().commit(
            &human(),
            &grant,
            &request(Op::AddItems, vec![write(path, "x\n")]),
        );
        assert!(
            matches!(result, Err(Error::Validation(_))),
            "{path:?}: {result:?}"
        );
    }
    let duplicate = fixture.writer().commit(
        &human(),
        &grant,
        &request(
            Op::ContextSet,
            vec![write("context/a.md", "1\n"), write("context/a.md", "2\n")],
        ),
    );
    assert!(matches!(duplicate, Err(Error::Validation(_))));
    let missing = fixture.writer().commit(
        &human(),
        &grant,
        &request(
            Op::ContextDelete,
            vec![FileChange::Delete {
                path: "context/absent.md".into(),
            }],
        ),
    );
    assert!(matches!(missing, Err(Error::NotFound)));
    assert_eq!(fixture.commit_count()?, 1);
    fixture.assert_clean()
}

#[test]
fn invalid_subjects_are_rejected() -> TestResult {
    let fixture = Fixture::initialized()?;
    for subject in ["", "  ", "two\nlines", "cr\rhere", "nul\0", " padded"] {
        let result = fixture.writer().commit(
            &human(),
            &human_grant(),
            &CommitRequest::new(
                Op::ContextSet,
                subject,
                vec![write("context/notes.md", "x\n")],
            ),
        );
        assert!(matches!(result, Err(Error::Validation(_))), "{subject:?}");
    }
    assert_eq!(fixture.commit_count()?, 1);
    Ok(())
}

#[test]
fn future_format_blocks_the_writer() -> TestResult {
    let fixture = Fixture::initialized()?;
    let before = fixture.head()?;
    fs::write(
        fixture.root().join("_space.toml"),
        SPACE_TOML.replace("format = 1", "format = 2"),
    )?;
    let result = fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(Op::ContextSet, vec![write("context/notes.md", "x\n")]),
    );
    assert!(matches!(
        result,
        Err(Error::Format {
            found: 2,
            supported: 1
        })
    ));
    assert_eq!(fixture.head()?, before);
    Ok(())
}

#[test]
fn delete_and_rename_update_worktree_and_index() -> TestResult {
    let fixture = Fixture::with_list()?;
    let human_grant = human_grant();
    fixture.writer().commit(
        &human(),
        &human_grant,
        &request(
            Op::MoveItems,
            vec![
                write(
                    "lists/archive/_list.toml",
                    LIST_TOML.replace("Reading", "Archive"),
                ),
                FileChange::Rename {
                    from: item_path("reading"),
                    to: item_path("archive"),
                    bytes: item("First"),
                },
            ],
        ),
    )?;
    assert!(!fixture.root().join(item_path("reading")).exists());
    assert!(
        !fixture.root().join("lists/reading/items").exists(),
        "emptied directory removed"
    );
    assert_eq!(
        fs::read(fixture.root().join(item_path("archive")))?,
        item("First")
    );
    fixture.assert_clean()?;
    let result = fixture.writer().commit(
        &human(),
        &human_grant,
        &request(
            Op::DeleteItems,
            vec![FileChange::Delete {
                path: item_path("archive"),
            }],
        ),
    )?;
    assert_eq!(result.value.len(), 1);
    assert!(!fixture.root().join(item_path("archive")).exists());
    assert!(fixture.root().join("lists/archive/_list.toml").exists());
    fixture.assert_clean()
}

#[test]
fn committed_bytes_ignore_worktree_line_ending_settings() -> TestResult {
    let fixture = Fixture::initialized()?;
    fixture.repo()?.config()?.set_bool("core.autocrlf", true)?;
    let bytes = b"line one\nline two\n".to_vec();
    let result = fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(
            Op::ContextSet,
            vec![write("context/notes.md", bytes.clone())],
        ),
    )?;
    let repo = fixture.repo()?;
    let tree = repo.find_commit(result.commits[0].to_git()?)?.tree()?;
    let entry = tree.get_path(std::path::Path::new("context/notes.md"))?;
    assert_eq!(repo.find_blob(entry.id())?.content(), bytes.as_slice());
    assert_eq!(fs::read(fixture.root().join("context/notes.md"))?, bytes);
    Ok(())
}
#[test]
fn dirty_worktree_prefixes_ignore_ascii_case() -> TestResult {
    let fixture = Fixture::with_list()?;
    let before = fixture.head()?;
    fs::create_dir_all(fixture.root().join("Lists"))?;
    fs::write(fixture.root().join("Lists/stray.txt"), "external\n")?;
    let result = fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(Op::ContextSet, vec![write("context/notes.md", "x\n")]),
    );
    assert!(matches!(result, Err(Error::DirtyWorktree)), "{result:?}");
    assert_eq!(fixture.head()?, before);
    Ok(())
}

#[test]
fn requested_path_differing_only_by_case_from_head_is_rejected() -> TestResult {
    let fixture = Fixture::initialized()?;
    // An external Commit can track a non-canonical spelling core never writes.
    let repo = fixture.repo()?;
    fs::create_dir_all(fixture.root().join("lists/Reading"))?;
    fs::write(fixture.root().join("lists/Reading/_list.toml"), LIST_TOML)?;
    let mut index = repo.index()?;
    index.add_path(std::path::Path::new("lists/Reading/_list.toml"))?;
    index.write()?;
    let tree = repo.find_tree(index.write_tree()?)?;
    let parent = repo.head()?.peel_to_commit()?;
    let signature = git2::Signature::now("External", "external@example.invalid")?;
    repo.commit(
        Some("HEAD"),
        &signature,
        &signature,
        "external",
        &tree,
        &[&parent],
    )?;
    fixture.assert_clean()?;
    let before = fixture.head()?;
    let result = fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(
            Op::UpdateListSchema,
            vec![write("lists/reading/_list.toml", LIST_TOML)],
        ),
    );
    assert!(
        matches!(&result, Err(Error::Validation(message)) if message.contains("only by case")),
        "{result:?}"
    );
    assert_eq!(fixture.head()?, before);
    Ok(())
}

#[test]
fn unborn_head_accepts_only_an_identical_space_manifest() -> TestResult {
    let changed = SPACE_TOML.replace("Home", "Away");
    for (stray, stray_bytes, changes) in [
        (
            "_space.toml",
            SPACE_TOML,
            vec![write("_space.toml", changed.clone())],
        ),
        (
            "lists/x/_list.toml",
            LIST_TOML,
            vec![
                write("_space.toml", SPACE_TOML),
                write("lists/x/_list.toml", LIST_TOML),
            ],
        ),
    ] {
        let dir = tempfile::tempdir()?;
        mrlstr_core::repository::init(dir.path())?;
        fs::write(dir.path().join("_space.toml"), SPACE_TOML)?;
        let target = dir.path().join(stray);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&target, stray_bytes)?;
        let space = Space::open(dir.path())?;
        let result = mrlstr_core::Writer::new(&space).commit(
            &human(),
            &human_grant(),
            &request(Op::InitSpace, changes),
        );
        assert!(
            matches!(result, Err(Error::DirtyWorktree)),
            "{stray}: {result:?}"
        );
        assert!(
            Repository::open(dir.path())?.head().is_err(),
            "still unborn"
        );
    }
    Ok(())
}
#[test]
fn detached_head_is_rejected() -> TestResult {
    let fixture = Fixture::with_list()?;
    let repo = fixture.repo()?;
    let head = repo.head()?.peel_to_commit()?.id();
    repo.set_head_detached(head)?;
    let result = fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(Op::ContextSet, vec![write("context/notes.md", "x\n")]),
    );
    assert!(
        matches!(&result, Err(Error::Validation(message)) if message.contains("branch")),
        "{result:?}"
    );
    assert_eq!(fixture.repo()?.head()?.peel_to_commit()?.id(), head);
    assert!(!fixture.root().join("context").exists());
    Ok(())
}

#[test]
fn merge_in_progress_is_dirty() -> TestResult {
    let fixture = Fixture::with_list()?;
    let before = fixture.head()?;
    fs::write(
        fixture.root().join(".git").join("MERGE_HEAD"),
        format!("{before}\n"),
    )?;
    assert_ne!(fixture.repo()?.state(), git2::RepositoryState::Clean);
    let result = fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(Op::ContextSet, vec![write("context/notes.md", "x\n")]),
    );
    assert!(matches!(result, Err(Error::DirtyWorktree)), "{result:?}");
    assert_eq!(fixture.head()?, before);
    Ok(())
}

#[cfg(any(unix, windows))]
#[test]
fn symlink_in_a_requested_path_is_rejected() -> TestResult {
    let fixture = Fixture::initialized()?;
    let before = fixture.head()?;
    let outside = tempfile::tempdir()?;
    // `context` itself is outside the managed `context/` prefix, so the
    // dirty-worktree rule lets it through and the symlink check must stop it.
    common::link_dir(outside.path(), &fixture.root().join("context"))?;
    let result = fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(Op::ContextSet, vec![write("context/notes.md", "x\n")]),
    );
    assert!(
        matches!(&result, Err(Error::Validation(message)) if message.contains("symlink")),
        "{result:?}"
    );
    assert_eq!(fixture.head()?, before);
    assert_eq!(fs::read_dir(outside.path())?.count(), 0);
    Ok(())
}

/// Commit the current worktree bytes of `paths` as an external tool would,
/// optionally recording `mode` for them.
fn external_commit(fixture: &Fixture, paths: &[&str], mode: Option<u32>) -> TestResult {
    let repo = fixture.repo()?;
    let mut index = repo.index()?;
    for path in paths {
        index.add_path(std::path::Path::new(path))?;
        if let Some(mode) = mode {
            let mut entry = index
                .get_path(std::path::Path::new(path), 0)
                .ok_or("index entry")?;
            entry.mode = mode;
            index.add(&entry)?;
        }
    }
    index.write()?;
    let tree = repo.find_tree(index.write_tree()?)?;
    let parent = repo.head()?.peel_to_commit()?;
    let signature = git2::Signature::now("External", "external@example.invalid")?;
    repo.commit(
        Some("HEAD"),
        &signature,
        &signature,
        "external",
        &tree,
        &[&parent],
    )?;
    Ok(())
}

#[test]
fn space_id_changed_since_open_blocks_the_writer() -> TestResult {
    let fixture = Fixture::initialized()?;
    fs::write(
        fixture.root().join("_space.toml"),
        SPACE_TOML.replace(common::SPACE_ID, "01ARZ3NDEKTSV4RRFFQ69G5FB0"),
    )?;
    external_commit(&fixture, &["_space.toml"], None)?;
    fixture.assert_clean()?;
    let before = fixture.head()?;
    let result = fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(Op::ContextSet, vec![write("context/notes.md", "x\n")]),
    );
    assert!(
        matches!(&result, Err(Error::Validation(message))
            if message == "space manifest id changed since open; reopen the space"),
        "{result:?}"
    );
    assert_eq!(fixture.head()?, before);
    assert!(!fixture.root().join("context").exists());
    Ok(())
}

#[test]
fn space_manifest_rewrite_keeps_id_and_format() -> TestResult {
    let fixture = Fixture::initialized()?;
    let before = fixture.head()?;
    for (bytes, expected) in [
        (
            SPACE_TOML.replace(common::SPACE_ID, "01ARZ3NDEKTSV4RRFFQ69G5FB0"),
            "space manifest id is immutable",
        ),
        (
            SPACE_TOML.replace("format = 1", "format = 2"),
            "is not the supported format",
        ),
    ] {
        let result = fixture.writer().commit(
            &human(),
            &human_grant(),
            &request(Op::MigrateFormat, vec![write("_space.toml", bytes)]),
        );
        assert!(
            matches!(&result, Err(Error::Validation(message)) if message.contains(expected)),
            "{result:?}"
        );
        assert_eq!(fixture.head()?, before);
        assert_eq!(fixture.commit_count()?, 1);
        fixture.assert_clean()?;
    }
    let removed = fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(
            Op::MigrateFormat,
            vec![FileChange::Delete {
                path: "_space.toml".into(),
            }],
        ),
    );
    assert!(matches!(removed, Err(Error::Validation(_))), "{removed:?}");
    // The same id with other edits is an ordinary manifest change.
    fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(
            Op::MigrateFormat,
            vec![write("_space.toml", SPACE_TOML.replace("Home", "Away"))],
        ),
    )?;
    fixture.assert_clean()
}

#[test]
fn failed_worktree_update_reports_the_published_commit() -> TestResult {
    let fixture = Fixture::initialized()?;
    let batch = Batch::new();
    // Git does not report an empty directory, so the request passes the
    // dirty-worktree rule but the file cannot be written over it.
    fs::create_dir_all(fixture.root().join("context").join("notes.md"))?;
    let result = fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(Op::ContextSet, vec![write("context/notes.md", "x\n")]).with_batch(batch),
    );
    let Err(Error::Published {
        oid,
        batch: published_batch,
        source,
    }) = result
    else {
        return Err(format!("expected Published, got {result:?}").into());
    };
    assert_eq!(oid.as_str(), fixture.head()?);
    assert_eq!(published_batch, batch);
    assert!(matches!(*source, Error::Io(_)), "{source:?}");
    assert_eq!(fixture.commit_count()?, 2);
    Ok(())
}

#[test]
fn rewriting_an_executable_file_normalises_its_mode() -> TestResult {
    let fixture = Fixture::with_list()?;
    let path = item_path("reading");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(
            fixture.root().join(&path),
            fs::Permissions::from_mode(0o755),
        )?;
    }
    external_commit(&fixture, &[&path], Some(0o100_755))?;
    let repo = fixture.repo()?;
    let head_mode = repo
        .head()?
        .peel_to_tree()?
        .get_path(std::path::Path::new(&path))?
        .filemode();
    assert_eq!(head_mode, 0o100_755);
    fixture.assert_clean()?;
    fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(Op::UpdateItems, vec![write(&path, item("Edited"))]),
    )?;
    fixture.assert_clean()?;
    let index = fixture.repo()?.index()?;
    let entry = index
        .get_path(std::path::Path::new(&path), 0)
        .ok_or("index entry")?;
    assert_eq!(entry.mode, 0o100_644);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(fixture.root().join(&path))?
            .permissions()
            .mode();
        assert_eq!(mode & 0o111, 0, "executable bits cleared");
    }
    Ok(())
}

#[test]
fn writer_rejects_stale_head() -> TestResult {
    let fixture = Fixture::initialized()?;
    let before = fixture.head()?;
    let racer = std::cell::RefCell::new(None);
    let hook = || {
        let result = fixture.writer().commit(
            &human(),
            &human_grant(),
            &request(
                Op::CreateList,
                vec![write("lists/reading/_list.toml", LIST_TOML)],
            ),
        );
        *racer.borrow_mut() = Some(result);
    };
    let stale = fixture.writer().with_before_publish(&hook).commit(
        &human(),
        &human_grant(),
        &request(Op::AddItems, vec![write(&item_path("other"), item("Lost"))]),
    );
    let winner = racer
        .into_inner()
        .expect("hook ran before publication")?
        .commits
        .remove(0);
    let Err(Error::HeadMoved { expected, actual }) = stale else {
        panic!("expected HeadMoved, got {stale:?}");
    };
    assert_eq!(expected.map(|oid| oid.to_string()), Some(before));
    assert_eq!(actual, Some(winner.clone()));
    assert_eq!(fixture.head()?, winner.as_str());
    assert!(!fixture.root().join(item_path("other")).exists());
    fixture.assert_clean()
}

fn many_items(count: usize) -> Vec<FileChange> {
    (0..count)
        .map(|n| {
            write(
                &format!("lists/reading/items/{}.md", Ulid::generate()),
                format!("---\ntitle: \"Item {n}\"\n---\n"),
            )
        })
        .collect()
}

fn loose_objects(root: &std::path::Path) -> TestResult<usize> {
    let mut count = 0;
    for entry in fs::read_dir(root.join(".git").join("objects"))? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.len() == 2 && name.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            count += fs::read_dir(entry.path())?.count();
        }
    }
    Ok(count)
}

fn packs(root: &std::path::Path) -> TestResult<Vec<String>> {
    let directory = root.join(".git").join("objects").join("pack");
    if !directory.exists() {
        return Ok(Vec::new());
    }
    let mut names = fs::read_dir(directory)?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<std::io::Result<Vec<_>>>()?;
    names.sort();
    Ok(names)
}

fn system_git(root: &std::path::Path, args: &[&str]) -> TestResult<Option<String>> {
    let output = match std::process::Command::new("git")
        .arg("--no-pager")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
    {
        Ok(output) => output,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("git not found; skipping system git {args:?}");
            return Ok(None);
        }
        Err(error) => return Err(error.into()),
    };
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(Some(String::from_utf8(output.stdout)?))
}

#[test]
fn large_requests_pack_objects() -> TestResult {
    let fixture = Fixture::with_list()?;
    let loose_before = loose_objects(fixture.root())?;
    assert!(packs(fixture.root())?.is_empty(), "fixture starts loose");
    let result = fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(Op::AddItems, many_items(200)),
    )?;
    let packs = packs(fixture.root())?;
    assert_eq!(packs.len(), 2, "one .pack and one .idx: {packs:?}");
    let extensions: Vec<_> = packs
        .iter()
        .filter_map(|name| std::path::Path::new(name).extension())
        .collect();
    assert_eq!(extensions, ["idx", "pack"], "{packs:?}");
    let loose_after = loose_objects(fixture.root())?;
    assert!(
        loose_after < loose_before + 200,
        "loose objects grew from {loose_before} to {loose_after}"
    );
    assert_eq!(result.value.len(), 200);
    fixture.assert_clean()?;
    let head = fixture.head()?;
    assert_eq!(result.commits[0].to_string(), head);
    if system_git(fixture.root(), &["fsck", "--strict"])?.is_some() {
        let log = system_git(fixture.root(), &["log", "--format=%H %s"])?.unwrap_or_default();
        assert!(log.starts_with(&format!("{head} add_items: test")), "{log}");
        let files = system_git(fixture.root(), &["ls-tree", "-r", "--name-only", "HEAD"])?
            .unwrap_or_default();
        assert_eq!(files.lines().count(), 203, "{files}");
    }
    Ok(())
}

#[test]
fn small_requests_write_loose_objects() -> TestResult {
    let fixture = Fixture::with_list()?;
    let loose_before = loose_objects(fixture.root())?;
    fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(Op::AddItems, many_items(64)),
    )?;
    assert!(
        packs(fixture.root())?.is_empty(),
        "no packfile below the threshold"
    );
    assert!(
        loose_objects(fixture.root())? >= loose_before + 64,
        "every blob is a loose object"
    );
    fixture.assert_clean()?;
    Ok(())
}

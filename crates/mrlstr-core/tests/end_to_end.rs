//! M1 acceptance journey across files, the disposable index, and terminal Git.
mod common;

use std::{fs, process::Command};

use common::TestResult;
use git2::{Repository, TreeWalkMode, TreeWalkResult};
use mrlstr_core::{
    Actor, Author, Grant, GrantLevel, HistoryOptions, HistoryQuery, Index, ItemInput, ItemPatch,
    Kind, ListInput, Op, Space, SpaceInput, history, item, list, profile, space,
};

fn assert_state(
    space: &Space,
    index: &mut Index,
    actor: &Actor,
    grant: &Grant,
    expected: &[(&str, Option<bool>)],
) -> TestResult {
    let report = index.sync_space(space)?;
    assert!(!report.dirty_worktree);
    assert_eq!(report.external_changes, Vec::<String>::new());
    let space_id = space.id().ok_or("space id")?;
    assert_eq!(index.spaces()?.len(), 1);
    let lists = list::all(space, actor, grant)?;
    assert_eq!(index.lists_in_space(space_id)?.len(), lists.len());
    let mut actual = vec![];
    let repository = Repository::open(space.root())?;
    let tree = repository.head()?.peel_to_tree()?;
    for list in lists {
        let items = item::all(space, list.manifest.id, actor, grant)?;
        assert_eq!(
            index.items_in_list(space_id, list.manifest.id)?.len(),
            items.len()
        );
        for item in items {
            let indexed = index.item(space_id, item.id)?.ok_or("indexed item")?;
            assert_eq!(indexed.title, item.title);
            assert_eq!(indexed.done, item.done);
            assert_eq!(indexed.sort, item.sort);
            assert_eq!(indexed.created, item.created);
            assert_eq!(indexed.body, item.body);
            assert_eq!(indexed.blob_oid.as_str().len(), 64);
            assert_eq!(
                tree.get_path(std::path::Path::new(&indexed.path))?
                    .id()
                    .to_string(),
                indexed.blob_oid.as_str()
            );
            actual.push((item.title, item.done));
        }
    }
    assert_eq!(
        actual,
        expected
            .iter()
            .map(|(title, done)| ((*title).to_owned(), *done))
            .collect::<Vec<_>>()
    );
    let mut blobs = vec![];
    tree.walk(TreeWalkMode::PreOrder, |root, entry| {
        if entry.kind() == Some(git2::ObjectType::Blob) {
            blobs.push((
                format!("{root}{}", entry.name().unwrap_or_default()),
                entry.id(),
            ));
        }
        TreeWalkResult::Ok
    })?;
    for (path, oid) in blobs {
        let bytes = fs::read(space.root().join(path))?;
        assert_eq!(bytes, repository.find_blob(oid)?.content());
        assert!(!bytes.contains(&b'\r'));
        assert!(bytes.ends_with(b"\n"));
    }
    assert!(repository.statuses(None)?.is_empty());
    let rebuilt_state = tempfile::tempdir()?;
    let mut rebuilt = Index::open_path(&rebuilt_state.path().join("index.sqlite"))?;
    rebuilt.rebuild_space(space)?;
    assert_eq!(index.logical_rows()?, rebuilt.logical_rows()?);
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one continuous acceptance journey checks every published state"
)]
fn core_end_to_end_readable_history() -> TestResult {
    let directory = tempfile::tempdir()?;
    let mut profile = profile::create(
        &directory.path().join("profile"),
        Author {
            name: "Alex".into(),
            email: "alex@laptop".into(),
        },
    )?;
    let human = Actor::human(profile.manifest());
    let space = space::create(
        &mut profile,
        SpaceInput {
            name: "Home".into(),
            icon: "home".into(),
            color: "blue".into(),
            confirm_deletes: true,
        },
        &human,
    )?
    .value;
    let grant = Grant::implicit_human(space.id().ok_or("space id")?, human.identity())?;
    let mut index = Index::open_path(&directory.path().join("index.sqlite"))?;
    assert_state(&space, &mut index, &human, &grant, &[])?;

    let created = list::create(
        &space,
        ListInput {
            completable: false,
            name: "Reading".into(),
            kind: Kind::Checklist,
            fields: vec![],
            commit_template: None,
        },
        &human,
        &grant,
    )?;
    let list_id = created.value.manifest.id;
    index.after_write(&space, &created)?;
    assert_state(&space, &mut index, &human, &grant, &[])?;
    let added = item::add(
        &space,
        list_id,
        ["One", "Two"]
            .map(|title| ItemInput {
                title: title.into(),
                done: Some(false),
                body: format!("Notes for {title}.\n"),
                ..ItemInput::default()
            })
            .to_vec(),
        &human,
        &grant,
    )?;
    index.after_write(&space, &added)?;
    let initial = [("One", Some(false)), ("Two", Some(false))];
    assert_state(&space, &mut index, &human, &grant, &initial)?;

    let agent = common::agent();
    let agent_grant = Grant::default_rules(
        space.id().ok_or("space id")?,
        agent.identity(),
        GrantLevel::Write,
    );
    let update = ItemPatch {
        title: Some("Finished".into()),
        done: Some(Some(true)),
        ..ItemPatch::new(added.value[0].id)
    };
    let edited = item::update(&space, list_id, vec![update.clone()], &agent, &agent_grant)?;
    index.after_write(&space, &edited)?;
    let changed = [("Finished", Some(true)), ("Two", Some(false))];
    assert_state(&space, &mut index, &human, &grant, &changed)?;

    let options = HistoryOptions::default();
    let reverted = history::revert_commit(&space, &edited.commits[0], &human, &grant, &options)?;
    index.after_write(&space, &reverted)?;
    assert_state(&space, &mut index, &human, &grant, &initial)?;

    let edited = item::update(&space, list_id, vec![update], &agent, &agent_grant)?;
    index.after_write(&space, &edited)?;
    assert_state(&space, &mut index, &human, &grant, &changed)?;
    let undone = history::undo_batch(
        &profile,
        edited.batch,
        &human,
        std::slice::from_ref(&grant),
        &options,
    )?;
    assert!(!undone.partial);
    assert!(undone.failure.is_none());
    assert_eq!(undone.commits.len(), 1);
    assert_state(&space, &mut index, &human, &grant, &initial)?;

    let deleted = item::delete(&space, list_id, &[added.value[1].id], &human, &grant)?;
    index.after_write(&space, &deleted)?;
    assert_state(&space, &mut index, &human, &grant, &[("One", Some(false))])?;
    let restored =
        history::restore_list(&space, list_id, &added.commits[0], &human, &grant, &options)?;
    index.after_write(&space, &restored)?;
    assert_state(&space, &mut index, &human, &grant, &initial)?;
    assert_eq!(item::all(&space, list_id, &human, &grant)?, added.value);

    let terminal = Command::new("git")
        .arg("--no-pager")
        .arg("-C")
        .arg(space.root())
        .args([
            "log",
            "--reverse",
            "--format=fuller",
            "--no-color",
            "--no-show-signature",
        ])
        .output()?;
    assert!(
        terminal.status.success(),
        "git log failed: {}",
        String::from_utf8_lossy(&terminal.stderr)
    );
    let terminal = String::from_utf8(terminal.stdout)?;
    eprintln!("{terminal}");
    let page = history::log(&space, &HistoryQuery::default(), &human, &grant)?;
    let expected = [
        (Op::InitSpace, &human),
        (Op::CreateList, &human),
        (Op::AddItems, &human),
        (Op::UpdateItems, &agent),
        (Op::Revert, &human),
        (Op::UpdateItems, &agent),
        (Op::UndoBatch, &human),
        (Op::DeleteItems, &human),
        (Op::RestoreList, &human),
    ];
    assert_eq!(page.entries.len(), expected.len());
    for (entry, (op, actor)) in page.entries.iter().rev().zip(expected) {
        assert_eq!(entry.op, Some(op));
        assert_eq!(entry.actor, Some(actor.identity()));
        assert_eq!(entry.oid.as_str().len(), 64);
        let terminal = terminal
            .split("commit ")
            .find(|block| block.starts_with(entry.oid.as_str()))
            .ok_or("commit absent from git log")?;
        assert!(terminal.contains(&format!("    {}\n", entry.subject)));
        assert!(terminal.contains(&format!("    MrLstr-Actor: {}\n", actor.identity())));
        assert!(terminal.contains(&format!(
            "    MrLstr-Batch: {}\n",
            entry.batch.ok_or("batch")?
        )));
        assert!(terminal.contains(&format!("    MrLstr-Op: {op}\n")));
        let email = if actor == &agent {
            format!("agent+{}@mrlstr.local", common::AGENT_ID)
        } else {
            "alex@laptop".into()
        };
        assert_eq!(entry.author.email, email);
        assert_eq!(
            entry.author.name,
            if actor == &agent { "Scout" } else { "Alex" }
        );
        let author = format!("{} <{email}>", entry.author.name);
        assert!(terminal.contains(&format!("Author:     {author}\n")));
        assert!(terminal.contains(&format!("Commit:     {author}\n")));
    }
    Ok(())
}

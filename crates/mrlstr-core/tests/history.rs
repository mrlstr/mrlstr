//! History gates: log, revert Commit, undo Batch, restore List.
mod common;

use std::{fs, path::Path};

use common::TestResult;
use git2::{Repository, TreeWalkMode, TreeWalkResult};
use mrlstr_core::{
    Actor, Author, Batch, ChangeKind, CommitMeta, CommitRequest, Error, FileChange, Grant,
    GrantLevel, HistoryOptions, HistoryQuery, ItemInput, Kind, ListInput, ListRef, Oid, Op,
    PathRule, RuleLevel, Space, SpaceInput, Writer, context, history, item, list, profile, space,
};
use ulid::Ulid;

struct Home {
    _dir: tempfile::TempDir,
    profile: profile::Profile,
    actor: Actor,
    space: Space,
    grant: Grant,
    list: Ulid,
}

impl Home {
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
        let space = space::create(&mut profile, space_input("Home"), &actor)?.value;
        let grant = Grant::implicit_human(space.id().ok_or("space id")?, actor.identity())?;
        let list = create_list(&space, "Reading", &actor, &grant)?;
        Ok(Self {
            _dir: dir,
            profile,
            actor,
            space,
            grant,
            list,
        })
    }

    fn add(&self, list: Ulid, titles: &[&str]) -> TestResult<(Vec<Ulid>, Oid)> {
        let result = item::add(
            &self.space,
            list,
            titles.iter().map(|title| input(title)).collect(),
            &self.actor,
            &self.grant,
        )?;
        let ids = result.value.iter().map(|item| item.id).collect();
        Ok((ids, result.commits[0].clone()))
    }

    fn agent_grant(&self) -> TestResult<Grant> {
        Ok(Grant::default_rules(
            self.space.id().ok_or("space id")?,
            common::agent().identity(),
            GrantLevel::Write,
        ))
    }

    fn log(&self, query: &HistoryQuery) -> Result<Vec<history::HistoryEntry>, Error> {
        Ok(history::log(&self.space, query, &self.actor, &self.grant)?.entries)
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

fn input(title: &str) -> ItemInput {
    ItemInput {
        title: title.into(),
        ..ItemInput::default()
    }
}

fn create_list(space: &Space, name: &str, actor: &Actor, grant: &Grant) -> TestResult<Ulid> {
    Ok(list::create(
        space,
        ListInput {
            completable: false,
            name: name.into(),
            kind: Kind::Checklist,
            fields: vec![],
            commit_template: None,
        },
        actor,
        grant,
    )?
    .value
    .manifest
    .id)
}

fn repo(space: &Space) -> TestResult<Repository> {
    Ok(Repository::open(space.root())?)
}

fn head(space: &Space) -> TestResult<String> {
    Ok(repo(space)?.head()?.peel_to_commit()?.id().to_string())
}

fn count(space: &Space) -> TestResult<usize> {
    let repository = repo(space)?;
    let mut walk = repository.revwalk()?;
    walk.push_head()?;
    Ok(walk.count())
}

/// Every blob path in HEAD's tree.
fn head_paths(space: &Space) -> TestResult<Vec<String>> {
    let repository = repo(space)?;
    let tree = repository.head()?.peel_to_tree()?;
    let mut paths = vec![];
    tree.walk(TreeWalkMode::PreOrder, |root, entry| {
        if entry.kind() == Some(git2::ObjectType::Blob) {
            paths.push(format!("{root}{}", entry.name().unwrap_or_default()));
        }
        TreeWalkResult::Ok
    })?;
    Ok(paths)
}

fn assert_clean(space: &Space) -> TestResult {
    let repository = repo(space)?;
    let mut options = git2::StatusOptions::new();
    options.include_untracked(true).recurse_untracked_dirs(true);
    let dirty: Vec<_> = repository
        .statuses(Some(&mut options))?
        .iter()
        .map(|entry| entry.path().map(str::to_owned))
        .collect();
    assert!(dirty.is_empty(), "unexpected status entries: {dirty:?}");
    Ok(())
}

fn assert_no_markers(root: &Path) -> TestResult {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_name() == ".git" {
            continue;
        }
        if path.is_dir() {
            assert_no_markers(&path)?;
        } else {
            let text = String::from_utf8_lossy(&fs::read(&path)?).into_owned();
            assert!(
                !text.contains("<<<<<<<") && !text.contains(">>>>>>>"),
                "conflict marker in {}",
                path.display()
            );
        }
    }
    Ok(())
}

fn assert_oid(oid: &Oid) {
    assert_eq!(oid.as_str().len(), 64, "{oid}");
    assert!(
        oid.as_str()
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "{oid}"
    );
}

fn op(space: &Space, oid: &Oid) -> TestResult<Op> {
    Ok(CommitMeta::read(space, oid)?.op)
}

const HUMAN: HistoryOptions = HistoryOptions {
    deletes_confirmed: false,
    clock: mrlstr_core::Clock::System,
};

#[test]
fn revert_round_trip_empty_diff() -> TestResult {
    let home = Home::new()?;
    let repository = repo(&home.space)?;
    let before = repository.head()?.peel_to_tree()?.id();
    let commits = count(&home.space)?;
    let (_, added) = home.add(home.list, &["One", "Two", "Three"])?;

    let result = history::revert_commit(&home.space, &added, &home.actor, &home.grant, &HUMAN)?;

    let after = repository.head()?.peel_to_tree()?;
    let diff =
        repository.diff_tree_to_tree(Some(&repository.find_tree(before)?), Some(&after), None)?;
    assert_eq!(diff.deltas().len(), 0, "pre-Batch tree equals HEAD tree");
    assert_eq!(count(&home.space)?, commits + 2, "history is kept");
    assert_clean(&home.space)?;
    let meta = CommitMeta::read(&home.space, &result.commits[0])?;
    assert_eq!(meta.op, Op::Revert);
    assert_eq!(meta.subject, "revert: add_items: 3 items in Reading");
    assert_eq!(meta.batch, result.batch);
    Ok(())
}

#[test]
fn history_restore_and_conflict() -> TestResult {
    let home = Home::new()?;
    let (first, snapshot) = home.add(home.list, &["Keep"])?;
    let (later, _) = home.add(home.list, &["Later"])?;
    list::rename(&home.space, home.list, "Books", &home.actor, &home.grant)?;

    // A renamed List is found by ULID and restored into its current slug.
    let restored = history::restore_list(
        &home.space,
        home.list,
        &snapshot,
        &home.actor,
        &home.grant,
        &HUMAN,
    )?;
    assert_eq!(restored.value.slug, "books");
    assert_eq!(restored.value.manifest.name, "Reading");
    assert_eq!(op(&home.space, &restored.commits[0])?, Op::RestoreList);
    let paths = head_paths(&home.space)?;
    assert!(paths.contains(&format!("lists/books/items/{}.md", first[0])));
    assert!(
        !paths
            .iter()
            .any(|path| path.contains(&later[0].to_string()))
    );
    assert!(!paths.iter().any(|path| path.starts_with("lists/reading/")));
    assert_clean(&home.space)?;

    // Restore rejects an Item ULID that now lives in another List.
    let other = create_list(&home.space, "Other", &home.actor, &home.grant)?;
    let space_id = home.space.id().ok_or("space id")?;
    item::move_to(
        &home.profile,
        ListRef {
            space_id,
            list_id: home.list,
        },
        ListRef {
            space_id,
            list_id: other,
        },
        &first,
        &home.actor,
        std::slice::from_ref(&home.grant),
    )?;
    let before = head(&home.space)?;
    let result = history::restore_list(
        &home.space,
        home.list,
        &snapshot,
        &home.actor,
        &home.grant,
        &HUMAN,
    );
    assert!(
        matches!(&result, Err(Error::Conflict { items, .. }) if items == &first),
        "{result:?}"
    );
    assert_eq!(head(&home.space)?, before);

    // A revert whose path changed since is a conflict naming the Item.
    let (edited, added) = home.add(other, &["Edit me"])?;
    let mut patch = mrlstr_core::ItemPatch::new(edited[0]);
    patch.title = Some("Edited".into());
    item::update(&home.space, other, vec![patch], &home.actor, &home.grant)?;
    let before = head(&home.space)?;
    let index_before = fs::read(home.space.root().join(".git").join("index"))?;
    let result = history::revert_commit(&home.space, &added, &home.actor, &home.grant, &HUMAN);
    assert!(
        matches!(&result, Err(Error::Conflict { items, .. }) if items == &edited),
        "{result:?}"
    );
    assert_eq!(head(&home.space)?, before);
    assert_eq!(
        fs::read(home.space.root().join(".git").join("index"))?,
        index_before
    );
    assert_clean(&home.space)?;
    assert_no_markers(home.space.root())?;
    Ok(())
}

struct TwoSpaces {
    home: Home,
    target: Space,
    target_grant: Grant,
    batch: Batch,
    moved: Ulid,
}

impl TwoSpaces {
    fn new() -> TestResult<Self> {
        let mut home = Home::new()?;
        let target = space::create(&mut home.profile, space_input("Work"), &home.actor)?.value;
        let target_grant =
            Grant::implicit_human(target.id().ok_or("target id")?, home.actor.identity())?;
        let target_list = create_list(&target, "Inbox", &home.actor, &target_grant)?;
        let (ids, _) = home.add(home.list, &["Travel"])?;
        let moved = item::move_to(
            &home.profile,
            ListRef {
                space_id: home.space.id().ok_or("space id")?,
                list_id: home.list,
            },
            ListRef {
                space_id: target.id().ok_or("target id")?,
                list_id: target_list,
            },
            &ids,
            &home.actor,
            &[home.grant.clone(), target_grant.clone()],
        )?;
        assert!(!moved.partial);
        Ok(Self {
            home,
            target,
            target_grant,
            batch: moved.batch,
            moved: ids[0],
        })
    }
}

#[test]
fn undo_spans_spaces_under_one_new_batch() -> TestResult {
    let fixture = TwoSpaces::new()?;
    let home = &fixture.home;
    let result = history::undo_batch(
        &home.profile,
        fixture.batch,
        &home.actor,
        &[home.grant.clone(), fixture.target_grant.clone()],
        &HUMAN,
    )?;
    assert!(!result.partial, "{:?}", result.failure);
    assert_eq!(result.commits.len(), 2);
    assert_ne!(result.batch, fixture.batch);
    for space in [&home.space, &fixture.target] {
        let id = space.id().ok_or("space id")?;
        let (_, oid) = result
            .commits
            .iter()
            .find(|(space_id, _)| *space_id == id)
            .ok_or("commit for space")?;
        let meta = CommitMeta::read(space, oid)?;
        assert_eq!(meta.op, Op::UndoBatch);
        assert_eq!(meta.batch, result.batch);
        assert_clean(space)?;
    }
    let moved = fixture.moved.to_string();
    assert!(
        head_paths(&home.space)?
            .iter()
            .any(|path| path.contains(&moved))
    );
    assert!(
        !head_paths(&fixture.target)?
            .iter()
            .any(|path| path.contains(&moved))
    );
    Ok(())
}

#[test]
fn undo_requires_a_grant_for_every_batch_space() -> TestResult {
    let fixture = TwoSpaces::new()?;
    let home = &fixture.home;
    let heads = (head(&home.space)?, head(&fixture.target)?);
    let result = history::undo_batch(
        &home.profile,
        fixture.batch,
        &home.actor,
        std::slice::from_ref(&home.grant),
        &HUMAN,
    );
    assert!(
        matches!(result, Err(Error::Permission { .. })),
        "{result:?}"
    );
    assert_eq!((head(&home.space)?, head(&fixture.target)?), heads);
    let unknown = history::undo_batch(
        &home.profile,
        Batch::new(),
        &home.actor,
        &[home.grant.clone(), fixture.target_grant.clone()],
        &HUMAN,
    );
    assert!(matches!(unknown, Err(Error::NotFound)), "{unknown:?}");
    Ok(())
}

#[test]
fn undo_conflict_in_one_space_publishes_nothing() -> TestResult {
    let fixture = TwoSpaces::new()?;
    let home = &fixture.home;
    // Edit the moved Item in the target, so undoing the copy conflicts there.
    let target_list = list::all(&fixture.target, &home.actor, &fixture.target_grant)?[0]
        .manifest
        .id;
    let mut patch = mrlstr_core::ItemPatch::new(fixture.moved);
    patch.title = Some("Changed".into());
    item::update(
        &fixture.target,
        target_list,
        vec![patch],
        &home.actor,
        &fixture.target_grant,
    )?;
    let heads = (head(&home.space)?, head(&fixture.target)?);
    let result = history::undo_batch(
        &home.profile,
        fixture.batch,
        &home.actor,
        &[home.grant.clone(), fixture.target_grant.clone()],
        &HUMAN,
    );
    assert!(
        matches!(&result, Err(Error::Conflict { items, .. }) if items == &[fixture.moved]),
        "{result:?}"
    );
    assert_eq!((head(&home.space)?, head(&fixture.target)?), heads);
    assert_no_markers(fixture.target.root())?;
    Ok(())
}

#[test]
fn merge_commits_are_rejected() -> TestResult {
    let home = Home::new()?;
    let (_, added) = home.add(home.list, &["One"])?;
    let repository = repo(&home.space)?;
    let head_commit = repository.head()?.peel_to_commit()?;
    let parent = head_commit.parent(0)?;
    let parent_oid = Oid::from_git(parent.id())?;
    let signature = git2::Signature::now("Alex", "alex@laptop")?;
    // Parents [parent, HEAD] with HEAD's tree keep the worktree clean and give
    // the merge a nonempty first-parent diff.
    let merge = repository.commit(
        None,
        &signature,
        &signature,
        "Merge external work",
        &head_commit.tree()?,
        &[&parent, &head_commit],
    )?;
    let branch = repository
        .find_reference("HEAD")?
        .symbolic_target()?
        .ok_or("HEAD on a branch")?
        .to_owned();
    repository.reference(&branch, merge, true, "test merge")?;
    let merge = Oid::from_git(merge)?;
    let result = history::revert_commit(&home.space, &merge, &home.actor, &home.grant, &HUMAN);
    assert!(
        matches!(&result, Err(Error::Validation(message)) if message.contains("merge")),
        "{result:?}"
    );
    let log = home.log(&HistoryQuery::default())?;
    assert!(log[0].is_merge);
    assert_eq!(log[0].oid, merge);
    assert_eq!(log[0].parents.len(), 2);
    assert_eq!(log[0].actor, None);
    // The walk follows first parents, so it skips the merged-in side.
    assert!(!log[1].is_merge);
    assert_eq!(log[1].oid, parent_oid);
    assert!(log.iter().all(|entry| entry.oid != added));
    Ok(())
}

#[test]
fn log_filters_by_list_and_item_and_read_permission() -> TestResult {
    let home = Home::new()?;
    let other = create_list(&home.space, "Other", &home.actor, &home.grant)?;
    let (reading, added) = home.add(home.list, &["Book"])?;
    let (_, other_added) = home.add(other, &["Thing"])?;
    let mut patch = mrlstr_core::ItemPatch::new(reading[0]);
    patch.title = Some("Novel".into());
    let updated = item::update(
        &home.space,
        home.list,
        vec![patch],
        &home.actor,
        &home.grant,
    )?
    .commits[0]
        .clone();
    let renamed =
        list::rename(&home.space, home.list, "Books", &home.actor, &home.grant)?.commits[0].clone();

    let all = home.log(&HistoryQuery::default())?;
    assert_eq!(all.len(), count(&home.space)?);
    assert_eq!(all[0].op, Some(Op::RenameList));
    assert_eq!(all[0].actor, Some(home.actor.identity()));
    assert!(all[0].when.ends_with('Z'));
    assert_eq!(all[0].author.email, "alex@laptop");

    let by_list = home.log(&HistoryQuery {
        list: Some(home.list),
        ..HistoryQuery::default()
    })?;
    let oids: Vec<&Oid> = by_list.iter().map(|entry| &entry.oid).collect();
    assert_eq!(oids[..3], [&renamed, &updated, &added]);
    assert_eq!(by_list.len(), 4, "plus create_list");
    assert!(!oids.contains(&&other_added));

    let by_item = home.log(&HistoryQuery {
        item: Some(reading[0]),
        ..HistoryQuery::default()
    })?;
    let oids: Vec<&Oid> = by_item.iter().map(|entry| &entry.oid).collect();
    assert_eq!(oids, [&renamed, &updated, &added]);

    let page = home.log(&HistoryQuery {
        limit: 1,
        before: Some(updated.clone()),
        ..HistoryQuery::default()
    })?;
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].oid, other_added);
    for limit in [0, history::MAX_LIMIT + 1] {
        let result = home.log(&HistoryQuery {
            limit,
            ..HistoryQuery::default()
        });
        assert!(matches!(result, Err(Error::Validation(_))), "{result:?}");
    }

    // An Agent that cannot read the Other List never sees its paths, and a
    // Commit touching only that List is omitted.
    let agent = common::agent();
    let grant = Grant::new(
        home.space.id().ok_or("space id")?,
        agent.identity(),
        GrantLevel::Read,
        vec![
            PathRule::new("**", RuleLevel::Read),
            PathRule::new("/lists/other", RuleLevel::None),
        ],
        false,
    )?;
    let seen = history::log(&home.space, &HistoryQuery::default(), &agent, &grant)?.entries;
    assert!(seen.iter().all(|entry| {
        entry
            .paths
            .iter()
            .all(|change| !change.path.starts_with("lists/other/"))
    }));
    assert!(!seen.iter().any(|entry| entry.oid == other_added));
    assert_eq!(seen.len(), all.len() - 2, "create Other and add to Other");
    let rename = seen
        .iter()
        .find(|entry| entry.oid == renamed)
        .ok_or("rename entry")?;
    assert!(
        rename
            .paths
            .iter()
            .any(|change| matches!(change.kind, ChangeKind::Renamed { .. }))
    );
    Ok(())
}

#[test]
fn oid_64_chars_end_to_end() -> TestResult {
    let fixture = TwoSpaces::new()?;
    let home = &fixture.home;
    let (_, added) = home.add(home.list, &["One"])?;
    let reverted = history::revert_commit(&home.space, &added, &home.actor, &home.grant, &HUMAN)?;
    reverted.commits.iter().for_each(assert_oid);
    let restored = history::restore_list(
        &home.space,
        home.list,
        &added,
        &home.actor,
        &home.grant,
        &HUMAN,
    )?;
    restored.commits.iter().for_each(assert_oid);
    let undone = history::undo_batch(
        &home.profile,
        fixture.batch,
        &home.actor,
        &[home.grant.clone(), fixture.target_grant.clone()],
        &HUMAN,
    )?;
    undone.commits.iter().for_each(|(_, oid)| assert_oid(oid));
    for entry in home.log(&HistoryQuery {
        limit: history::MAX_LIMIT,
        ..HistoryQuery::default()
    })? {
        assert_oid(&entry.oid);
        entry.parents.iter().for_each(assert_oid);
        assert_eq!(Oid::parse(entry.oid.as_str())?, entry.oid);
    }
    Ok(())
}

#[test]
fn undo_requires_own_batch_for_agents() -> TestResult {
    let home = Home::new()?;
    let agent = common::agent();
    let grant = home.agent_grant()?;
    let human_batch = item::add(
        &home.space,
        home.list,
        vec![input("Human")],
        &home.actor,
        &home.grant,
    )?
    .batch;
    let result = history::undo_batch(
        &home.profile,
        human_batch,
        &agent,
        std::slice::from_ref(&grant),
        &HUMAN,
    );
    assert!(matches!(result, Err(Error::NotFound)), "{result:?}");

    let own = item::add(&home.space, home.list, vec![input("Agent")], &agent, &grant)?;
    let unconfirmed = history::undo_batch(
        &home.profile,
        own.batch,
        &agent,
        std::slice::from_ref(&grant),
        &HUMAN,
    );
    assert!(
        matches!(unconfirmed, Err(Error::ConfirmationRequired { .. })),
        "{unconfirmed:?}"
    );
    let confirmed = history::undo_batch(
        &home.profile,
        own.batch,
        &agent,
        std::slice::from_ref(&grant),
        &HistoryOptions {
            deletes_confirmed: true,
            ..HistoryOptions::default()
        },
    )?;
    assert_eq!(confirmed.commits.len(), 1);
    let meta = CommitMeta::read(&home.space, &confirmed.commits[0].1)?;
    assert_eq!(meta.actor, agent.identity());
    assert_eq!(meta.op, Op::UndoBatch);

    // Membership is found in every Space, so undoing without the Grant is
    // refused rather than reported as an unknown Batch.
    let hidden = item::add(
        &home.space,
        home.list,
        vec![input("Hidden")],
        &agent,
        &grant,
    )?;
    let result = history::undo_batch(&home.profile, hidden.batch, &agent, &[], &HUMAN);
    assert!(
        matches!(result, Err(Error::Permission { .. })),
        "{result:?}"
    );

    // A human may undo any Batch, including an Agent's.
    let again = item::add(&home.space, home.list, vec![input("Again")], &agent, &grant)?;
    let by_human = history::undo_batch(
        &home.profile,
        again.batch,
        &home.actor,
        std::slice::from_ref(&home.grant),
        &HUMAN,
    )?;
    assert_eq!(by_human.commits.len(), 1);
    Ok(())
}

#[test]
fn history_writes_require_confirm_for_agent_deletions() -> TestResult {
    let home = Home::new()?;
    let agent = common::agent();
    let grant = home.agent_grant()?;
    let (_, snapshot) = home.add(home.list, &["Keep"])?;
    let (_, added) = home.add(home.list, &["Later"])?;
    let before = head(&home.space)?;

    let revert = history::revert_commit(&home.space, &added, &agent, &grant, &HUMAN);
    assert!(
        matches!(revert, Err(Error::ConfirmationRequired { .. })),
        "{revert:?}"
    );
    let restore = history::restore_list(&home.space, home.list, &snapshot, &agent, &grant, &HUMAN);
    assert!(
        matches!(restore, Err(Error::ConfirmationRequired { .. })),
        "{restore:?}"
    );
    assert_eq!(head(&home.space)?, before);
    assert_clean(&home.space)?;

    let confirmed = HistoryOptions {
        deletes_confirmed: true,
        ..HistoryOptions::default()
    };
    history::revert_commit(&home.space, &added, &agent, &grant, &confirmed)?;
    assert_ne!(head(&home.space)?, before);
    assert_clean(&home.space)?;

    // Grants of another Actor are refused before anything is read.
    let result = history::revert_commit(&home.space, &snapshot, &agent, &home.grant, &HUMAN);
    assert!(
        matches!(result, Err(Error::Permission { .. })),
        "{result:?}"
    );
    Ok(())
}

#[test]
fn restore_recreates_a_deleted_list_and_rejects_unknown_commits() -> TestResult {
    let home = Home::new()?;
    let (ids, snapshot) = home.add(home.list, &["Keep"])?;
    list::delete(&home.space, home.list, &home.actor, &home.grant)?;
    let restored = history::restore_list(
        &home.space,
        home.list,
        &snapshot,
        &home.actor,
        &home.grant,
        &HUMAN,
    )?;
    assert_eq!(restored.value.slug, "reading");
    assert!(head_paths(&home.space)?.contains(&format!("lists/reading/items/{}.md", ids[0])));
    assert_clean(&home.space)?;

    let unknown = Oid::parse(&"a".repeat(64))?;
    let result = history::restore_list(
        &home.space,
        home.list,
        &unknown,
        &home.actor,
        &home.grant,
        &HUMAN,
    );
    assert!(matches!(result, Err(Error::NotFound)), "{result:?}");
    let result = history::restore_list(
        &home.space,
        Ulid::generate(),
        &snapshot,
        &home.actor,
        &home.grant,
        &HUMAN,
    );
    assert!(matches!(result, Err(Error::NotFound)), "{result:?}");
    let unchanged = history::restore_list(
        &home.space,
        home.list,
        &snapshot,
        &home.actor,
        &home.grant,
        &HUMAN,
    );
    assert!(
        matches!(unchanged, Err(Error::Validation(_))),
        "{unchanged:?}"
    );
    Ok(())
}

fn options(deletes_confirmed: bool) -> HistoryOptions {
    HistoryOptions {
        deletes_confirmed,
        ..HistoryOptions::default()
    }
}

fn human_writer_commit(
    space: &Space,
    actor: &Actor,
    grant: &Grant,
    changes: Vec<FileChange>,
    batch: Batch,
) -> TestResult<Oid> {
    let result = Writer::new(space).commit(
        actor,
        grant,
        &CommitRequest::new(Op::UpdateItems, "update_items: test", changes).with_batch(batch),
    )?;
    Ok(result.commits[0].clone())
}

fn file(path: &str, bytes: impl Into<Vec<u8>>) -> FileChange {
    FileChange::Write {
        path: path.into(),
        bytes: bytes.into(),
    }
}

fn item_bytes(id: Ulid, title: &str) -> String {
    format!(
        "---\ncreated: \"2026-12-11T09:00:00Z\"\nid: \"{id}\"\nsort: \"a0\"\ntitle: \"{title}\"\n---\n"
    )
}

fn manifest_bytes(id: Ulid, name: &str) -> String {
    format!("format = 1\nid = \"{id}\"\nkind = \"checklist\"\nname = \"{name}\"\n")
}

fn write_grant(space: &Space, actor: &Actor, rules: Vec<PathRule>) -> TestResult<Grant> {
    Ok(Grant::new(
        space.id().ok_or("space id")?,
        actor.identity(),
        GrantLevel::Write,
        rules,
        false,
    )?)
}

/// Two Spaces without `confirm_deletes` and an Agent move between them.
struct AgentMove {
    _dir: tempfile::TempDir,
    profile: profile::Profile,
    agent: Actor,
    source: Space,
    target: Space,
    grants: [Grant; 2],
    batch: Batch,
    moved: Ulid,
}

impl AgentMove {
    fn new() -> TestResult<Self> {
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
            confirm_deletes: false,
            ..space_input(name)
        };
        let source = space::create(&mut profile, input("Home"), &human)?.value;
        let target = space::create(&mut profile, input("Work"), &human)?.value;
        let human_grant = |space: &Space| -> TestResult<Grant> {
            Ok(Grant::implicit_human(
                space.id().ok_or("space id")?,
                human.identity(),
            )?)
        };
        let from = create_list(&source, "Reading", &human, &human_grant(&source)?)?;
        let to = create_list(&target, "Inbox", &human, &human_grant(&target)?)?;
        let ids: Vec<Ulid> = item::add(
            &source,
            from,
            vec![input_item("Travel")],
            &human,
            &human_grant(&source)?,
        )?
        .value
        .iter()
        .map(|item| item.id)
        .collect();
        let agent = common::agent();
        let grants = [
            Grant::default_rules(
                source.id().ok_or("source id")?,
                agent.identity(),
                GrantLevel::Write,
            ),
            Grant::default_rules(
                target.id().ok_or("target id")?,
                agent.identity(),
                GrantLevel::Write,
            ),
        ];
        let moved = item::move_to(
            &profile,
            ListRef {
                space_id: source.id().ok_or("source id")?,
                list_id: from,
            },
            ListRef {
                space_id: target.id().ok_or("target id")?,
                list_id: to,
            },
            &ids,
            &agent,
            &grants,
        )?;
        assert!(!moved.partial);
        Ok(Self {
            _dir: dir,
            profile,
            agent,
            source,
            target,
            grants,
            batch: moved.batch,
            moved: ids[0],
        })
    }
}

fn input_item(title: &str) -> ItemInput {
    input(title)
}

#[test]
fn agent_undo_requires_grants_on_every_batch_space() -> TestResult {
    let fixture = AgentMove::new()?;
    let heads = (head(&fixture.source)?, head(&fixture.target)?);
    // Only the destination is granted: undoing just the copy would lose the
    // Item, so nothing is published and no Space is named.
    let result = history::undo_batch(
        &fixture.profile,
        fixture.batch,
        &fixture.agent,
        std::slice::from_ref(&fixture.grants[1]),
        &HUMAN,
    );
    assert!(
        matches!(&result, Err(Error::Permission { path, level: RuleLevel::None }) if path.is_empty()),
        "{result:?}"
    );
    assert_eq!((head(&fixture.source)?, head(&fixture.target)?), heads);

    let result = history::undo_batch(
        &fixture.profile,
        fixture.batch,
        &fixture.agent,
        &fixture.grants,
        &HUMAN,
    )?;
    assert!(!result.partial, "{:?}", result.failure);
    assert_eq!(result.commits.len(), 2);
    let moved = fixture.moved.to_string();
    assert!(
        head_paths(&fixture.source)?
            .iter()
            .any(|path| path.contains(&moved))
    );
    assert!(
        !head_paths(&fixture.target)?
            .iter()
            .any(|path| path.contains(&moved))
    );
    Ok(())
}

#[test]
fn undo_fails_closed_when_a_space_cannot_open() -> TestResult {
    let mut fixture = TwoSpaces::new()?;
    let actor = fixture.home.actor.clone();
    let broken = space::create(&mut fixture.home.profile, space_input("Broken"), &actor)?.value;
    fs::write(broken.root().join("_space.toml"), "not = [toml")?;
    let home = &fixture.home;
    let heads = (head(&home.space)?, head(&fixture.target)?);
    let result = history::undo_batch(
        &home.profile,
        fixture.batch,
        &home.actor,
        &[home.grant.clone(), fixture.target_grant.clone()],
        &HUMAN,
    );
    assert!(
        matches!(&result, Err(Error::Validation(message)) if message.contains("could not be opened")),
        "{result:?}"
    );
    assert_eq!((head(&home.space)?, head(&fixture.target)?), heads);
    Ok(())
}

#[test]
fn conflict_separates_item_ids_from_paths() -> TestResult {
    let home = Home::new()?;
    let set = |name: &str, note: &str| -> TestResult<Oid> {
        human_writer_commit(
            &home.space,
            &home.actor,
            &home.grant,
            vec![
                file("lists/reading/_list.toml", manifest_bytes(home.list, name)),
                file("context/k.md", format!("{note}\n")),
            ],
            Batch::new(),
        )
    };
    let first = set("X", "one")?;
    set("Y", "two")?;
    let result = history::revert_commit(&home.space, &first, &home.actor, &home.grant, &HUMAN);
    let Err(Error::Conflict { items, paths }) = result else {
        return Err(format!("expected Conflict, got {result:?}").into());
    };
    assert!(items.is_empty(), "{items:?}");
    assert_eq!(paths, ["context/k.md", "lists/reading/_list.toml"]);
    Ok(())
}

#[test]
fn batch_walk_stops_at_commits_older_than_the_batch() -> TestResult {
    let fixture = common::Fixture::initialized()?;
    let human = common::human();
    let grant = common::human_grant();
    let now = Ulid::generate().timestamp_ms();
    let three_days = 3 * 24 * 60 * 60 * 1000;
    for n in 0..300 {
        let old = Batch::from(Ulid::from_parts(now - three_days, n));
        human_writer_commit(
            &fixture.space,
            &human,
            &grant,
            vec![file("context/note.md", format!("old {n}\n"))],
            old,
        )?;
    }
    let batch = Batch::new();
    human_writer_commit(
        &fixture.space,
        &human,
        &grant,
        vec![file("context/note.md", "batch\n")],
        batch,
    )?;
    for n in 0..3 {
        human_writer_commit(
            &fixture.space,
            &human,
            &grant,
            vec![file("context/note.md", format!("new {n}\n"))],
            Batch::new(),
        )?;
    }
    let visited = history::batch_commits_visited(&fixture.space, batch)?;
    assert!(
        visited <= 5,
        "visited {visited} of {}",
        fixture.commit_count()?
    );
    Ok(())
}

#[test]
fn log_returns_a_cursor_when_the_examination_cap_is_hit() -> TestResult {
    let home = Home::new()?;
    let repository = repo(&home.space)?;
    let signature = git2::Signature::now("Alex", "alex@laptop")?;
    let branch = repository
        .find_reference("HEAD")?
        .symbolic_target()?
        .ok_or("HEAD on a branch")?
        .to_owned();
    // Empty Commits are cheap and never match a filter.
    for n in 0..history::MIN_EXAMINED + 20 {
        let parent = repository.head()?.peel_to_commit()?;
        let id = repository.commit(
            None,
            &signature,
            &signature,
            &format!("external {n}"),
            &parent.tree()?,
            &[&parent],
        )?;
        repository.reference(&branch, id, true, "test")?;
    }
    let query = HistoryQuery {
        item: Some(Ulid::generate()),
        limit: 1,
        ..HistoryQuery::default()
    };
    let page = history::log(&home.space, &query, &home.actor, &home.grant)?;
    assert_eq!(page.entries, []);
    let cursor = page.next_before.ok_or("cursor")?;
    let next = history::log(
        &home.space,
        &HistoryQuery {
            before: Some(cursor),
            ..query
        },
        &home.actor,
        &home.grant,
    )?;
    assert_eq!(next.entries, []);
    assert_eq!(next.next_before, None, "history exhausted");
    Ok(())
}

#[test]
fn restore_propagates_an_undecodable_historical_manifest() -> TestResult {
    let home = Home::new()?;
    // An external Commit with an undecodable manifest, then one restoring
    // HEAD's tree, so the worktree stays clean.
    let repository = repo(&home.space)?;
    let signature = git2::Signature::now("Alex", "alex@laptop")?;
    let original = repository.head()?.peel_to_commit()?;
    let blob = repository.blob(&[0xff, 0xfe, 0x00])?;
    let reading = original.tree()?.get_path(Path::new("lists/reading"))?.id();
    let mut reading_builder = repository.treebuilder(Some(&repository.find_tree(reading)?))?;
    reading_builder.insert("_list.toml", blob, 0o100_644)?;
    let reading_tree = reading_builder.write()?;
    let lists = original.tree()?.get_path(Path::new("lists"))?.id();
    let mut parent_builder = repository.treebuilder(Some(&repository.find_tree(lists)?))?;
    parent_builder.insert("reading", reading_tree, 0o040_000)?;
    let parent_tree = parent_builder.write()?;
    let mut root = repository.treebuilder(Some(&original.tree()?))?;
    root.insert("lists", parent_tree, 0o040_000)?;
    let corrupt_tree = repository.find_tree(root.write()?)?;
    let corrupt = repository.commit(
        None,
        &signature,
        &signature,
        "external corrupt",
        &corrupt_tree,
        &[&original],
    )?;
    let corrupt_commit = repository.find_commit(corrupt)?;
    let fixed = repository.commit(
        None,
        &signature,
        &signature,
        "external fix",
        &original.tree()?,
        &[&corrupt_commit],
    )?;
    let branch = repository
        .find_reference("HEAD")?
        .symbolic_target()?
        .ok_or("HEAD on a branch")?
        .to_owned();
    repository.reference(&branch, fixed, true, "test")?;
    let corrupt = Oid::from_git(corrupt)?;
    let result = history::restore_list(
        &home.space,
        home.list,
        &corrupt,
        &home.actor,
        &home.grant,
        &HUMAN,
    );
    assert!(
        matches!(&result, Err(error) if !matches!(error, Error::NotFound)),
        "{result:?}"
    );
    Ok(())
}

#[test]
fn unborn_head_is_validation_for_writes_and_empty_for_log() -> TestResult {
    let dir = tempfile::tempdir()?;
    mrlstr_core::repository::init(dir.path())?;
    fs::write(dir.path().join("_space.toml"), common::SPACE_TOML)?;
    let space = Space::open(dir.path())?;
    let actor = common::human();
    let grant = common::human_grant();
    let oid = Oid::parse(&"a".repeat(64))?;
    let revert = history::revert_commit(&space, &oid, &actor, &grant, &HUMAN);
    assert!(
        matches!(&revert, Err(Error::Validation(message)) if message == "space has no commits"),
        "{revert:?}"
    );
    let restore = history::restore_list(&space, Ulid::generate(), &oid, &actor, &grant, &HUMAN);
    assert!(
        matches!(&restore, Err(Error::Validation(message)) if message == "space has no commits"),
        "{restore:?}"
    );
    let page = history::log(&space, &HistoryQuery::default(), &actor, &grant)?;
    assert!(page.entries.is_empty() && page.next_before.is_none());
    Ok(())
}

#[test]
fn reverting_the_root_commit_is_refused_by_the_writer() -> TestResult {
    let home = Home::new()?;
    let root = home
        .log(&HistoryQuery {
            limit: history::MAX_LIMIT,
            ..HistoryQuery::default()
        })?
        .pop()
        .ok_or("root entry")?;
    assert_eq!(root.parents, []);
    let before = head(&home.space)?;
    let result = history::revert_commit(&home.space, &root.oid, &home.actor, &home.grant, &HUMAN);
    assert!(
        matches!(&result, Err(Error::Validation(message)) if message.contains("space manifest")),
        "{result:?}"
    );
    assert_eq!(head(&home.space)?, before);
    assert_clean(&home.space)?;
    Ok(())
}

#[test]
fn undo_partial_publication_reports_published_commits() -> TestResult {
    let fixture = TwoSpaces::new()?;
    let home = &fixture.home;
    let ids = (
        home.space.id().ok_or("space id")?,
        fixture.target.id().ok_or("target id")?,
    );
    // Spaces publish in ULID order; block the branch of the second one.
    let (first, second) = if ids.0 < ids.1 {
        (&home.space, &fixture.target)
    } else {
        (&fixture.target, &home.space)
    };
    let second_head = head(second)?;
    let lock = second.root().join(".git/refs/heads/main.lock");
    fs::write(&lock, "")?;
    let result = history::undo_batch(
        &home.profile,
        fixture.batch,
        &home.actor,
        &[home.grant.clone(), fixture.target_grant.clone()],
        &HUMAN,
    );
    fs::remove_file(lock)?;
    let result = result?;
    assert!(result.partial);
    assert!(matches!(
        result.failure.as_deref(),
        Some(Error::Repository(_))
    ));
    assert_eq!(result.commits.len(), 1);
    assert_eq!(result.commits[0].0, first.id().ok_or("first id")?);
    assert_eq!(result.commits[0].1.as_str(), head(first)?);
    assert_eq!(head(second)?, second_head);
    Ok(())
}

#[test]
fn undo_reverts_newest_first_within_a_space() -> TestResult {
    let home = Home::new()?;
    let batch = Batch::new();
    let id = Ulid::generate();
    let path = format!("lists/reading/items/{id}.md");
    for title in ["First", "Second"] {
        human_writer_commit(
            &home.space,
            &home.actor,
            &home.grant,
            vec![file(&path, item_bytes(id, title))],
            batch,
        )?;
    }
    let result = history::undo_batch(
        &home.profile,
        batch,
        &home.actor,
        std::slice::from_ref(&home.grant),
        &HUMAN,
    )?;
    assert!(!result.partial, "{:?}", result.failure);
    assert_eq!(result.commits.len(), 1);
    assert!(!head_paths(&home.space)?.contains(&path));
    assert_clean(&home.space)?;
    Ok(())
}

#[test]
fn double_revert_is_a_validation_no_op() -> TestResult {
    let home = Home::new()?;
    let (_, added) = home.add(home.list, &["Once"])?;
    history::revert_commit(&home.space, &added, &home.actor, &home.grant, &HUMAN)?;
    let before = head(&home.space)?;
    // The inverse is already applied, so a second revert has nothing to do.
    let again = history::revert_commit(&home.space, &added, &home.actor, &home.grant, &HUMAN);
    assert!(
        matches!(&again, Err(Error::Validation(message)) if message == "no changes to commit"),
        "{again:?}"
    );
    assert_eq!(head(&home.space)?, before);
    Ok(())
}

#[test]
fn restore_requires_read_on_the_list_manifest() -> TestResult {
    let home = Home::new()?;
    let (_, snapshot) = home.add(home.list, &["Keep"])?;
    home.add(home.list, &["Later"])?;
    let agent = common::agent();
    let grant = write_grant(
        &home.space,
        &agent,
        vec![
            PathRule::new("**", RuleLevel::Write),
            PathRule::new("_list.toml", RuleLevel::None),
        ],
    )?;
    let before = head(&home.space)?;
    let result = history::restore_list(
        &home.space,
        home.list,
        &snapshot,
        &agent,
        &grant,
        &options(true),
    );
    assert!(
        matches!(&result, Err(Error::Permission { path, .. }) if path == "lists/reading/_list.toml"),
        "{result:?}"
    );
    assert_eq!(head(&home.space)?, before);
    Ok(())
}

#[test]
fn revert_rejects_items_left_without_their_list() -> TestResult {
    let home = Home::new()?;
    let temp = list::create(
        &home.space,
        ListInput {
            completable: false,
            name: "Temp".into(),
            kind: Kind::Checklist,
            fields: vec![],
            commit_template: None,
        },
        &home.actor,
        &home.grant,
    )?;
    let (ids, _) = home.add(temp.value.manifest.id, &["Orphan"])?;
    let before = head(&home.space)?;
    let result = history::revert_commit(
        &home.space,
        &temp.commits[0],
        &home.actor,
        &home.grant,
        &HUMAN,
    );
    assert!(
        matches!(&result, Err(Error::Conflict { items, .. }) if items == &ids),
        "{result:?}"
    );
    assert_eq!(head(&home.space)?, before);
    Ok(())
}

#[test]
fn revert_rejects_duplicate_list_identities() -> TestResult {
    let home = Home::new()?;
    let (ids, _) = home.add(home.list, &["Book"])?;
    let first = list::rename(&home.space, home.list, "Books", &home.actor, &home.grant)?;
    list::rename(&home.space, home.list, "Library", &home.actor, &home.grant)?;
    let before = head(&home.space)?;
    let result = history::revert_commit(
        &home.space,
        &first.commits[0],
        &home.actor,
        &home.grant,
        &HUMAN,
    );
    let Err(Error::Conflict { items, paths }) = result else {
        return Err(format!("expected Conflict, got {result:?}").into());
    };
    assert_eq!(items, ids);
    assert!(
        paths.contains(&"lists/library/_list.toml".to_owned()),
        "{paths:?}"
    );
    assert!(
        paths.contains(&"lists/reading/_list.toml".to_owned()),
        "{paths:?}"
    );
    assert_eq!(head(&home.space)?, before);
    Ok(())
}

#[test]
fn denied_paths_stay_hidden_in_conflicts_and_log_filters() -> TestResult {
    let home = Home::new()?;
    let other = create_list(&home.space, "Other", &home.actor, &home.grant)?;
    let (readable, denied) = (Ulid::generate(), Ulid::generate());
    let other_path = format!("lists/other/items/{denied}.md");
    let both = human_writer_commit(
        &home.space,
        &home.actor,
        &home.grant,
        vec![
            file(
                &format!("lists/reading/items/{readable}.md"),
                item_bytes(readable, "Mine"),
            ),
            file(&other_path, item_bytes(denied, "Secret")),
        ],
        Batch::new(),
    )?;
    let mut patch = mrlstr_core::ItemPatch::new(denied);
    patch.title = Some("Edited".into());
    item::update(&home.space, other, vec![patch], &home.actor, &home.grant)?;
    let agent = common::agent();
    let grant = write_grant(
        &home.space,
        &agent,
        vec![
            PathRule::new("**", RuleLevel::Write),
            PathRule::new("/lists/other", RuleLevel::None),
        ],
    )?;
    let result = history::revert_commit(&home.space, &both, &agent, &grant, &options(true));
    let Err(Error::Conflict { items, paths }) = result else {
        return Err(format!("expected Conflict, got {result:?}").into());
    };
    assert!(items.is_empty(), "{items:?}");
    assert!(paths.is_empty(), "{paths:?}");

    let by_denied = history::log(
        &home.space,
        &HistoryQuery {
            item: Some(denied),
            ..HistoryQuery::default()
        },
        &agent,
        &grant,
    )?;
    assert!(by_denied.entries.is_empty(), "{:?}", by_denied.entries);
    let by_list = history::log(
        &home.space,
        &HistoryQuery {
            list: Some(other),
            ..HistoryQuery::default()
        },
        &agent,
        &grant,
    )?;
    assert!(by_list.entries.is_empty(), "{:?}", by_list.entries);
    Ok(())
}

#[test]
fn revert_respects_the_context_space_cap() -> TestResult {
    let home = Home::new()?;
    let value = "a".repeat(65_000);
    for n in 0..31 {
        context::set(
            &home.space,
            &format!("k{n}"),
            &value,
            None,
            &home.actor,
            &home.grant,
        )?;
    }
    let deleted = context::delete(&home.space, &["k0"], &home.actor, &home.grant)?;
    for n in 31..33 {
        context::set(
            &home.space,
            &format!("k{n}"),
            &value,
            None,
            &home.actor,
            &home.grant,
        )?;
    }
    let before = head(&home.space)?;
    let result = history::revert_commit(
        &home.space,
        &deleted.commits[0],
        &home.actor,
        &home.grant,
        &HUMAN,
    );
    assert!(
        matches!(&result, Err(Error::Validation(message)) if message.contains("2 MiB")),
        "{result:?}"
    );
    assert_eq!(head(&home.space)?, before);
    Ok(())
}

#[test]
fn reverting_a_list_rename_is_not_a_deletion() -> TestResult {
    let home = Home::new()?;
    home.add(home.list, &["Book"])?;
    let renamed = list::rename(&home.space, home.list, "Books", &home.actor, &home.grant)?;
    let agent = common::agent();
    let grant = write_grant(
        &home.space,
        &agent,
        vec![PathRule::new("**", RuleLevel::Write)],
    )?;
    let result = history::revert_commit(&home.space, &renamed.commits[0], &agent, &grant, &HUMAN)?;
    assert_eq!(op(&home.space, &result.commits[0])?, Op::Revert);
    assert!(
        head_paths(&home.space)?
            .iter()
            .any(|path| path == "lists/reading/_list.toml")
    );
    assert_clean(&home.space)?;
    Ok(())
}

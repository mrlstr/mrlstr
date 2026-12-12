//! History gates: log, revert Commit, undo Batch, restore List.
mod common;

use std::{fs, path::Path};

use common::TestResult;
use git2::{Repository, TreeWalkMode, TreeWalkResult};
use mrlstr_core::{
    Actor, Author, ChangeKind, CommitMeta, Error, Grant, GrantLevel, HistoryOptions, HistoryQuery,
    ItemInput, Kind, ListInput, ListRef, Oid, Op, PathRule, RuleLevel, Space, SpaceInput, history,
    item, list, profile, space,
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
        history::log(&self.space, query, &self.actor, &self.grant)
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
        matches!(&result, Err(Error::Conflict { items }) if items == &first),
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
        matches!(&result, Err(Error::Conflict { items }) if items == &edited),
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
    batch: mrlstr_core::Batch,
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
        mrlstr_core::Batch::new(),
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
        matches!(&result, Err(Error::Conflict { items }) if items == &[fixture.moved]),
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
    let seen = history::log(&home.space, &HistoryQuery::default(), &agent, &grant)?;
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

    // Without a Grant for the Space, an Agent cannot find even its own Batch.
    let hidden = item::add(
        &home.space,
        home.list,
        vec![input("Hidden")],
        &agent,
        &grant,
    )?;
    let result = history::undo_batch(&home.profile, hidden.batch, &agent, &[], &HUMAN);
    assert!(matches!(result, Err(Error::NotFound)), "{result:?}");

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

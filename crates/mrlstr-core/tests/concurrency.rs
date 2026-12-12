//! Concurrent CRUD writes in one or two Spaces serialize on the Space write
//! lock instead of failing with `HeadMoved`.
mod common;

use std::{
    collections::HashSet,
    sync::{Arc, Barrier, mpsc},
    thread,
    time::Duration,
};

use common::{Fixture, TestResult, human, human_grant};
use mrlstr_core::{
    Actor, Author, Error, Grant, ItemInput, ItemPatch, Kind, ListInput, ListRef, Op, Space,
    SpaceInput, item, list, profile, space,
};
use ulid::Ulid;

fn list_input(name: &str) -> ListInput {
    ListInput {
        completable: false,
        name: name.into(),
        kind: Kind::Checklist,
        fields: vec![],
        commit_template: None,
    }
}

fn titled(title: impl Into<String>) -> ItemInput {
    ItemInput {
        title: title.into(),
        ..ItemInput::default()
    }
}

fn create_list(fixture: &Fixture, name: &str) -> TestResult<Ulid> {
    Ok(
        list::create(&fixture.space, list_input(name), &human(), &human_grant())?
            .value
            .manifest
            .id,
    )
}

#[test]
fn concurrent_item_adds_serialize() -> TestResult {
    let fixture = Fixture::initialized()?;
    let list_id = create_list(&fixture, "Reading")?;
    let before = fixture.commit_count()?;
    let barrier = Barrier::new(8);
    let results: Vec<_> = thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|thread| {
                let (space, barrier) = (&fixture.space, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    item::add(
                        space,
                        list_id,
                        (0..5)
                            .map(|index| titled(format!("{thread}-{index}")))
                            .collect(),
                        &human(),
                        &human_grant(),
                    )
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("add does not panic"))
            .collect()
    });
    let mut added = vec![];
    for result in results {
        added.push(result?.value);
    }
    let all = item::all(&fixture.space, list_id, &human(), &human_grant())?;
    assert_eq!(all.len(), 40);
    let keys: HashSet<_> = all.iter().map(|item| item.sort.as_str()).collect();
    assert_eq!(keys.len(), 40, "every Item has its own sort key");
    let position = |id: Ulid| all.iter().position(|item| item.id == id);
    for batch in &added {
        let positions: Vec<_> = batch.iter().map(|item| position(item.id)).collect();
        let first = positions[0].ok_or("added Item missing")?;
        let expected: Vec<_> = (first..first + 5).map(Some).collect();
        assert_eq!(positions, expected, "each add is appended as one run");
    }
    assert_eq!(fixture.commit_count()?, before + 8);
    fixture.assert_clean()
}

#[test]
fn concurrent_list_creates_get_distinct_slugs() -> TestResult {
    let fixture = Fixture::initialized()?;
    let barrier = Barrier::new(4);
    let results: Vec<_> = thread::scope(|scope| {
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let (space, barrier) = (&fixture.space, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    list::create(space, list_input("Same"), &human(), &human_grant())
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("create does not panic"))
            .collect()
    });
    let mut slugs = vec![];
    for result in results {
        slugs.push(result?.value.slug);
    }
    slugs.sort();
    assert_eq!(slugs, ["same", "same-2", "same-3", "same-4"]);
    assert_eq!(
        list::all(&fixture.space, &human(), &human_grant())?.len(),
        4
    );
    fixture.assert_clean()
}

#[test]
fn concurrent_updates_do_not_lose_writes() -> TestResult {
    let fixture = Fixture::initialized()?;
    let list_id = create_list(&fixture, "Reading")?;
    let id = item::add(
        &fixture.space,
        list_id,
        vec![titled("start")],
        &human(),
        &human_grant(),
    )?
    .value[0]
        .id;
    let before = fixture.commit_count()?;
    let barrier = Barrier::new(2);
    let patch = |round: usize, title: bool| {
        let value = format!("{}-{round}", if title { "title" } else { "body" });
        ItemPatch {
            title: title.then(|| value.clone()),
            body: (!title).then(|| format!("{value}\n")),
            ..ItemPatch::new(id)
        }
    };
    let results: Vec<Result<(), Error>> = thread::scope(|scope| {
        let handles: Vec<_> = [true, false]
            .into_iter()
            .map(|title| {
                let (space, barrier, patch) = (&fixture.space, &barrier, &patch);
                scope.spawn(move || {
                    barrier.wait();
                    for round in 0..20 {
                        item::update(
                            space,
                            list_id,
                            vec![patch(round, title)],
                            &human(),
                            &human_grant(),
                        )?;
                    }
                    Ok(())
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("update does not panic"))
            .collect()
    });
    for result in results {
        result?;
    }
    // Each update rereads the Item under the lock, so neither thread's
    // stale copy can overwrite the other's Field.
    let item = item::get(&fixture.space, list_id, id, &human(), &human_grant())?;
    assert_eq!(item.title, "title-19");
    assert_eq!(item.body, "body-19\n");
    assert_eq!(fixture.commit_count()?, before + 40);
    fixture.assert_clean()
}

struct TwoSpaces {
    _dir: tempfile::TempDir,
    profile: profile::Profile,
    actor: Actor,
    spaces: [Space; 2],
    grants: [Grant; 2],
    lists: [ListRef; 2],
}

impl TwoSpaces {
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
        let mut create = |name: &str| -> TestResult<(Space, Grant, ListRef)> {
            let space = space::create(
                &mut profile,
                SpaceInput {
                    name: name.into(),
                    icon: String::new(),
                    color: String::new(),
                    confirm_deletes: true,
                },
                &actor,
            )?
            .value;
            let space_id = space.id().ok_or("space id")?;
            let grant = Grant::implicit_human(space_id, actor.identity())?;
            let list_id = list::create(&space, list_input(name), &actor, &grant)?
                .value
                .manifest
                .id;
            Ok((space, grant, ListRef { space_id, list_id }))
        };
        let (first, first_grant, first_list) = create("One")?;
        let (second, second_grant, second_list) = create("Two")?;
        Ok(Self {
            _dir: dir,
            profile,
            actor,
            spaces: [first, second],
            grants: [first_grant, second_grant],
            lists: [first_list, second_list],
        })
    }
}

#[test]
fn cross_space_moves_in_opposite_directions_do_not_deadlock() -> TestResult {
    let fixture = TwoSpaces::new()?;
    let [first, second] = &fixture.spaces;
    let a = item::add(
        first,
        fixture.lists[0].list_id,
        vec![titled("A")],
        &fixture.actor,
        &fixture.grants[0],
    )?
    .value[0]
        .id;
    let b = item::add(
        second,
        fixture.lists[1].list_id,
        vec![titled("B")],
        &fixture.actor,
        &fixture.grants[1],
    )?
    .value[0]
        .id;
    let fixture = Arc::new(fixture);
    let (done, finished) = mpsc::channel();
    // Item A starts in Space One and Item B in Space Two; each round moves
    // both to the other Space at the same time, so the threads always lock in
    // opposite directions.
    for (id, start) in [(a, 0_usize), (b, 1)] {
        let fixture = Arc::clone(&fixture);
        let done = done.clone();
        thread::spawn(move || {
            let outcome = (0..10).try_for_each(|round| {
                let from = fixture.lists[(start + round) % 2];
                let to = fixture.lists[(start + round + 1) % 2];
                let result = item::move_to(
                    &fixture.profile,
                    from,
                    to,
                    &[id],
                    &fixture.actor,
                    &fixture.grants,
                )
                .map_err(|error| format!("round {round}: {error:?}"))?;
                if result.partial {
                    return Err(format!("round {round}: partial move {result:?}"));
                }
                Ok(())
            });
            let _ = done.send(outcome);
        });
    }
    drop(done);
    for _ in 0..2 {
        match finished.recv_timeout(Duration::from_secs(30)) {
            Ok(outcome) => outcome?,
            Err(error) => panic!("cross-Space moves deadlocked or hung: {error}"),
        }
    }
    let count = |index: usize| -> TestResult<usize> {
        Ok(item::all(
            &fixture.spaces[index],
            fixture.lists[index].list_id,
            &fixture.actor,
            &fixture.grants[index],
        )?
        .len())
    };
    // Ten moves each return both Items to where they started.
    assert_eq!((count(0)?, count(1)?), (1, 1));
    Ok(())
}

#[test]
fn writer_without_lock_still_cas_fails() -> TestResult {
    let fixture = Fixture::initialized()?;
    let before = fixture.head()?;
    let prepared = Barrier::new(2);
    let (published, first_published) = mpsc::channel::<()>();
    let publish = |name: &str, hook: &dyn Fn()| {
        fixture.writer().with_before_publish(hook).commit(
            &human(),
            &human_grant(),
            &common::request(
                Op::CreateList,
                vec![common::write(
                    &format!("lists/{name}/_list.toml"),
                    common::LIST_TOML,
                )],
            ),
        )
    };
    // Both Writers read the same HEAD and write their Commit objects before
    // either moves the branch. The second then waits for the first to finish
    // publishing, so it meets a moved HEAD rather than the branch's ref lock,
    // which libgit2 reports as a plain repository error.
    let (first, second) = thread::scope(|scope| {
        let (prepared, publish) = (&prepared, &publish);
        let first = scope.spawn(move || {
            let result = publish("a", &|| {
                prepared.wait();
            });
            drop(published);
            result
        });
        let second = scope.spawn(move || {
            publish("b", &|| {
                prepared.wait();
                let _ = first_published.recv();
            })
        });
        (
            first.join().expect("commit does not panic"),
            second.join().expect("commit does not panic"),
        )
    });
    first?;
    assert!(
        matches!(&second, Err(Error::HeadMoved { expected: Some(expected), .. }) if expected.as_str() == before),
        "{second:?}"
    );
    assert_eq!(fixture.commit_count()?, 2);
    fixture.assert_clean()
}

#[test]
fn unborn_pin_rejects_an_external_initial_commit() -> TestResult {
    let dir = tempfile::tempdir()?;
    let repo = mrlstr_core::repository::init(dir.path())?;
    std::fs::write(dir.path().join("_space.toml"), common::SPACE_TOML)?;
    let space = Space::open(dir.path())?;
    // Another tool publishes the first Commit after core saw an unborn branch.
    let mut index = repo.index()?;
    index.add_path(std::path::Path::new("_space.toml"))?;
    index.write()?;
    let tree = repo.find_tree(index.write_tree()?)?;
    let signature = git2::Signature::now("Other", "other@laptop")?;
    repo.commit(Some("HEAD"), &signature, &signature, "external", &tree, &[])?;
    let result = mrlstr_core::Writer::new(&space)
        .with_expected_unborn()
        .commit(
            &human(),
            &human_grant(),
            &common::request(
                Op::CreateList,
                vec![common::write("lists/reading/_list.toml", common::LIST_TOML)],
            ),
        );
    assert!(
        matches!(
            &result,
            Err(Error::HeadMoved {
                expected: None,
                actual: Some(_)
            })
        ),
        "{result:?}"
    );
    Ok(())
}

/// Holds `space`'s write lock while `path` is replaced by `broken`, starts
/// `write` on another thread, then restores the file and releases the lock.
fn run_while_file_is_broken<T: Send>(
    space: &Space,
    path: &std::path::Path,
    broken: &str,
    write: impl FnOnce() -> T + Send,
) -> TestResult<T> {
    let original = std::fs::read(path)?;
    let lock = space.lock_writes()?;
    std::fs::write(path, broken)?;
    thread::scope(|scope| {
        let handle = scope.spawn(write);
        // Give the writer time to reach the lock; if it is slower, it only
        // sees the restored file and the test still holds.
        thread::sleep(Duration::from_millis(300));
        std::fs::write(path, &original)?;
        drop(lock);
        Ok(handle.join().expect("write does not panic"))
    })
}

#[test]
fn crud_reads_the_space_manifest_under_the_lock() -> TestResult {
    let fixture = Fixture::initialized()?;
    let result = run_while_file_is_broken(
        &fixture.space,
        &fixture.root().join("_space.toml"),
        "",
        || {
            list::create(
                &fixture.space,
                list_input("Waits"),
                &human(),
                &human_grant(),
            )
        },
    )?;
    assert_eq!(result?.value.slug, "waits");
    fixture.assert_clean()
}

#[test]
fn moves_scan_lists_under_the_lock() -> TestResult {
    let fixture = TwoSpaces::new()?;
    let [first, second] = &fixture.spaces;
    let id = item::add(
        first,
        fixture.lists[0].list_id,
        vec![titled("A")],
        &fixture.actor,
        &fixture.grants[0],
    )?
    .value[0]
        .id;
    let manifest = second.root().join("lists/two/_list.toml");
    let result = run_while_file_is_broken(second, &manifest, "", || {
        item::move_to(
            &fixture.profile,
            fixture.lists[0],
            fixture.lists[1],
            &[id],
            &fixture.actor,
            &fixture.grants,
        )
    })?;
    let result = result?;
    assert!(!result.partial, "{result:?}");
    assert!(result.copied.is_some() && result.deleted.is_some());
    Ok(())
}

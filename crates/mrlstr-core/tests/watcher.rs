//! Native notifications and deterministic debounce/concurrency seams.

use std::{
    fs,
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

use mrlstr_core::{
    Actor, Author, Grant, Index, ItemInput, Kind, ListInput, Profile, Space, SpaceInput, SyncMode,
    Watcher, WatcherConfig, WatcherEvent, item, list, profile, space,
};
use notify::{Event, EventKind, event::Flag};
use ulid::Ulid;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
const TIMEOUT: Duration = Duration::from_secs(5);

/// `FSEvents` coalesces and delays delivery by hundreds of milliseconds on
/// loaded runners, so a 20-file burst can straddle a 50 ms debounce window;
/// Linux and Windows deliver fast enough for the tighter window.
fn test_debounce() -> Duration {
    if cfg!(target_os = "macos") {
        Duration::from_millis(250)
    } else {
        Duration::from_millis(50)
    }
}

fn quiet_window() -> Duration {
    2 * test_debounce() + Duration::from_millis(500)
}

fn config() -> WatcherConfig {
    WatcherConfig {
        debounce: test_debounce(),
        spaces: vec![],
        ..WatcherConfig::default()
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    profile: Profile,
    space: Space,
    actor: Actor,
    grant: Grant,
    list: Ulid,
    item: Ulid,
    path: String,
    original: Vec<u8>,
    index: Arc<Mutex<Index>>,
}

impl Fixture {
    fn new() -> TestResult<Self> {
        let dir = tempfile::tempdir()?;
        let mut profile = profile::create(
            &dir.path().join("profile"),
            Author {
                name: "Watcher test".into(),
                email: "watcher@example.test".into(),
            },
        )?;
        let actor = Actor::human(profile.manifest());
        let space = space::create(
            &mut profile,
            SpaceInput {
                name: "Home".into(),
                icon: "home".into(),
                color: "blue".into(),
                confirm_deletes: true,
            },
            &actor,
        )?
        .value;
        let grant = Grant::implicit_human(space.id().ok_or("missing Space id")?, actor.identity())?;
        let list = list::create(
            &space,
            ListInput {
                completable: false,
                name: "Reading".into(),
                kind: Kind::Checklist,
                fields: vec![],
                commit_template: None,
            },
            &actor,
            &grant,
        )?
        .value
        .manifest
        .id;
        let item = item::add(
            &space,
            list,
            vec![ItemInput {
                title: "First".into(),
                ..ItemInput::default()
            }],
            &actor,
            &grant,
        )?
        .value[0]
            .id;
        let path = format!("lists/reading/items/{item}.md");
        let original = fs::read(space.root().join(&path))?;
        let mut index = Index::open_path(&dir.path().join("index.sqlite"))?;
        index.sync_space(&space)?;
        Ok(Self {
            dir,
            profile,
            space,
            actor,
            grant,
            list,
            item,
            path,
            original,
            index: Arc::new(Mutex::new(index)),
        })
    }

    fn watch(&self) -> TestResult<(Watcher, mpsc::Receiver<WatcherEvent>)> {
        let watcher = Watcher::start(&self.profile, Arc::clone(&self.index), config())?;
        let events = watcher.subscribe();
        Ok((watcher, events))
    }

    fn head(&self) -> TestResult<String> {
        Ok(git2::Repository::open(self.space.root())?
            .head()?
            .peel_to_commit()?
            .id()
            .to_string())
    }

    fn edit(&self, title: &str) -> TestResult {
        let bytes = String::from_utf8(self.original.clone())?.replace("First", title);
        fs::write(self.space.root().join(&self.path), bytes)?;
        Ok(())
    }

    fn title(&self) -> TestResult<String> {
        Ok(self
            .index
            .lock()
            .map_err(|_| "poisoned index")?
            .item(self.grant.space_id(), self.item)?
            .ok_or("missing Item")?
            .title)
    }

    fn touched(&self) -> Event {
        Event::new(EventKind::Modify(notify::event::ModifyKind::Any))
            .add_path(self.space.root().join(&self.path))
    }
}

#[test]
fn drop_while_index_locked_returns_immediately() -> TestResult {
    let fixture = Fixture::new()?;
    let (watcher, _) = fixture.watch()?;
    let guard = fixture.index.lock().map_err(|_| "poisoned index")?;
    watcher.inject(Ok(fixture.touched()));
    std::thread::sleep(test_debounce() + Duration::from_millis(100));
    let (done, completed) = mpsc::channel();
    let dropping = std::thread::spawn(move || {
        drop(watcher);
        let _ = done.send(());
    });
    let result = completed.recv_timeout(Duration::from_secs(1));
    drop(guard);
    dropping.join().map_err(|_| "drop panicked")?;
    result?;
    Ok(())
}

#[test]
fn stop_while_index_locked_does_not_deadlock() -> TestResult {
    let fixture = Fixture::new()?;
    let (watcher, _) = fixture.watch()?;
    let guard = fixture.index.lock().map_err(|_| "poisoned index")?;
    watcher.inject(Ok(fixture.touched()));
    std::thread::sleep(test_debounce() + Duration::from_millis(100));
    let (done, completed) = mpsc::channel();
    let stopping = std::thread::spawn(move || {
        let result = watcher.stop();
        let _ = done.send(result);
    });
    let result = completed.recv_timeout(Duration::from_secs(1));
    drop(guard);
    stopping.join().map_err(|_| "stop panicked")?;
    result??;
    Ok(())
}

#[test]
fn slow_subscribers_are_bounded_and_report_lag() -> TestResult {
    let fixture = Fixture::new()?;
    let watcher = Watcher::start(
        &fixture.profile,
        Arc::clone(&fixture.index),
        WatcherConfig {
            subscription_capacity: 2,
            ..config()
        },
    )?;
    let slow = watcher.subscribe();
    let fast = watcher.subscribe();
    for _ in 0..100 {
        watcher.inject(Ok(fixture.touched()));
        receive(&fast)?;
    }
    let queued: Vec<_> = slow.try_iter().collect();
    assert_eq!(queued.len(), 2);
    watcher.inject(Ok(fixture.touched()));
    assert_eq!(receive(&slow)?.dropped_since_last, 98);
    watcher.stop()?;
    Ok(())
}

#[test]
fn failures_remain_observable_without_subscribers_and_errors_report_lag() -> TestResult {
    let fixture = Fixture::new()?;
    let watcher = Watcher::start(
        &fixture.profile,
        Arc::clone(&fixture.index),
        WatcherConfig {
            subscription_capacity: 2,
            ..config()
        },
    )?;
    assert!(watcher.last_error().is_none());
    watcher.inject(Err(notify::Error::new(notify::ErrorKind::MaxFilesWatch)));
    assert!(matches!(
        watcher.last_error().as_deref(),
        Some(mrlstr_core::watcher::WatcherError::Notify(_))
    ));
    let errors = watcher.subscribe_errors();
    for _ in 0..100 {
        watcher.inject(Err(notify::Error::new(notify::ErrorKind::MaxFilesWatch)));
    }
    assert_eq!(errors.try_iter().count(), 2);
    watcher.inject(Err(notify::Error::new(notify::ErrorKind::MaxFilesWatch)));
    assert_eq!(errors.recv_timeout(TIMEOUT)?.dropped_since_last, 98);
    drop(errors);
    fs::write(fixture.space.root().join(&fixture.path), "broken")?;
    let events = watcher.subscribe_errors();
    watcher.inject(Ok(fixture.touched()));
    let failure = events.recv_timeout(TIMEOUT)?;
    assert!(matches!(
        failure.error.as_ref(),
        mrlstr_core::watcher::WatcherError::Core(_)
    ));
    assert!(Arc::ptr_eq(
        &failure.error,
        &watcher.last_error().ok_or("missing error")?
    ));
    watcher.stop()?;
    Ok(())
}

fn receive(events: &mpsc::Receiver<WatcherEvent>) -> TestResult<WatcherEvent> {
    Ok(events.recv_timeout(TIMEOUT)?)
}

/// Drain reports until the report channel has been silent for one quiet
/// window. The allowance covers one late native delivery plus its debounce,
/// so a notification that arrives near the end still flushes before the
/// drain gives up.
fn quiet_reports(events: &mpsc::Receiver<WatcherEvent>) -> Vec<WatcherEvent> {
    let mut reports = Vec::new();
    while let Ok(event) = events.recv_timeout(quiet_window()) {
        reports.push(event);
    }
    reports
}

#[test]
fn watcher_external_changes() -> TestResult {
    let fixture = Fixture::new()?;
    let head = fixture.head()?;
    let (watcher, events) = fixture.watch()?;
    fixture.edit("External")?;
    let changed = receive(&events)?;
    assert_eq!(changed.space_id, fixture.grant.space_id());
    assert!(changed.report.dirty_worktree);
    assert_eq!(changed.report.external_changes, vec![fixture.path.clone()]);
    assert_eq!(fixture.title()?, "External");
    assert_eq!(fixture.head()?, head);
    assert_eq!(quiet_reports(&events), []);
    fs::write(fixture.space.root().join(&fixture.path), &fixture.original)?;
    let restored = receive(&events)?;
    assert!(restored.generation > changed.generation);
    assert!(!restored.report.dirty_worktree);
    assert_eq!(restored.report.external_changes, Vec::<String>::new());
    assert_eq!(fixture.title()?, "First");
    assert_eq!(fixture.head()?, head);
    watcher.stop()?;
    Ok(())
}

#[test]
fn debounced_burst_reindexes_once_equal_to_rebuild() -> TestResult {
    let fixture = Fixture::new()?;
    let head = fixture.head()?;
    let (watcher, events) = fixture.watch()?;
    for n in 0..20 {
        let id = Ulid::generate();
        let bytes = String::from_utf8(fixture.original.clone())?
            .replace(&fixture.item.to_string(), &id.to_string())
            .replace("First", &format!("Burst {n}"));
        fs::write(
            fixture
                .space
                .root()
                .join(format!("lists/reading/items/{id}.md")),
            bytes,
        )?;
    }
    // Delayed FSEvents delivery can split the burst across two debounce
    // windows, so assert the converged index rather than an exact report
    // count: the first non-NoOp report (whichever sub-burst synced) must
    // match a fresh rebuild, and no further non-NoOp may arrive once the
    // writes have been quiet for a full window.
    let first = receive(&events)?;
    assert_ne!(first.report.mode, SyncMode::NoOp);
    assert_ne!(first.report.external_changes, Vec::<String>::new());
    // Let any late native delivery flush before judging convergence: a split
    // burst produces a second report that leaves the worktree dirty, which
    // the dirty byte capture projects as a Rebuild.
    let later = quiet_reports(&events);
    let mut index = fixture.index.lock().map_err(|_| "poisoned index")?;
    let observed = index.logical_rows()?;
    assert_eq!(
        index
            .items_in_list(fixture.grant.space_id(), fixture.list)?
            .len(),
        21
    );
    index.rebuild_space(&fixture.space)?;
    assert_eq!(observed, index.logical_rows()?);
    drop(index);
    // After convergence no report may change the index again: NoOp flushes
    // are harmless, and a dirty split burst legitimately resurfaces as a
    // Rebuild that observes the same rows.
    for event in later {
        assert!(matches!(
            event.report.mode,
            SyncMode::NoOp | SyncMode::Rebuild
        ));
    }
    assert_eq!(fixture.head()?, head);
    watcher.stop()?;
    Ok(())
}

#[test]
fn core_writes_do_not_reindex_twice() -> TestResult {
    let fixture = Fixture::new()?;
    let (watcher, events) = fixture.watch()?;
    let mut index = fixture.index.lock().map_err(|_| "poisoned index")?;
    let write = item::add(
        &fixture.space,
        fixture.list,
        vec![ItemInput {
            title: "Core".into(),
            ..ItemInput::default()
        }],
        &fixture.actor,
        &fixture.grant,
    )?;
    let report = index.after_write(&fixture.space, &write)?;
    assert_ne!(report.mode, SyncMode::NoOp);
    let head = fixture.head()?;
    let snapshot = index.logical_rows()?;
    drop(index);
    let observed = receive(&events)?;
    assert_eq!(observed.report.mode, SyncMode::NoOp);
    assert!(
        quiet_reports(&events)
            .iter()
            .all(|event| event.report.mode == SyncMode::NoOp)
    );
    assert_eq!(
        snapshot,
        fixture
            .index
            .lock()
            .map_err(|_| "poisoned index")?
            .logical_rows()?
    );
    assert_eq!(fixture.head()?, head);
    watcher.stop()?;
    Ok(())
}

#[test]
fn overflow_triggers_rescan() -> TestResult {
    let fixture = Fixture::new()?;
    let head = fixture.head()?;
    let (watcher, events) = fixture.watch()?;
    watcher.inject(Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)));
    assert_eq!(receive(&events)?.report.mode, SyncMode::Rebuild);
    let errors = watcher.subscribe_errors();
    watcher.inject(Err(notify::Error::new(notify::ErrorKind::MaxFilesWatch)));
    assert!(matches!(
        errors.recv_timeout(TIMEOUT)?.error.as_ref(),
        mrlstr_core::watcher::WatcherError::Notify(_)
    ));
    assert_eq!(receive(&events)?.report.mode, SyncMode::Rebuild);
    assert_eq!(fixture.head()?, head);
    watcher.stop()?;
    Ok(())
}

#[test]
fn head_change_triggers_sync() -> TestResult {
    let fixture = Fixture::new()?;
    let (watcher, events) = fixture.watch()?;
    // Only the branch ref changes: no managed-file event can mask a missing
    // HEAD/refs watch, and this bypasses both Writer and after_write.
    let repo = git2::Repository::open(fixture.space.root())?;
    let parent = repo.head()?.peel_to_commit()?;
    let signature = fixture.actor.signature(mrlstr_core::Clock::System)?;
    let oid = repo
        .commit(
            Some("HEAD"),
            &signature,
            &signature,
            "External commit",
            &parent.tree()?,
            &[&parent],
        )?
        .to_string();
    let event = receive(&events)?;
    assert!(matches!(event.report.mode, SyncMode::Incremental { .. }));
    let snapshot = fixture
        .index
        .lock()
        .map_err(|_| "poisoned index")?
        .logical_rows()?;
    assert_eq!(snapshot.tables["meta"][0]["head_oid"], oid);
    assert_eq!(fixture.head()?, oid);
    watcher.stop()?;
    Ok(())
}

#[test]
fn events_during_sync_are_not_dropped() -> TestResult {
    let fixture = Fixture::new()?;
    let head = fixture.head()?;
    let (started_tx, started_rx) = mpsc::sync_channel(0);
    let (resume_tx, resume_rx) = mpsc::sync_channel(0);
    let watcher = Watcher::start_with_hook(
        &fixture.profile,
        Arc::clone(&fixture.index),
        config(),
        move |_, generation| {
            if generation == 1 {
                started_tx.send(()).expect("start receiver");
                resume_rx.recv_timeout(TIMEOUT).expect("resume first sync");
            }
        },
    )?;
    let events = watcher.subscribe();
    fixture.edit("During one")?;
    started_rx.recv_timeout(TIMEOUT)?;
    fixture.edit("During two")?;
    watcher.inject(Ok(fixture.touched()));
    resume_tx.send(())?;
    let first = receive(&events)?;
    let next = receive(&events)?;
    assert_eq!(first.generation, 1);
    assert_eq!(next.generation, 2);
    // The second edit is also delivered natively, so its delayed notification
    // can legitimately flush once more; the index is already correct then.
    for event in quiet_reports(&events) {
        assert!(matches!(
            event.report.mode,
            SyncMode::NoOp | SyncMode::Rebuild
        ));
    }
    assert_eq!(fixture.title()?, "During two");
    assert_eq!(fixture.head()?, head);
    watcher.stop()?;
    Ok(())
}

#[test]
fn stop_joins_cleanly() -> TestResult {
    let fixture = Fixture::new()?;
    let head = fixture.head()?;
    let (watcher, events) = fixture.watch()?;
    watcher.inject(Ok(fixture.touched()));
    let started = Instant::now();
    watcher.stop()?;
    assert!(started.elapsed() < TIMEOUT);
    assert!(matches!(
        events.recv_timeout(TIMEOUT),
        Err(mpsc::RecvTimeoutError::Disconnected)
    ));
    assert_eq!(fixture.head()?, head);
    let (watcher, events) = fixture.watch()?;
    drop(watcher);
    assert!(matches!(
        events.recv_timeout(TIMEOUT),
        Err(mpsc::RecvTimeoutError::Disconnected)
    ));
    Ok(())
}

#[test]
fn ignored_paths_do_not_start_a_generation() -> TestResult {
    let fixture = Fixture::new()?;
    let head = fixture.head()?;
    let (watcher, events) = fixture.watch()?;
    for path in [
        ".git/index.lock",
        ".git/objects/aa/object",
        ".git/mrlstr-write.lock",
        ".git/refs/heads/main.lock",
    ] {
        watcher.inject(Ok(
            Event::new(EventKind::Any).add_path(fixture.space.root().join(path))
        ));
    }
    watcher.inject(Ok(Event::new(EventKind::Access(
        notify::event::AccessKind::Read,
    ))
    .add_path(fixture.space.root().join(&fixture.path))));
    watcher.inject(Ok(fixture.touched()));
    let event = receive(&events)?;
    assert_eq!(event.generation, 1);
    assert_eq!(event.report.mode, SyncMode::NoOp);
    assert_eq!(fixture.head()?, head);
    watcher.stop()?;
    Ok(())
}

#[test]
fn failed_external_parse_is_reported_and_repaired() -> TestResult {
    let fixture = Fixture::new()?;
    let head = fixture.head()?;
    let (watcher, events) = fixture.watch()?;
    let errors = watcher.subscribe_errors();
    fs::write(
        fixture.space.root().join(&fixture.path),
        b"invalid front matter",
    )?;
    let failure = errors.recv_timeout(TIMEOUT)?;
    assert_eq!(failure.space_id, fixture.space.id());
    assert!(matches!(
        failure.error.as_ref(),
        mrlstr_core::watcher::WatcherError::Core(mrlstr_core::Error::IndexParse { .. })
    ));
    assert_eq!(fixture.title()?, "First");
    fixture.edit("Repaired")?;
    let repaired = receive(&events)?;
    assert_eq!(repaired.generation, 2);
    assert_eq!(fixture.title()?, "Repaired");
    assert_eq!(fixture.head()?, head);
    watcher.stop()?;
    Ok(())
}

#[test]
fn unclassifiable_events_rescan_and_broadcast() -> TestResult {
    let fixture = Fixture::new()?;
    let head = fixture.head()?;
    let (watcher, events) = fixture.watch()?;
    let second = watcher.subscribe();
    for event in [
        Event::new(EventKind::Other).add_path(fixture.space.root().join(&fixture.path)),
        Event::new(EventKind::Any),
        Event::new(EventKind::Other).add_path(fixture.space.root().to_path_buf()),
    ] {
        watcher.inject(Ok(event));
        let report = receive(&events)?;
        assert_eq!(report.report.mode, SyncMode::Rebuild);
        assert_eq!(report, receive(&second)?);
    }
    assert_eq!(fixture.head()?, head);
    watcher.stop()?;
    Ok(())
}

#[test]
fn atomic_external_replacement_is_observed() -> TestResult {
    use std::io::Write as _;
    let fixture = Fixture::new()?;
    let head = fixture.head()?;
    let (watcher, events) = fixture.watch()?;
    let path = fixture.space.root().join(&fixture.path);
    let mut temporary = tempfile::NamedTempFile::new_in(path.parent().ok_or("missing parent")?)?;
    temporary.write_all(
        String::from_utf8(fixture.original.clone())?
            .replace("First", "Atomic")
            .as_bytes(),
    )?;
    temporary.persist(path)?;
    let report = receive(&events)?;
    assert_eq!(report.report.external_changes, vec![fixture.path.clone()]);
    assert_eq!(fixture.title()?, "Atomic");
    assert_eq!(fixture.head()?, head);
    watcher.stop()?;
    Ok(())
}

#[cfg(windows)]
#[test]
fn windows_drive_and_path_casing_match_watch_roots() -> TestResult {
    let fixture = Fixture::new()?;
    let head = fixture.head()?;
    let (watcher, events) = fixture.watch()?;
    let upper = std::path::PathBuf::from(
        fixture
            .space
            .root()
            .to_string_lossy()
            .trim_start_matches(r"\\?\")
            .to_uppercase(),
    );
    watcher.inject(Ok(Event::new(EventKind::Modify(
        notify::event::ModifyKind::Any,
    ))
    .add_path(upper.join(".GIT").join("HEAD"))));
    assert_eq!(receive(&events)?.report.mode, SyncMode::NoOp);
    watcher.inject(Ok(Event::new(EventKind::Modify(
        notify::event::ModifyKind::Any,
    ))
    .add_path(upper.join(fixture.path.to_uppercase()))));
    assert_eq!(receive(&events)?.report.mode, SyncMode::NoOp);
    assert_eq!(fixture.head()?, head);
    watcher.stop()?;
    Ok(())
}

#[test]
fn registered_spaces_have_independent_generations_and_selection() -> TestResult {
    let mut fixture = Fixture::new()?;
    let other = space::create(
        &mut fixture.profile,
        SpaceInput {
            name: "Work".into(),
            icon: "work".into(),
            color: "blue".into(),
            confirm_deletes: true,
        },
        &fixture.actor,
    )?
    .value;
    let other_id = other.id().ok_or("missing other id")?;
    let head = fixture.head()?;
    let other_head = git2::Repository::open(other.root())?
        .head()?
        .peel_to_commit()?
        .id();
    fixture
        .index
        .lock()
        .map_err(|_| "poisoned index")?
        .sync_space(&other)?;
    let (watcher, events) = fixture.watch()?;
    fixture.edit("Home edit")?;
    let path = other.root().join("_space.toml");
    fs::write(
        &path,
        fs::read_to_string(&path)?.replace("Work", "External work"),
    )?;
    let first = receive(&events)?;
    let second = receive(&events)?;
    assert_ne!(first.space_id, second.space_id);
    for event in [first, second] {
        assert_eq!(event.generation, 1);
        assert!(event.report.dirty_worktree);
        assert!(event.space_id == other_id || event.space_id == fixture.grant.space_id());
    }
    watcher.stop()?;
    let watcher = Watcher::start(
        &fixture.profile,
        Arc::clone(&fixture.index),
        WatcherConfig {
            spaces: vec![other_id],
            ..config()
        },
    )?;
    let events = watcher.subscribe();
    watcher.inject(Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)));
    assert_eq!(receive(&events)?.space_id, other_id);
    assert_eq!(quiet_reports(&events), []);
    watcher.stop()?;
    assert_eq!(fixture.head()?, head);
    assert_eq!(
        git2::Repository::open(other.root())?
            .head()?
            .peel_to_commit()?
            .id(),
        other_head
    );
    Ok(())
}

#[test]
fn selected_space_skips_unreadable_candidates_but_all_is_strict() -> TestResult {
    let mut fixture = Fixture::new()?;
    fixture.profile.update(|manifest| {
        manifest.spaces.push(mrlstr_core::SpaceReference {
            name: "Broken".into(),
            slug: "broken".into(),
            path: "broken".into(),
        });
        Ok(())
    })?;
    assert!(fixture.watch().is_err());
    let watcher = Watcher::start(
        &fixture.profile,
        Arc::clone(&fixture.index),
        WatcherConfig {
            spaces: vec![fixture.grant.space_id()],
            ..config()
        },
    )?;
    watcher.stop()?;
    let missing = Ulid::generate();
    let error = Watcher::start(
        &fixture.profile,
        Arc::clone(&fixture.index),
        WatcherConfig {
            spaces: vec![missing],
            ..config()
        },
    )
    .expect_err("missing selection");
    assert!(error.to_string().contains(&missing.to_string()));
    Ok(())
}

#[test]
fn linked_worktree_common_ref_change_updates_head_metadata() -> TestResult {
    let fixture = Fixture::new()?;
    let main = fixture.dir.path().join("main-repository");
    fs::rename(fixture.space.root(), &main)?;
    let repo = git2::Repository::open(&main)?;
    repo.worktree("linked", fixture.space.root(), None)?;
    let linked = git2::Repository::open(fixture.space.root())?;
    assert_ne!(linked.path(), linked.commondir());
    let (watcher, events) = fixture.watch()?;
    let parent = repo.head()?.peel_to_commit()?;
    let signature = fixture.actor.signature(mrlstr_core::Clock::System)?;
    let oid = repo.commit(
        None,
        &signature,
        &signature,
        "External shared ref",
        &parent.tree()?,
        &[&parent],
    )?;
    repo.find_reference("refs/heads/linked")?
        .set_target(oid, "external update")?;
    let event = receive(&events)?;
    assert!(matches!(event.report.mode, SyncMode::Incremental { .. }));
    let snapshot = fixture
        .index
        .lock()
        .map_err(|_| "poisoned index")?
        .logical_rows()?;
    assert_eq!(snapshot.tables["meta"][0]["head_oid"], oid.to_string());
    watcher.stop()?;
    Ok(())
}

#[test]
fn unstage_index_replacement_clears_external_changes() -> TestResult {
    let fixture = Fixture::new()?;
    let repo = git2::Repository::open(fixture.space.root())?;
    fixture.edit("Staged")?;
    let mut git_index = repo.index()?;
    git_index.add_path(std::path::Path::new(&fixture.path))?;
    git_index.write()?;
    fs::write(fixture.space.root().join(&fixture.path), &fixture.original)?;
    let (watcher, events) = fixture.watch()?;
    watcher.inject(Ok(fixture.touched()));
    assert!(receive(&events)?.report.dirty_worktree);
    git_index.read_tree(&repo.head()?.peel_to_tree()?)?;
    git_index.write()?;
    let restored = receive(&events)?;
    assert!(!restored.report.dirty_worktree);
    assert_eq!(restored.report.external_changes, Vec::<String>::new());
    watcher.stop()?;
    Ok(())
}

#[test]
fn restoring_last_tracked_unmanaged_path_clears_external_changes() -> TestResult {
    let fixture = Fixture::new()?;
    let repo = git2::Repository::open(fixture.space.root())?;
    let readme = fixture.space.root().join("README.md");
    fs::write(&readme, "Original\n")?;
    let mut git_index = repo.index()?;
    git_index.add_path(std::path::Path::new("README.md"))?;
    let tree = repo.find_tree(git_index.write_tree()?)?;
    let parent = repo.head()?.peel_to_commit()?;
    let signature = fixture.actor.signature(mrlstr_core::Clock::System)?;
    repo.commit(
        Some("HEAD"),
        &signature,
        &signature,
        "Track README",
        &tree,
        &[&parent],
    )?;
    git_index.write()?;
    fs::write(&readme, "External\n")?;
    fixture.edit("External")?;
    let (watcher, events) = fixture.watch()?;
    watcher.inject(Ok(fixture.touched()));
    assert_eq!(receive(&events)?.report.external_changes.len(), 2);
    fs::write(fixture.space.root().join(&fixture.path), &fixture.original)?;
    assert_eq!(receive(&events)?.report.external_changes, vec!["README.md"]);
    fs::write(&readme, "Original\n")?;
    let restored = receive(&events)?;
    assert!(!restored.report.dirty_worktree);
    assert_eq!(restored.report.external_changes, Vec::<String>::new());
    watcher.stop()?;
    Ok(())
}

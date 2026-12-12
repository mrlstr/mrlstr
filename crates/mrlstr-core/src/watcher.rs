//! Debounced Space projections; filesystem notifications never create Commits.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard, mpsc},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};
use ulid::Ulid;

use crate::{Index, Profile, Space, SyncReport};

/// Native watching, synchronization, or worker lifecycle failure.
#[derive(Debug, thiserror::Error)]
pub enum WatcherError {
    /// A native watch could not be installed or its event stream failed.
    #[error("filesystem watcher failed: {0}")]
    Notify(#[from] notify::Error),
    /// A Space or its disposable projection could not be read.
    #[error(transparent)]
    Core(#[from] crate::Error),
    /// The worker could not be spawned.
    #[error("watcher thread could not start: {0}")]
    Spawn(#[source] std::io::Error),
    /// A panic invalidated the shared index.
    #[error("watcher index mutex is poisoned")]
    IndexPoisoned,
    /// A worker callback or the worker itself panicked.
    #[error("watcher thread panicked")]
    Panicked,
}

/// Selection and quiet period for a watcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatcherConfig {
    /// Reset on every relevant event; defaults to the draft 100 ms.
    pub debounce: Duration,
    /// Empty selects all Spaces currently registered in the Profile.
    pub spaces: Vec<Ulid>,
}

impl Default for WatcherConfig {
    fn default() -> Self {
        Self {
            debounce: Duration::from_millis(100),
            spaces: Vec::new(),
        }
    }
}

/// A completed flush, including unchanged core-write notifications.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatcherEvent {
    /// Space whose projection was checked.
    pub space_id: Ulid,
    /// Index strategy and current external state.
    pub report: SyncReport,
    /// Per-Space flush number, starting at one; failed flushes also count.
    pub generation: u64,
}

/// A recoverable stream or projection failure; later edits can repair the files.
#[derive(Debug, Clone)]
pub struct WatcherFailure {
    /// None means a native event could not be attributed to one Space.
    pub space_id: Option<Ulid>,
    /// Failure with its original source chain.
    pub error: Arc<WatcherError>,
}

#[derive(Debug)]
struct Location {
    id: Ulid,
    root: PathBuf,
    git: PathBuf,
}

#[derive(Debug, Clone, Copy)]
struct Pending {
    touched: Instant,
    rebuild: bool,
}

#[derive(Debug, Default)]
struct State {
    pending: BTreeMap<Ulid, Pending>,
    subscribers: Vec<mpsc::Sender<WatcherEvent>>,
    errors: Vec<mpsc::Sender<WatcherFailure>>,
    stopped: bool,
}

#[derive(Debug, Default)]
struct Inbox {
    state: Mutex<State>,
    ready: Condvar,
}

impl Inbox {
    fn lock(&self) -> MutexGuard<'_, State> {
        // No user code runs under this lock; unlike the index it holds no
        // transactional data that could be partially mutated by a panic.
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn receive(&self, locations: &[Location], event: notify::Result<Event>) {
        let mut state = self.lock();
        if state.stopped {
            return;
        }
        let mut affected = BTreeMap::new();
        match event {
            Ok(event) if event.need_rescan() => {
                for location in locations {
                    affected.insert(location.id, true);
                }
            }
            Ok(event) => {
                if matches!(event.kind, EventKind::Access(_)) {
                    return;
                }
                if event.paths.is_empty() {
                    for location in locations {
                        affected.insert(location.id, true);
                    }
                }
                for path in &event.paths {
                    // ReadDirectoryChangesW reports directory timestamp writes
                    // lazily when our scan closes its handle. Child events carry
                    // the real changes; keep directory renames/removals/creates.
                    #[cfg(windows)]
                    if matches!(event.kind, EventKind::Modify(kind)
                        if !matches!(kind, notify::event::ModifyKind::Name(_)))
                        && path.is_dir()
                    {
                        continue;
                    }
                    let mut classified = false;
                    for location in locations {
                        match classify(location, path) {
                            Classification::Touched | Classification::HeadChange => {
                                let rebuild =
                                    matches!(event.kind, EventKind::Other | EventKind::Any);
                                *affected.entry(location.id).or_insert(false) |= rebuild;
                                classified = true;
                            }
                            Classification::Unclassifiable => {
                                affected.insert(location.id, true);
                                classified = true;
                            }
                            Classification::Ignored => classified = true,
                            Classification::Outside => {}
                        }
                    }
                    if !classified {
                        for location in locations {
                            affected.insert(location.id, true);
                        }
                    }
                }
            }
            Err(error) => {
                // Native loss (including MaxFilesWatch) cannot safely identify
                // all affected paths, even when it carries one example path.
                for location in locations {
                    affected.insert(location.id, true);
                }
                let failure = WatcherFailure {
                    space_id: None,
                    error: Arc::new(error.into()),
                };
                state
                    .errors
                    .retain(|sender| sender.send(failure.clone()).is_ok());
            }
        }
        let now = Instant::now();
        for (id, rebuild) in affected {
            let pending = state.pending.entry(id).or_insert(Pending {
                touched: now,
                rebuild,
            });
            pending.touched = now;
            pending.rebuild |= rebuild;
        }
        self.ready.notify_one();
    }
}

/// A native watch set and its joined, single projection worker.
///
/// The Space selection is a startup snapshot. Restart after changing Profile
/// registration. Drop stops and joins too; use [`Self::stop`] to observe panics.
#[derive(Debug)]
#[must_use]
pub struct Watcher {
    native: Option<RecommendedWatcher>,
    worker: Option<JoinHandle<()>>,
    inbox: Arc<Inbox>,
    locations: Arc<Vec<Location>>,
}

impl Watcher {
    /// Watch registered Space roots recursively, including Git HEAD and branches.
    ///
    /// # Errors
    /// Returns native watch/setup failures, invalid Profile/Space errors,
    /// [`WatcherError::Spawn`], or `NotFound` for an unregistered selected id.
    pub fn start(
        profile: &Profile,
        index: Arc<Mutex<Index>>,
        config: WatcherConfig,
    ) -> Result<Self, WatcherError> {
        Self::start_with_hook(profile, index, config, |_, _| {})
    }

    /// Start with a callback under the index lock, immediately before each sync.
    ///
    /// This deterministic concurrency seam must not reenter the shared index.
    ///
    /// # Errors
    /// As [`Self::start`].
    #[doc(hidden)]
    pub fn start_with_hook(
        profile: &Profile,
        index: Arc<Mutex<Index>>,
        config: WatcherConfig,
        on_sync: impl FnMut(Ulid, u64) + Send + 'static,
    ) -> Result<Self, WatcherError> {
        let WatcherConfig {
            debounce,
            spaces: selected,
        } = config;
        profile.manifest().validate_paths(&profile.paths().data)?;
        let mut spaces = BTreeMap::new();
        let mut locations = Vec::new();
        for reference in &profile.manifest().spaces {
            let space = Space::open(&profile.paths().data.join(&reference.path))?;
            let id = space.id().ok_or_else(|| {
                crate::Error::Validation("cannot watch an unsupported Space format".into())
            })?;
            if !selected.is_empty() && !selected.contains(&id) {
                continue;
            }
            let repository = git2::Repository::open(space.root()).map_err(crate::Error::from)?;
            locations.push(Location {
                id,
                root: normalize(space.root()),
                git: normalize(
                    &repository
                        .path()
                        .canonicalize()
                        .map_err(crate::Error::from)?,
                ),
            });
            spaces.insert(id, space);
        }
        if selected.into_iter().any(|id| !spaces.contains_key(&id)) {
            return Err(crate::Error::NotFound.into());
        }
        let locations = Arc::new(locations);
        let inbox = Arc::new(Inbox::default());
        let events = Arc::clone(&inbox);
        let roots = Arc::clone(&locations);
        let mut native = notify::recommended_watcher(move |event| events.receive(&roots, event))?;
        for space in spaces.values() {
            native.watch(space.root(), RecursiveMode::Recursive)?;
            let repository = git2::Repository::open(space.root()).map_err(crate::Error::from)?;
            if !repository.path().starts_with(space.root()) {
                native.watch(repository.path(), RecursiveMode::Recursive)?;
            }
        }
        let shared = Arc::clone(&inbox);
        let worker = thread::Builder::new()
            .name("mrlstr-watcher".into())
            .spawn(move || run(&shared, &spaces, &index, debounce, on_sync))
            .map_err(WatcherError::Spawn)?;
        Ok(Self {
            native: Some(native),
            worker: Some(worker),
            inbox,
            locations,
        })
    }

    /// Receive future successful flushes; subscribing never consumes another client's events.
    pub fn subscribe(&self) -> mpsc::Receiver<WatcherEvent> {
        let (sender, receiver) = mpsc::channel();
        self.inbox.lock().subscribers.push(sender);
        receiver
    }

    /// Receive future failures without stopping observation of subsequent repairs.
    pub fn subscribe_errors(&self) -> mpsc::Receiver<WatcherFailure> {
        let (sender, receiver) = mpsc::channel();
        self.inbox.lock().errors.push(sender);
        receiver
    }

    /// Feed the same classifier/debouncer used by the native backend.
    #[doc(hidden)]
    pub fn inject(&self, event: notify::Result<Event>) {
        self.inbox.receive(&self.locations, event);
    }

    /// Cancel pending flushes, finish an in-flight sync, release watches, and join.
    ///
    /// Do not hold the shared index mutex when calling this or dropping a watcher.
    ///
    /// # Errors
    /// Returns [`WatcherError::Panicked`] if the worker panicked.
    pub fn stop(mut self) -> Result<(), WatcherError> {
        self.shutdown()
    }

    fn shutdown(&mut self) -> Result<(), WatcherError> {
        self.inbox.lock().stopped = true;
        self.inbox.ready.notify_one();
        self.native.take();
        if let Some(worker) = self.worker.take() {
            worker.join().map_err(|_| WatcherError::Panicked)?;
        }
        let mut state = self.inbox.lock();
        state.subscribers.clear();
        state.errors.clear();
        Ok(())
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        // Explicit stop exposes a worker panic; Drop must not double-panic.
        let _ = self.shutdown();
    }
}

fn run(
    inbox: &Inbox,
    spaces: &BTreeMap<Ulid, Space>,
    index: &Mutex<Index>,
    debounce: Duration,
    mut on_sync: impl FnMut(Ulid, u64),
) {
    let mut generations = BTreeMap::<Ulid, u64>::new();
    loop {
        let (id, pending) = {
            let mut state = inbox.lock();
            loop {
                if state.stopped {
                    return;
                }
                let next = state
                    .pending
                    .iter()
                    .min_by_key(|(_, pending)| pending.touched);
                if let Some((&id, &pending)) = next {
                    let remaining = debounce.saturating_sub(pending.touched.elapsed());
                    if remaining.is_zero() {
                        state.pending.remove(&id);
                        break (id, pending);
                    }
                    state = inbox
                        .ready
                        .wait_timeout(state, remaining)
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .0;
                } else {
                    state = inbox
                        .ready
                        .wait(state)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
            }
        };
        let generation = generations.entry(id).or_default();
        *generation = generation.saturating_add(1);
        // Remove the pending entry BEFORE syncing, never afterwards: callbacks
        // during projection create a new quiet window instead of being lost.
        let result = index
            .lock()
            .map_err(|_| WatcherError::IndexPoisoned)
            .and_then(|mut index| {
                on_sync(id, *generation);
                let space = spaces.get(&id).ok_or(crate::Error::NotFound)?;
                if pending.rebuild {
                    index.rebuild_space(space)
                } else {
                    index.sync_space(space)
                }
                .map_err(WatcherError::from)
            });
        let mut state = inbox.lock();
        match result {
            Ok(report) => {
                let event = WatcherEvent {
                    space_id: id,
                    report,
                    generation: *generation,
                };
                state
                    .subscribers
                    .retain(|sender| sender.send(event.clone()).is_ok());
            }
            Err(error) => {
                let failure = WatcherFailure {
                    space_id: Some(id),
                    error: Arc::new(error),
                };
                state
                    .errors
                    .retain(|sender| sender.send(failure.clone()).is_ok());
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Classification {
    Touched,
    HeadChange,
    Unclassifiable,
    Ignored,
    Outside,
}

fn classify(location: &Location, path: &Path) -> Classification {
    let path = normalize(path);
    if let Ok(relative) = path.strip_prefix(&location.git) {
        let name = relative.to_string_lossy().replace('\\', "/");
        return if name.eq_ignore_ascii_case("HEAD")
            || name == "packed-refs"
            || (name.starts_with("refs/heads/")
                && !relative
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("lock")))
            || name == "refs/heads"
        {
            Classification::HeadChange
        } else {
            Classification::Ignored
        };
    }
    let Ok(relative) = path.strip_prefix(&location.root) else {
        return Classification::Outside;
    };
    if relative.as_os_str().is_empty() {
        return Classification::Unclassifiable;
    }
    let name = relative.to_string_lossy().replace('\\', "/");
    let first = name.split('/').next().unwrap_or_default();
    if first.eq_ignore_ascii_case("_space.toml")
        || first.eq_ignore_ascii_case("lists")
        || first.eq_ignore_ascii_case("context")
    {
        Classification::Touched
    } else {
        Classification::Ignored
    }
}

fn normalize(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        // Deleted and renamed paths cannot be canonicalized. Normalize the
        // canonical root and event spelling lexically, including verbatim drives.
        PathBuf::from(
            path.to_string_lossy()
                .trim_start_matches(r"\\?\")
                .to_ascii_lowercase(),
        )
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

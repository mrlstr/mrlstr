//! Debounced Space projections; filesystem notifications never create Commits.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard, TryLockError, mpsc},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};
use ulid::Ulid;

use crate::{Index, Profile, Space, SyncReport, index::is_managed_root};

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
    /// Maximum queued events per subscription; defaults to 64 (minimum one).
    pub subscription_capacity: usize,
}

impl Default for WatcherConfig {
    fn default() -> Self {
        Self {
            debounce: Duration::from_millis(100),
            spaces: Vec::new(),
            subscription_capacity: 64,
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
    /// New events dropped since the previous successful delivery to this subscriber.
    pub dropped_since_last: u64,
}

/// A recoverable stream or projection failure; later edits can repair the files.
#[derive(Debug, Clone)]
pub struct WatcherFailure {
    /// None means a native event could not be attributed to one Space.
    pub space_id: Option<Ulid>,
    /// Failure with its original source chain.
    pub error: Arc<WatcherError>,
    /// Failures dropped since the previous successful delivery to this subscriber.
    pub dropped_since_last: u64,
}

#[derive(Debug)]
struct Location {
    id: Ulid,
    root: PathBuf,
    git: PathBuf,
    common: PathBuf,
}

#[derive(Debug, Clone, Copy)]
struct Pending {
    touched: Instant,
    rebuild: bool,
}

#[derive(Debug)]
struct Subscriber<T> {
    sender: mpsc::SyncSender<T>,
    dropped: u64,
}

impl<T> Subscriber<T> {
    fn send(&mut self, event: T) -> bool {
        match self.sender.try_send(event) {
            Ok(()) => {
                self.dropped = 0;
                true
            }
            Err(mpsc::TrySendError::Full(_)) => {
                self.dropped = self.dropped.saturating_add(1);
                true
            }
            Err(mpsc::TrySendError::Disconnected(_)) => false,
        }
    }
}

#[derive(Debug, Default)]
struct State {
    pending: BTreeMap<Ulid, Pending>,
    subscribers: Vec<Subscriber<WatcherEvent>>,
    errors: Vec<Subscriber<WatcherFailure>>,
    stopped: bool,
}

#[derive(Debug, Default)]
struct Inbox {
    state: Mutex<State>,
    last_error: Mutex<Option<Arc<WatcherError>>>,
    ready: Condvar,
}

impl Inbox {
    fn fail(&self, state: &mut State, failure: &WatcherFailure) {
        *self
            .last_error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(&failure.error));
        state.errors.retain_mut(|subscriber| {
            let mut event = failure.clone();
            event.dropped_since_last = subscriber.dropped;
            subscriber.send(event)
        });
    }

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
                        match classify(location, path, event.kind) {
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
                    dropped_since_last: 0,
                };
                self.fail(&mut state, &failure);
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

/// A native watch set and its single projection worker.
///
/// The Space selection is a startup snapshot. Restart after changing Profile
/// registration. Drop requests cancellation without joining; use [`Self::stop`]
/// to wait for completion and observe panics.
#[derive(Debug)]
#[must_use]
pub struct Watcher {
    native: Option<RecommendedWatcher>,
    worker: Option<JoinHandle<()>>,
    inbox: Arc<Inbox>,
    locations: Arc<Vec<Location>>,
    subscription_capacity: usize,
}

impl Watcher {
    /// Watch registered Space roots recursively, including Git HEAD and branches.
    ///
    /// # Errors
    /// Returns native watch/setup failures, invalid Profile/Space errors,
    /// [`WatcherError::Spawn`], or Validation listing selected ids not found.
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
            subscription_capacity,
        } = config;
        profile.manifest().validate_paths(&profile.paths().data)?;
        let mut spaces = BTreeMap::new();
        let mut locations = Vec::new();
        for reference in &profile.manifest().spaces {
            let candidate =
                Space::open(&profile.paths().data.join(&reference.path)).and_then(|space| {
                    let id = space.id().ok_or_else(|| {
                        crate::Error::Validation("cannot watch an unsupported Space format".into())
                    })?;
                    Ok((space, id))
                });
            let (space, id) = match candidate {
                Ok(candidate) => candidate,
                Err(_) if !selected.is_empty() => continue,
                Err(error) => return Err(error.into()),
            };
            if !selected.is_empty() && !selected.contains(&id) {
                continue;
            }
            let repository = git2::Repository::open(space.root()).map_err(crate::Error::from)?;
            locations.push(Location {
                id,
                root: normalize(space.root()),
                common: normalize(
                    &repository
                        .commondir()
                        .canonicalize()
                        .map_err(crate::Error::from)?,
                ),
                git: normalize(
                    &repository
                        .path()
                        .canonicalize()
                        .map_err(crate::Error::from)?,
                ),
            });
            spaces.insert(id, space);
        }
        let missing: BTreeSet<_> = selected
            .into_iter()
            .filter(|id| !spaces.contains_key(id))
            .collect();
        if !missing.is_empty() {
            return Err(crate::Error::Validation(format!(
                "selected Spaces not found: {}",
                missing
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
            .into());
        }
        let locations = Arc::new(locations);
        let inbox = Arc::new(Inbox::default());
        let events = Arc::clone(&inbox);
        let roots = Arc::clone(&locations);
        let mut native = notify::recommended_watcher(move |event| events.receive(&roots, event))?;
        let mut watched = BTreeSet::new();
        for location in locations.iter() {
            native.watch(&location.root, RecursiveMode::Recursive)?;
            for git in [&location.git, &location.common] {
                if !git.starts_with(&location.root) && watched.insert(git.clone()) {
                    native.watch(git, RecursiveMode::Recursive)?;
                }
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
            subscription_capacity: subscription_capacity.max(1),
        })
    }

    /// Receive future successful flushes; subscribing never consumes another client's events.
    pub fn subscribe(&self) -> mpsc::Receiver<WatcherEvent> {
        let (sender, receiver) = mpsc::sync_channel(self.subscription_capacity);
        self.inbox
            .lock()
            .subscribers
            .push(Subscriber { sender, dropped: 0 });
        receiver
    }

    /// Receive future failures without stopping observation of subsequent repairs.
    pub fn subscribe_errors(&self) -> mpsc::Receiver<WatcherFailure> {
        let (sender, receiver) = mpsc::sync_channel(self.subscription_capacity);
        self.inbox
            .lock()
            .errors
            .push(Subscriber { sender, dropped: 0 });
        receiver
    }

    /// Most recent failure, retained even without an error subscriber.
    ///
    /// Successful synchronization does not clear this diagnostic.
    pub fn last_error(&self) -> Option<Arc<WatcherError>> {
        self.inbox
            .last_error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Feed the same classifier/debouncer used by the native backend.
    #[doc(hidden)]
    pub fn inject(&self, event: notify::Result<Event>) {
        self.inbox.receive(&self.locations, event);
    }

    /// Cancel pending flushes, finish an in-flight sync, release watches, and join.
    ///
    /// Call outside callbacks and release the shared index mutex first. Unlike Drop,
    /// this waits for an in-flight synchronization (including its callback).
    ///
    /// # Errors
    /// Returns [`WatcherError::Panicked`] if the worker panicked.
    pub fn stop(mut self) -> Result<(), WatcherError> {
        self.shutdown()
    }

    fn cancel(&mut self) {
        let mut state = self.inbox.lock();
        state.stopped = true;
        state.pending.clear();
        state.subscribers.clear();
        state.errors.clear();
        self.inbox.ready.notify_one();
        drop(state);
        self.native.take();
    }

    fn shutdown(&mut self) -> Result<(), WatcherError> {
        self.cancel();
        if let Some(worker) = self.worker.take() {
            worker.join().map_err(|_| WatcherError::Panicked)?;
        }
        Ok(())
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        // Joining here could wait on a lock or callback owned by the dropping thread.
        self.cancel();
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
        let acquired = loop {
            if inbox.lock().stopped {
                return;
            }
            match index.try_lock() {
                Ok(guard) => break Ok(guard),
                Err(TryLockError::Poisoned(_)) => break Err(WatcherError::IndexPoisoned),
                Err(TryLockError::WouldBlock) => thread::sleep(Duration::from_millis(5)),
            }
        };
        let result = acquired.and_then(|mut index| {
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
                    dropped_since_last: 0,
                };
                state.subscribers.retain_mut(|subscriber| {
                    let mut event = event.clone();
                    event.dropped_since_last = subscriber.dropped;
                    subscriber.send(event)
                });
            }
            Err(error) => {
                let failure = WatcherFailure {
                    space_id: Some(id),
                    error: Arc::new(error),
                    dropped_since_last: 0,
                };
                inbox.fail(&mut state, &failure);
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

fn classify(location: &Location, path: &Path, kind: EventKind) -> Classification {
    let path = normalize(path);
    for git in [&location.git, &location.common] {
        let Ok(relative) = path.strip_prefix(git) else {
            continue;
        };
        let name = relative.to_string_lossy().replace('\\', "/");
        if name == "index" && git == &location.git {
            return if matches!(
                kind,
                EventKind::Create(_) | EventKind::Modify(notify::event::ModifyKind::Name(_))
            ) {
                Classification::Touched
            } else {
                Classification::Ignored
            };
        }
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
    match name.split('/').next().unwrap_or_default() {
        first if is_managed_root(first) => Classification::Touched,
        first if first.eq_ignore_ascii_case(".git") => Classification::Ignored,
        // Tracked unmanaged files affect external state too. Untracked junk
        // costs a status scan but is discarded by the index's clean fast path.
        _ => Classification::Touched,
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

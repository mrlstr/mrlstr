//! Loopback Streamable HTTP server: `serve_http`, the layers in front of
//! rmcp, the discovery file, and the single-instance lock.
//!
//! The listener binds `127.0.0.1` only; `serve_http` refuses every other
//! address before touching the filesystem. One process serves Agents at a
//! time: `~/.mrlstr/mcp.lock` is held for the life of the [`ServerHandle`]
//! and never deleted. `~/.mrlstr/mcp.json` advertises the URL after the
//! listener is bound and is deleted on a clean [`ServerHandle::stop`]; the
//! port itself lives in `grants.db` so a clean stop never loses it.

mod guard;
mod limits;

use std::{
    fmt,
    fs::File,
    future::IntoFuture as _,
    io::Write as _,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::{Arc, Weak},
    time::Duration,
};

use axum::{Router, http::header::AUTHORIZATION, routing::any};
use mrlstr_core::{Error, agents::Agents, profile::Profile};
use serde::Serialize;
use tokio::{net::TcpListener, sync::oneshot, task::JoinHandle};
use tower_http::sensitive_headers::SetSensitiveRequestHeadersLayer;

pub use guard::Limits;
use guard::Shared;

/// Largest accepted request body, enforced while the body streams in.
pub const BODY_CAP: usize = 1024 * 1024;
/// Discovery file name under the state root (`~/.mrlstr`).
pub const DISCOVERY_FILE: &str = "mcp.json";
/// Single-instance lock file name under the state root; never deleted.
pub const LOCK_FILE: &str = "mcp.lock";
/// Discovery file format version.
pub const DISCOVERY_VERSION: u32 = 1;
/// How long `stop` waits for in-flight requests before abandoning them.
const STOP_GRACE: Duration = Duration::from_secs(5);

/// A running loopback MCP server. Dropping it stops the server; only
/// [`ServerHandle::stop`] also deletes the discovery file.
///
/// `mcp.lock` is shared with every in-flight handler and verification job,
/// so it is released only when the last of them has finished, even when
/// `stop` gives up waiting or the handle is dropped mid-request.
pub struct ServerHandle {
    url: String,
    port: u16,
    discovery: PathBuf,
    agents: Arc<Agents>,
    shared: Arc<Shared>,
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<std::io::Result<()>>>,
    ticker: Option<JoinHandle<()>>,
    _profile: Arc<Profile>,
}

impl ServerHandle {
    /// The advertised URL, `http://127.0.0.1:<port>/mcp`.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The bound port.
    pub const fn port(&self) -> u16 {
        self.port
    }

    /// Stop accepting connections, end every rmcp session, drain in-flight
    /// requests for up to five seconds, clear the verification cache, and
    /// delete the discovery file.
    ///
    /// # Errors
    /// Filesystem errors from deleting the discovery file; a server task
    /// that failed to accept reports its I/O error.
    pub async fn stop(mut self) -> Result<(), Error> {
        let result = self.shutdown().await;
        self.agents.clear_cache();
        match std::fs::remove_file(&self.discovery) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        result
    }

    /// Write every buffered Audit Event now instead of at the next tick.
    #[doc(hidden)]
    pub async fn flush_audit(&self) {
        self.shared.flush_audit(true).await;
    }

    async fn shutdown(&mut self) -> Result<(), Error> {
        self.agents.clear_revoke_hook();
        self.shared.cancel_sessions();
        if let Some(sender) = self.shutdown.take() {
            let _ = sender.send(());
        }
        if let Some(ticker) = self.ticker.take() {
            ticker.abort();
            let _ = ticker.await;
        }
        self.shared.flush_audit(true).await;
        let Some(task) = self.task.take() else {
            return Ok(());
        };
        let abort = task.abort_handle();
        match tokio::time::timeout(STOP_GRACE, task).await {
            Ok(Ok(result)) => Ok(result?),
            Ok(Err(_)) => Ok(()),
            Err(_) => {
                abort.abort();
                Ok(())
            }
        }
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.agents.clear_revoke_hook();
        self.shared.cancel_sessions();
        if let Some(sender) = self.shutdown.take() {
            let _ = sender.send(());
        }
        if let Some(ticker) = self.ticker.take() {
            ticker.abort();
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
        self.agents.clear_cache();
    }
}

impl fmt::Debug for ServerHandle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ServerHandle")
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

/// Take `mcp.lock` for the Profile's state root without binding anything,
/// so a caller can decide between serving and observing before it opens
/// `grants.db`. Pass the result to [`serve_http_locked`].
///
/// # Errors
/// [`Error::Io`] with kind `WouldBlock` when another instance holds the
/// lock; filesystem errors otherwise.
pub fn try_lock(profile: &Profile) -> Result<McpLock, Error> {
    let root = state_root(profile)?;
    create_private_dir(&root)?;
    Ok(McpLock(take_lock(&root)?))
}

/// The held `mcp.lock`; dropping it releases the lock.
#[derive(Debug)]
pub struct McpLock(File);

/// [`serve_http`] with a lock already taken by [`try_lock`].
///
/// # Errors
/// As [`serve_http`], except that the lock cannot fail.
pub async fn serve_http_locked(
    profile: Arc<Profile>,
    agents: Arc<Agents>,
    bind: SocketAddr,
    lock: McpLock,
) -> Result<ServerHandle, Error> {
    serve_inner(profile, agents, bind, Limits::default(), Some(lock.0)).await
}

/// Serve one Profile's Agents over loopback Streamable HTTP.///
/// `bind` must be `127.0.0.1`; port 0 reuses the port recorded in
/// `grants.db` when it is still free, else a fresh one, and records the
/// result. The returned handle holds `mcp.lock`; a second caller in the
/// same state root gets `Error::Io` with kind `WouldBlock` and nothing is
/// bound or written.
///
/// # Errors
/// [`Error::Validation`] for any address but `127.0.0.1`; [`Error::Io`]
/// with kind `WouldBlock` when another instance holds the lock; filesystem,
/// bind, and SQLite errors.
pub async fn serve_http(
    profile: Arc<Profile>,
    agents: Arc<Agents>,
    bind: SocketAddr,
) -> Result<ServerHandle, Error> {
    serve_http_with(profile, agents, bind, Limits::default()).await
}

/// [`serve_http`] with explicit limits; a test seam for the timing knobs.
#[doc(hidden)]
pub async fn serve_http_with(
    profile: Arc<Profile>,
    agents: Arc<Agents>,
    bind: SocketAddr,
    limits: Limits,
) -> Result<ServerHandle, Error> {
    serve_inner(profile, agents, bind, limits, None).await
}

async fn serve_inner(
    profile: Arc<Profile>,
    agents: Arc<Agents>,
    bind: SocketAddr,
    limits: Limits,
    held: Option<File>,
) -> Result<ServerHandle, Error> {
    if bind.ip() != IpAddr::V4(Ipv4Addr::LOCALHOST) {
        return Err(Error::Validation(
            "the MCP server binds 127.0.0.1 only".into(),
        ));
    }
    let root = state_root(&profile)?;
    let profile_name = profile
        .paths()
        .data
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| Error::Validation("profile directory needs a name".into()))?
        .to_owned();
    create_private_dir(&root)?;
    let lock = Arc::new(match held {
        Some(file) => file,
        None => take_lock(&root)?,
    });
    let recorded = if bind.port() == 0 {
        agents.port()?
    } else {
        None
    };
    let listener = bind_listener(bind.port(), recorded).await?;
    let port = listener.local_addr()?.port();
    agents.set_port(port)?;
    let url = format!("http://127.0.0.1:{port}/mcp");
    let context = Arc::new(crate::Context {
        profile: Arc::clone(&profile),
        agents: Arc::clone(&agents),
        profile_name: profile_name.clone(),
        lock: Some(Arc::clone(&lock)),
    });
    let shared = Arc::new(Shared::new(
        context,
        port,
        limits,
        lock,
        tokio::runtime::Handle::current(),
    ));
    // Weak, so the hook never keeps the lock alive after the server is gone.
    let hooked: Weak<Shared> = Arc::downgrade(&shared);
    agents.on_revoke(move |agent| {
        if let Some(shared) = hooked.upgrade() {
            shared.revoke_agent(agent);
        }
    });
    let router = Router::new()
        .route("/mcp", any(guard::handle))
        .with_state(Arc::clone(&shared))
        .layer(SetSensitiveRequestHeadersLayer::new([AUTHORIZATION]));
    let (sender, receiver) = oneshot::channel();
    let task = tokio::spawn(
        axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                let _ = receiver.await;
            })
            .into_future(),
    );
    let ticking = Arc::clone(&shared);
    let ticker = tokio::spawn(async move {
        loop {
            tokio::time::sleep(guard::AUDIT_FLUSH).await;
            ticking.flush_audit(true).await;
        }
    });
    let mut handle = ServerHandle {
        url,
        port,
        discovery: root.join(DISCOVERY_FILE),
        agents,
        shared,
        shutdown: Some(sender),
        task: Some(task),
        ticker: Some(ticker),
        _profile: profile,
    };
    if let Err(error) = write_discovery(&root, &handle.url, &profile_name) {
        let _ = handle.shutdown().await;
        return Err(error);
    }
    Ok(handle)
}

fn state_root(profile: &Profile) -> Result<PathBuf, Error> {
    profile
        .paths()
        .state
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| Error::Validation("private state needs a parent".into()))
}

fn take_lock(root: &Path) -> Result<File, Error> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options.open(root.join(LOCK_FILE))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => Err(Error::Io(std::io::Error::new(
            std::io::ErrorKind::WouldBlock,
            "another Mr. Lister window serves Agents",
        ))),
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

async fn bind_listener(requested: u16, recorded: Option<u16>) -> Result<TcpListener, Error> {
    let first = if requested == 0 {
        recorded.unwrap_or(0)
    } else {
        requested
    };
    match TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), first)).await {
        Ok(listener) => Ok(listener),
        // The recorded port is a preference, not a requirement.
        Err(_) if requested == 0 && first != 0 => {
            Ok(TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).await?)
        }
        Err(error) => Err(error.into()),
    }
}

#[derive(Serialize)]
struct Discovery<'a> {
    url: &'a str,
    profile: &'a str,
    version: u32,
}

/// Write `mcp.json` atomically: temporary file in the same directory
/// (0600 on Unix), fsync, rename over any stale copy.
fn write_discovery(root: &Path, url: &str, profile: &str) -> Result<(), Error> {
    let body = serde_json::to_string(&Discovery {
        url,
        profile,
        version: DISCOVERY_VERSION,
    })?;
    let mut temporary = tempfile::NamedTempFile::new_in(root)?;
    temporary.write_all(body.as_bytes())?;
    temporary.as_file().sync_all()?;
    temporary
        .persist(root.join(DISCOVERY_FILE))
        .map_err(|error| Error::Io(error.error))?;
    Ok(())
}

fn create_private_dir(path: &Path) -> Result<(), Error> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        match std::fs::DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(path)?;
    Ok(())
}

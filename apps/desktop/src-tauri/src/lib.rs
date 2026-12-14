//! Mr. Lister desktop shell: the in-process MCP server and the Agents page
//! IPC, twelve thin commands into core with the human Actor.

mod agents_page;
mod commands;
mod logging;

use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Arc,
};

pub use agents_page::{
    AgentView, AppState, AuditView, GrantView, IpcError, PairingRequestView, ServerStatus,
    SpaceView, locate_profile, open_profile,
};
pub use commands::{COMMANDS, MUTATING};
use mrlstr_core::{Error, agents};
use tauri::Manager as _;

/// The Profile this window launched with, or why none could be opened.
pub type Launch = Result<Arc<AppState>, IpcError>;

const LOOPBACK: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);

/// Open the launch Profile and try to serve it. A window that cannot take
/// `mcp.lock` still opens, as an observer that disables mutating commands.
///
/// # Errors
/// [`IpcError`] when no Profile can be located or opened, or the server fails
/// for any reason but a held lock.
pub fn launch(args: impl Iterator<Item = String>) -> Launch {
    let path = locate_profile(args)?;
    let profile = Arc::new(open_profile(&path)?);
    // Taking mcp.lock decides the mode before grants.db is touched, so an
    // observer never creates, migrates, or writes the serving window's store.
    let lock = match mrlstr_mcp::try_lock(&profile) {
        Ok(lock) => Some(lock),
        Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => None,
        Err(error) => return Err(error.into()),
    };
    let Some(lock) = lock else {
        let agents = Arc::new(agents::open_read_only(&profile)?);
        return Ok(Arc::new(AppState::new(profile, agents, None)));
    };
    let agents = Arc::new(agents::open(&profile)?);
    // Only the serving window writes under the private state directory
    // (created owner-only by agents::open), so only it installs the log that
    // receives INTERNAL error detail.
    logging::install(&profile.paths().state);
    let serve =
        mrlstr_mcp::serve_http_locked(Arc::clone(&profile), Arc::clone(&agents), LOOPBACK, lock);
    let server = tauri::async_runtime::block_on(serve)?;
    Ok(Arc::new(AppState::new(profile, agents, Some(server))))
}
/// Open the local desktop window.
///
/// # Errors
/// Returns a Tauri error if the application cannot initialize or run.
pub fn run() -> Result<(), tauri::Error> {
    let launch = launch(std::env::args().skip(1));
    tauri::Builder::default()
        .manage(launch)
        .invoke_handler(tauri::generate_handler![
            agents_list,
            pairing_requests_list,
            spaces_list,
            pairing_approve,
            pairing_deny,
            pairing_deny_all,
            agent_create,
            agent_revoke,
            agent_set_grants,
            agents_pause,
            audit_recent,
            server_status,
        ])
        .build(tauri::generate_context!())?
        .run(|app, event| {
            if let tauri::RunEvent::Exit = event
                && let Ok(state) = app.state::<Launch>().inner()
                && let Some(server) = state.take_server()
            {
                // Stop deletes the discovery file; Drop alone would not.
                let _ = tauri::async_runtime::block_on(server.stop());
            }
        });
    Ok(())
}

fn ready(launch: &tauri::State<'_, Launch>) -> Result<Arc<AppState>, IpcError> {
    launch.inner().clone()
}

async fn blocking<T: Send + 'static>(
    state: Arc<AppState>,
    call: impl FnOnce(&AppState) -> Result<T, IpcError> + Send + 'static,
) -> Result<T, IpcError> {
    tauri::async_runtime::spawn_blocking(move || call(&state))
        .await
        .map_err(|error| IpcError::new("INTERNAL", error.to_string()))?
}

#[tauri::command(rename_all = "snake_case")]
async fn agents_list(launch: tauri::State<'_, Launch>) -> Result<Vec<AgentView>, IpcError> {
    blocking(ready(&launch)?, AppState::agents_list).await
}

#[tauri::command(rename_all = "snake_case")]
async fn pairing_requests_list(
    launch: tauri::State<'_, Launch>,
) -> Result<Vec<PairingRequestView>, IpcError> {
    blocking(ready(&launch)?, AppState::pairing_requests_list).await
}

#[tauri::command(rename_all = "snake_case")]
async fn spaces_list(launch: tauri::State<'_, Launch>) -> Result<Vec<SpaceView>, IpcError> {
    blocking(ready(&launch)?, AppState::spaces_list).await
}

#[tauri::command(rename_all = "snake_case")]
async fn pairing_approve(
    launch: tauri::State<'_, Launch>,
    request_id: String,
    grants: Vec<GrantView>,
) -> Result<String, IpcError> {
    blocking(ready(&launch)?, move |state| {
        state.pairing_approve(&request_id, &grants)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
async fn pairing_deny(
    launch: tauri::State<'_, Launch>,
    request_id: String,
) -> Result<(), IpcError> {
    blocking(ready(&launch)?, move |state| {
        state.pairing_deny(&request_id)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
async fn pairing_deny_all(launch: tauri::State<'_, Launch>) -> Result<(), IpcError> {
    blocking(ready(&launch)?, AppState::pairing_deny_all).await
}

#[tauri::command(rename_all = "snake_case")]
async fn agent_create(
    launch: tauri::State<'_, Launch>,
    name: String,
    instance: Option<String>,
    grants: Vec<GrantView>,
) -> Result<String, IpcError> {
    blocking(ready(&launch)?, move |state| {
        state.agent_create(&name, instance.as_deref(), &grants)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
async fn agent_revoke(launch: tauri::State<'_, Launch>, agent_id: String) -> Result<(), IpcError> {
    blocking(ready(&launch)?, move |state| state.agent_revoke(&agent_id)).await
}

#[tauri::command(rename_all = "snake_case")]
async fn agent_set_grants(
    launch: tauri::State<'_, Launch>,
    agent_id: String,
    grants: Vec<GrantView>,
) -> Result<(), IpcError> {
    blocking(ready(&launch)?, move |state| {
        state.agent_set_grants(&agent_id, &grants)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
async fn agents_pause(launch: tauri::State<'_, Launch>, paused: bool) -> Result<(), IpcError> {
    blocking(ready(&launch)?, move |state| state.agents_pause(paused)).await
}

#[tauri::command(rename_all = "snake_case")]
async fn audit_recent(
    launch: tauri::State<'_, Launch>,
    limit: usize,
) -> Result<Vec<AuditView>, IpcError> {
    blocking(ready(&launch)?, move |state| state.audit_recent(limit)).await
}

#[tauri::command(rename_all = "snake_case")]
async fn server_status(launch: tauri::State<'_, Launch>) -> Result<ServerStatus, IpcError> {
    blocking(ready(&launch)?, |state| Ok(state.server_status())).await
}

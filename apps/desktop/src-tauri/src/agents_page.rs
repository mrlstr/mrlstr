//! The Agents page's IPC surface: thin calls into core with the human Actor
//! of the served Profile. Plain methods on [`AppState`], so tests drive them
//! without Tauri; `lib.rs` wraps each one as a command.

use std::{
    fmt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use mrlstr_core::{
    Actor, Error, GrantLevel, ProfileManifest,
    agents::{AgentInput, AgentSummary, Agents, AuditEvent, GrantChoice, PairingRequestSummary},
    profile::{self, Profile, ProfilePaths},
    space::{self, SpaceSummary},
};
use mrlstr_mcp::ServerHandle;
use serde::{Deserialize, Serialize};
use ulid::Ulid;

/// Name of the Profile manifest inside a Profile directory.
const PROFILE_MANIFEST: &str = "mrlstr.toml";
/// Most Audit Events one `audit_recent` call returns.
const AUDIT_MAX: usize = 100;

/// How a command failed, as the page receives it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IpcError {
    /// Stable code the page switches on.
    pub code: &'static str,
    /// Human-readable detail.
    pub message: String,
}

impl IpcError {
    /// An error with a stable code.
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn validation(message: impl Into<String>) -> Self {
        Self::new("VALIDATION", message)
    }
}

impl fmt::Display for IpcError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for IpcError {}

impl From<Error> for IpcError {
    fn from(error: Error) -> Self {
        let code = match &error {
            Error::Validation(_) => "VALIDATION",
            Error::NotFound => "NOT_FOUND",
            Error::Permission { .. } => "PERMISSION",
            Error::Pairing { .. } => "PAIRING",
            Error::Paused => "PAUSED",
            Error::Format { .. } => "FORMAT",
            _ => "INTERNAL",
        };
        Self::new(code, error.to_string())
    }
}

/// One Space-level Grant as the page sends and receives it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantView {
    /// The granted Space.
    pub space_id: String,
    /// `read`, `propose`, or `write`; the page itself only offers Read and Write.
    pub level: String,
}

/// An Agent as listed on the page. Never carries a hash, salt, or token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentView {
    /// Agent ULID.
    pub id: String,
    /// Product name.
    pub name: String,
    /// Instance label.
    pub instance: Option<String>,
    /// Client description from pairing.
    pub client_hint: Option<String>,
    /// RFC 3339 creation time.
    pub created: String,
    /// RFC 3339 time of the last successful verification.
    pub last_used: Option<String>,
    /// RFC 3339 revocation time; `None` while live.
    pub revoked_at: Option<String>,
    /// Current Grants.
    pub grants: Vec<GrantView>,
}

/// A live Pairing Request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PairingRequestView {
    /// Request id to approve or deny.
    pub id: String,
    /// Product name the Agent claimed.
    pub name: String,
    /// Instance label.
    pub instance: Option<String>,
    /// Client description.
    pub client_hint: Option<String>,
    /// RFC 3339 creation time.
    pub created: String,
    /// RFC 3339 expiry.
    pub expires: String,
    /// `pending` or `approved`.
    pub state: &'static str,
}

/// A Space for the Grant chooser.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpaceView {
    /// Space ULID.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Directory slug.
    pub slug: String,
    /// Readable but not writable (future format).
    pub read_only: bool,
}

/// An Audit Event as listed on the page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuditView {
    /// RFC 3339 time.
    pub at: String,
    /// Agent ULID, when known.
    pub agent: Option<String>,
    /// Tool name, when the event came from a tool call.
    pub tool: Option<String>,
    /// Denial or action code.
    pub code: String,
    /// Space ULID, when one was involved.
    pub space: Option<String>,
    /// Repository-relative path, when disclosed.
    pub path: Option<String>,
    /// How many identical events this row coalesces.
    pub count: u32,
}

/// What the page shows in its header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServerStatus {
    /// The MCP URL this window serves, `None` when another window serves.
    pub url: Option<String>,
    /// Whether every Agent call is refused.
    pub paused: bool,
    /// The served Profile's directory name.
    pub profile: String,
}

/// One launched Profile: its Agents store and, when this window holds
/// `mcp.lock`, the running server.
pub struct AppState {
    profile: Arc<Profile>,
    agents: Arc<Agents>,
    profile_name: String,
    url: Option<String>,
    server: Mutex<Option<ServerHandle>>,
}

impl fmt::Debug for AppState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AppState")
            .field("profile", &self.profile_name)
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

impl AppState {
    /// Wrap an opened Profile; `server` is `None` for a window that could
    /// not take `mcp.lock`, which disables every mutating command.
    pub fn new(profile: Arc<Profile>, agents: Arc<Agents>, server: Option<ServerHandle>) -> Self {
        let profile_name = profile_name(&profile);
        let url = server.as_ref().map(|handle| handle.url().to_owned());
        Self {
            profile,
            agents,
            profile_name,
            url,
            server: Mutex::new(server),
        }
    }

    /// Whether this window serves Agents.
    pub fn serving(&self) -> bool {
        self.url.is_some()
    }

    /// Take the server so the caller can stop it on exit.
    pub fn take_server(&self) -> Option<ServerHandle> {
        self.server.lock().ok().and_then(|mut guard| guard.take())
    }

    fn human(&self) -> Actor {
        Actor::human(self.profile.manifest())
    }

    fn writable(&self) -> Result<(), IpcError> {
        if self.serving() {
            Ok(())
        } else {
            Err(IpcError::new(
                "DISABLED",
                "another Mr. Lister window owns agent connections",
            ))
        }
    }

    /// Every Agent, revoked ones included, oldest first.
    pub fn agents_list(&self) -> Result<Vec<AgentView>, IpcError> {
        Ok(self.agents.list()?.into_iter().map(agent_view).collect())
    }

    /// Live Pairing Requests, newest first.
    pub fn pairing_requests_list(&self) -> Result<Vec<PairingRequestView>, IpcError> {
        Ok(self
            .agents
            .pairing_requests()?
            .into_iter()
            .map(request_view)
            .collect())
    }

    /// The Profile's Spaces for the Grant chooser.
    pub fn spaces_list(&self) -> Result<Vec<SpaceView>, IpcError> {
        Ok(space::list(&self.profile, &self.human(), &[])?
            .into_iter()
            .map(space_view)
            .collect())
    }

    /// Approve a pending request; returns the Pairing Code for one render.
    pub fn pairing_approve(
        &self,
        request_id: &str,
        grants: &[GrantView],
    ) -> Result<String, IpcError> {
        self.writable()?;
        let choices = grant_choices(grants)?;
        let code = self.agents.approve(request_id, &choices, &self.human())?;
        Ok(code.expose().to_owned())
    }

    /// Deny one pending request.
    pub fn pairing_deny(&self, request_id: &str) -> Result<(), IpcError> {
        self.writable()?;
        Ok(self.agents.deny(request_id, &self.human())?)
    }

    /// Deny every live request, pending and approved.
    pub fn pairing_deny_all(&self) -> Result<(), IpcError> {
        self.writable()?;
        self.agents.deny_all(&self.human())?;
        Ok(())
    }

    /// Create an Agent; returns the raw Agent Token for one render.
    pub fn agent_create(
        &self,
        name: &str,
        instance: Option<&str>,
        grants: &[GrantView],
    ) -> Result<String, IpcError> {
        self.writable()?;
        let choices = grant_choices(grants)?;
        let input = AgentInput {
            name: name.to_owned(),
            instance: instance.map(str::to_owned),
            client_hint: None,
        };
        let issued = self.agents.create(input, &choices, &self.human())?;
        Ok(issued.expose().to_owned())
    }

    /// Revoke an Agent and end its sessions.
    pub fn agent_revoke(&self, agent_id: &str) -> Result<(), IpcError> {
        self.writable()?;
        let agent = parse_ulid(agent_id, "agent_id")?;
        Ok(self.agents.revoke(agent, &self.human())?)
    }

    /// Replace an Agent's Grants.
    pub fn agent_set_grants(&self, agent_id: &str, grants: &[GrantView]) -> Result<(), IpcError> {
        self.writable()?;
        let agent = parse_ulid(agent_id, "agent_id")?;
        let choices = grant_choices(grants)?;
        Ok(self.agents.set_grants(agent, &choices, &self.human())?)
    }

    /// Pause or resume every Agent call.
    pub fn agents_pause(&self, paused: bool) -> Result<(), IpcError> {
        self.writable()?;
        Ok(self.agents.set_paused(paused, &self.human())?)
    }

    /// The newest Audit Events, at most 100.
    pub fn audit_recent(&self, limit: usize) -> Result<Vec<AuditView>, IpcError> {
        let limit = limit.clamp(1, AUDIT_MAX);
        Ok(self
            .agents
            .audit_recent(limit)?
            .into_iter()
            .map(audit_view)
            .collect())
    }

    /// The served URL and Paused state.
    pub fn server_status(&self) -> ServerStatus {
        ServerStatus {
            url: self.url.clone(),
            paused: self.agents.is_paused(),
            profile: self.profile_name.clone(),
        }
    }
}

fn profile_name(profile: &Profile) -> String {
    profile
        .paths()
        .data
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
}

fn parse_ulid(value: &str, what: &str) -> Result<Ulid, IpcError> {
    Ulid::from_string(value).map_err(|_| IpcError::validation(format!("{what} is not a ULID")))
}

fn grant_choices(grants: &[GrantView]) -> Result<Vec<GrantChoice>, IpcError> {
    grants
        .iter()
        .map(|grant| {
            let level = match grant.level.as_str() {
                "read" => GrantLevel::Read,
                "write" => GrantLevel::Write,
                // The page offers Read and Write; Propose is accepted so an
                // existing Propose Grant survives a save that edits another Space.
                "propose" => GrantLevel::Propose,
                _ => {
                    return Err(IpcError::validation(
                        "level must be read, propose, or write",
                    ));
                }
            };
            Ok(GrantChoice {
                space_id: parse_ulid(&grant.space_id, "space_id")?,
                level,
            })
        })
        .collect()
}

fn level_text(level: GrantLevel) -> &'static str {
    match level {
        GrantLevel::Read => "read",
        GrantLevel::Propose => "propose",
        GrantLevel::Write => "write",
    }
}

fn agent_view(agent: AgentSummary) -> AgentView {
    AgentView {
        id: agent.id.to_string(),
        name: agent.name,
        instance: agent.instance,
        client_hint: agent.client_hint,
        created: agent.created.to_string(),
        last_used: agent.last_used.map(|at| at.to_string()),
        revoked_at: agent.revoked_at.map(|at| at.to_string()),
        grants: agent
            .grants
            .into_iter()
            .map(|choice| GrantView {
                space_id: choice.space_id.to_string(),
                level: level_text(choice.level).to_owned(),
            })
            .collect(),
    }
}

fn request_view(request: PairingRequestSummary) -> PairingRequestView {
    use mrlstr_core::agents::PairingState;
    PairingRequestView {
        id: request.id,
        name: request.name,
        instance: request.instance,
        client_hint: request.client_hint,
        created: request.created.to_string(),
        expires: request.expires.to_string(),
        state: match request.state {
            PairingState::Pending => "pending",
            PairingState::Approved => "approved",
        },
    }
}

fn space_view(summary: SpaceSummary) -> SpaceView {
    SpaceView {
        id: summary.id.to_string(),
        name: summary.name,
        slug: summary.slug,
        read_only: summary.read_only,
    }
}

fn audit_view(event: AuditEvent) -> AuditView {
    AuditView {
        at: event.at.to_string(),
        agent: event.agent.map(|id| id.to_string()),
        tool: event.tool,
        code: event.code,
        space: event.space.map(|id| id.to_string()),
        path: event.path,
        count: event.count,
    }
}

/// Choose the launch Profile: `--profile <name>` under `~/MrLister`, else
/// the first directory there (sorted by name) that holds `mrlstr.toml`.
///
/// # Errors
/// `VALIDATION` for a bad or missing argument value, `NOT_FOUND` when no
/// Profile exists, `INTERNAL` when the home directory is unavailable.
pub fn locate_profile(mut args: impl Iterator<Item = String>) -> Result<PathBuf, IpcError> {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .ok_or_else(|| IpcError::new("INTERNAL", "home directory is unavailable"))?;
    let root = home.join("MrLister");
    let mut requested = None;
    while let Some(arg) = args.next() {
        if arg == "--profile" {
            requested = Some(
                args.next()
                    .ok_or_else(|| IpcError::validation("--profile needs a name"))?,
            );
        } else if let Some(name) = arg.strip_prefix("--profile=") {
            requested = Some(name.to_owned());
        }
    }
    if let Some(name) = requested {
        let paths = ProfilePaths::under_home(&home, &name).map_err(IpcError::validation)?;
        return if paths.data.join(PROFILE_MANIFEST).is_file() {
            Ok(paths.data)
        } else {
            Err(IpcError::new(
                "NOT_FOUND",
                format!("no Profile named {name} under {}", root.display()),
            ))
        };
    }
    let mut candidates: Vec<PathBuf> = match std::fs::read_dir(&root) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.join(PROFILE_MANIFEST).is_file())
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => vec![],
        Err(error) => return Err(Error::from(error).into()),
    };
    candidates.sort();
    candidates
        .into_iter()
        .next()
        .ok_or_else(|| IpcError::new("NOT_FOUND", format!("no Profile under {}", root.display())))
}

/// Open a Profile directory as its own human.
///
/// # Errors
/// Core errors for a missing or invalid manifest.
pub fn open_profile(path: &Path) -> Result<Profile, IpcError> {
    let manifest = ProfileManifest::parse(&std::fs::read_to_string(path.join(PROFILE_MANIFEST))?)?;
    let actor = Actor::human(&manifest);
    Ok(profile::open(path, &actor)?)
}

impl From<std::io::Error> for IpcError {
    fn from(error: std::io::Error) -> Self {
        Error::from(error).into()
    }
}

//! The Agents page IPC against a real Profile: command surface, observer
//! mode, and what the frontend may receive.

use std::sync::Arc;

use mrlstr_core::{
    Actor, GrantLevel,
    agents::{self, AgentInput, Agents, GrantChoice},
    profile::Profile,
};
use mrlstr_desktop_lib::{AppState, COMMANDS, GrantView, MUTATING, locate_profile};
use serde_json::Value;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

struct Setup {
    _state_root: tempfile::TempDir,
    _data: tempfile::TempDir,
    profile: Arc<Profile>,
    spaces: Vec<String>,
}

impl Setup {
    fn new() -> TestResult<Self> {
        let state_root = tempfile::Builder::new().prefix("desktop-ipc-").tempdir()?;
        let data_root = tempfile::tempdir()?;
        let mut profile = mrlstr_core::profile::create(
            &data_root.path().join("Personal"),
            mrlstr_core::Author {
                name: "Alex".into(),
                email: "alex@laptop".into(),
            },
        )?;
        let actor = Actor::human(profile.manifest());
        let mut spaces = vec![];
        for name in ["Home", "Work"] {
            let created = mrlstr_core::space::create(
                &mut profile,
                mrlstr_core::SpaceInput {
                    name: name.into(),
                    icon: "home".into(),
                    color: "blue".into(),
                    confirm_deletes: true,
                },
                &actor,
            )?;
            spaces.push(created.value.id().ok_or("missing id")?.to_string());
        }
        let profile = Arc::new(profile.with_state_root(state_root.path()));
        Ok(Self {
            _state_root: state_root,
            _data: data_root,
            profile,
            spaces,
        })
    }

    fn agents(&self) -> TestResult<Arc<Agents>> {
        Ok(Arc::new(agents::open(&self.profile)?))
    }

    fn serving(&self, runtime: &tokio::runtime::Runtime) -> TestResult<(Arc<Agents>, AppState)> {
        let agents = self.agents()?;
        let server = runtime.block_on(mrlstr_mcp::serve_http(
            Arc::clone(&self.profile),
            Arc::clone(&agents),
            "127.0.0.1:0".parse()?,
        ))?;
        Ok((
            Arc::clone(&agents),
            AppState::new(Arc::clone(&self.profile), agents, Some(server)),
        ))
    }

    fn observer(&self) -> TestResult<AppState> {
        let agents = Arc::new(agents::open_read_only(&self.profile)?);
        Ok(AppState::new(Arc::clone(&self.profile), agents, None))
    }
}

fn grant(space_id: &str, level: &str) -> GrantView {
    GrantView {
        space_id: space_id.to_owned(),
        level: level.to_owned(),
    }
}

/// Every key, recursively, in lowercase.
fn keys(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, inner) in map {
                out.push(key.to_lowercase());
                keys(inner, out);
            }
        }
        Value::Array(items) => items.iter().for_each(|item| keys(item, out)),
        _ => {}
    }
}

#[test]
fn command_surface_matches_capabilities() -> TestResult {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/capabilities/default.json");
    let capability: Value = serde_json::from_str(&std::fs::read_to_string(path)?)?;
    let permissions: Vec<&str> = capability["permissions"]
        .as_array()
        .ok_or("permissions")?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let expected: Vec<String> = COMMANDS
        .iter()
        .map(|command| format!("allow-{}", command.replace('_', "-")))
        .collect();
    assert_eq!(
        permissions, expected,
        "exactly the twelve allow-* permissions"
    );
    assert_eq!(COMMANDS.len(), 12);
    assert_eq!(MUTATING.len(), 7);
    assert!(MUTATING.iter().all(|command| COMMANDS.contains(command)));
    Ok(())
}

#[test]
fn serving_window_runs_every_command_and_leaks_no_secret() -> TestResult {
    let setup = Setup::new()?;
    let runtime = tokio::runtime::Runtime::new()?;
    let (agents, state) = setup.serving(&runtime)?;

    let status = state.server_status();
    assert!(
        status
            .url
            .as_deref()
            .is_some_and(|url| url.ends_with("/mcp"))
    );
    assert!(!status.paused);
    assert_eq!(status.profile, "Personal");
    assert_eq!(state.spaces_list()?.len(), 2);

    let token = state.agent_create(
        "Claude Code",
        Some("laptop"),
        &[
            grant(&setup.spaces[0], "write"),
            grant(&setup.spaces[1], "read"),
        ],
    )?;
    assert!(token.starts_with("mrl_"));
    let listed = state.agents_list()?;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].grants.len(), 2);
    let json = serde_json::to_value(&listed)?;
    let mut names = vec![];
    keys(&json, &mut names);
    assert!(
        names
            .iter()
            .all(|key| !["hash", "salt", "secret", "token", "phc"].contains(&key.as_str())),
        "{names:?}"
    );
    assert!(!json.to_string().contains(&token));

    let bad = state.agent_create("X", None, &[grant(&setup.spaces[0], "admin")]);
    assert_eq!(bad.err().map(|error| error.code), Some("VALIDATION"));
    let bad = state.agent_set_grants("nope", &[]);
    assert_eq!(bad.err().map(|error| error.code), Some("VALIDATION"));

    state.agent_set_grants(&listed[0].id, &[grant(&setup.spaces[1], "write")])?;
    assert_eq!(state.agents_list()?[0].grants[0].level, "write");
    state.agent_set_grants(&listed[0].id, &[grant(&setup.spaces[1], "propose")])?;
    assert_eq!(state.agents_list()?[0].grants[0].level, "propose");

    let ticket = agents.pair_request(AgentInput {
        name: "Scout".into(),
        instance: Some("desk".into()),
        client_hint: Some("Claude Code 2".into()),
    })?;
    let requests = state.pairing_requests_list()?;
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].state, "pending");
    assert_eq!(requests[0].client_hint.as_deref(), Some("Claude Code 2"));
    let code = state.pairing_approve(&ticket.request_id, &[grant(&setup.spaces[0], "read")])?;
    assert_eq!(code.len(), 6);
    assert!(code.bytes().all(|byte| byte.is_ascii_digit()));
    assert_eq!(state.pairing_requests_list()?[0].state, "approved");
    let json = serde_json::to_value(state.pairing_requests_list()?)?;
    assert!(!json.to_string().contains(&code));
    // Deny is pending-only, so an approved request is refused here ...
    let approved = state.pairing_deny(&ticket.request_id);
    assert_eq!(approved.err().map(|error| error.code), Some("PAIRING"));
    // ... and Deny all clears it.
    state.pairing_deny_all()?;
    assert_eq!(state.pairing_requests_list()?.len(), 0);
    let gone = state.pairing_deny(&ticket.request_id);
    assert_eq!(gone.err().map(|error| error.code), Some("PAIRING"));

    state.agents_pause(true)?;
    assert!(state.server_status().paused);
    state.agents_pause(false)?;
    state.agent_revoke(&listed[0].id)?;
    assert!(state.agents_list()?[0].revoked_at.is_some());
    assert!(state.audit_recent(500).is_ok());
    drop(state);
    Ok(())
}

#[test]
fn observer_window_refuses_every_mutating_command() -> TestResult {
    let setup = Setup::new()?;
    let agents = setup.agents()?;
    agents.create(
        AgentInput {
            name: "Scout".into(),
            instance: None,
            client_hint: None,
        },
        &[GrantChoice {
            space_id: setup.spaces[0].parse()?,
            level: GrantLevel::Write,
        }],
        &Actor::human(setup.profile.manifest()),
    )?;
    let state = setup.observer()?;
    assert!(state.server_status().url.is_none());
    assert_eq!(state.agents_list()?.len(), 1);
    assert_eq!(state.spaces_list()?.len(), 2);
    assert_eq!(state.pairing_requests_list()?.len(), 0);
    assert!(state.audit_recent(10).is_ok());
    let id = state.agents_list()?[0].id.clone();
    let refused: Vec<Result<(), _>> = vec![
        state.pairing_approve("r", &[]).map(drop),
        state.pairing_deny("r"),
        state.pairing_deny_all(),
        state.agent_create("X", None, &[]).map(drop),
        state.agent_revoke(&id),
        state.agent_set_grants(&id, &[]),
        state.agents_pause(true),
    ];
    assert_eq!(refused.len(), MUTATING.len());
    for result in refused {
        assert_eq!(result.err().map(|error| error.code), Some("DISABLED"));
    }
    assert!(state.agents_list()?[0].revoked_at.is_none());
    // The read-only store refuses writes even if a caller bypassed the guard.
    let direct = agents::open_read_only(&setup.profile)?
        .set_paused(true, &Actor::human(setup.profile.manifest()));
    assert!(direct.is_err());
    Ok(())
}

#[test]
fn observer_without_a_store_is_not_found() -> TestResult {
    let setup = Setup::new()?;
    let missing = agents::open_read_only(&setup.profile);
    assert!(matches!(missing, Err(mrlstr_core::Error::NotFound)));
    Ok(())
}

#[test]
fn locate_profile_rejects_bad_names() {
    let missing = locate_profile(["--profile".to_owned()].into_iter());
    assert_eq!(missing.err().map(|error| error.code), Some("VALIDATION"));
    let traversal = locate_profile(["--profile=../x".to_owned()].into_iter());
    assert_eq!(traversal.err().map(|error| error.code), Some("VALIDATION"));
}

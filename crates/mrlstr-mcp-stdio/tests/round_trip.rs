//! The bridge in front of the real loopback server: initialize, tools/list,
//! and a pairing round trip, so the SSE unwrapping and headers are checked
//! against `mrlstr_mcp::serve_http` rather than a stand-in.

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::Duration,
};

use mrlstr_core::{
    Actor, GrantLevel,
    agents::{self, AgentInput, GrantChoice},
};
use mrlstr_mcp::{Limits, serve_http_with};
use mrlstr_mcp_stdio::{Bridge, Options, Outcome, TokenStore};
use serde_json::{Value, json};
use zeroize::Zeroizing;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Default)]
struct MemoryStore(Mutex<HashMap<String, String>>);

impl TokenStore for MemoryStore {
    fn load(&self, account: &str) -> Option<Zeroizing<String>> {
        self.0
            .lock()
            .ok()?
            .get(account)
            .cloned()
            .map(Zeroizing::new)
    }
    fn save(&self, account: &str, token: &str) -> Result<(), String> {
        self.0
            .lock()
            .map_err(|_| "poisoned".to_owned())?
            .insert(account.to_owned(), token.to_owned());
        Ok(())
    }
}

struct Shared(Arc<MemoryStore>);

impl TokenStore for Shared {
    fn load(&self, account: &str) -> Option<Zeroizing<String>> {
        self.0.load(account)
    }
    fn save(&self, account: &str, token: &str) -> Result<(), String> {
        self.0.save(account, token)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn bridge_round_trip_real_server() -> TestResult {
    let state_root = tempfile::tempdir()?;
    let data_root = tempfile::tempdir()?;
    let mut profile = mrlstr_core::profile::create(
        &data_root.path().join("Personal"),
        mrlstr_core::Author {
            name: "Alex".into(),
            email: "alex@laptop".into(),
        },
    )?;
    let human = Actor::human(profile.manifest());
    let created = mrlstr_core::space::create(
        &mut profile,
        mrlstr_core::SpaceInput {
            name: "Home".into(),
            icon: "home".into(),
            color: "blue".into(),
            confirm_deletes: true,
        },
        &human,
    )?;
    let space = created.value.id().ok_or("missing id")?;
    let profile = Arc::new(profile.with_state_root(state_root.path()));
    let agents = Arc::new(agents::open(&profile)?);
    let issued = agents.create(
        AgentInput {
            name: "Scout".into(),
            instance: None,
            client_hint: None,
        },
        &[GrantChoice {
            space_id: space,
            level: GrantLevel::Write,
        }],
        &human,
    )?;
    let token = issued.expose().to_owned();
    let handle = serve_http_with(
        Arc::clone(&profile),
        Arc::clone(&agents),
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        Limits {
            verify_wait: Duration::from_millis(200),
            pre_auth_per_second: 1000,
        },
    )
    .await?;

    // The bridge reads the server's own discovery file.
    let discovery = state_root.path().join("mcp.json");
    assert!(discovery.is_file(), "server wrote no discovery file");
    let options = Options {
        client: "claude".into(),
        discovery: discovery.clone(),
    };
    let store = Arc::new(MemoryStore::default());
    store.save("Personal/claude", &token)?;

    let bridge = Bridge::start_with(&options, None, Box::new(Shared(Arc::clone(&store))))?;
    assert_eq!(bridge.url(), handle.url());
    let input = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-03-26","capabilities":{},
            "clientInfo":{"name":"bridge-test","version":"0"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call",
            "params":{"name":"whoami","arguments":{}}}),
    ]
    .iter()
    .fold(String::new(), |mut acc, line| {
        acc.push_str(&line.to_string());
        acc.push('\n');
        acc
    });
    let mut out = Vec::new();
    let outcome = bridge.run(input.as_bytes(), &mut out).await;
    assert_eq!(outcome, Outcome::Closed);
    let text = String::from_utf8(out)?;
    let replies: Vec<Value> = text
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    assert_eq!(replies.len(), 3, "{text}");
    assert_eq!(replies[0]["id"], 1);
    assert!(
        replies[0]["result"]["serverInfo"].is_object(),
        "{}",
        replies[0]
    );
    assert_eq!(replies[1]["id"], 2);
    let tools = replies[1]["result"]["tools"].as_array().ok_or("no tools")?;
    assert!(tools.iter().any(|tool| tool["name"] == "whoami"));
    assert_eq!(replies[2]["id"], 3);
    assert_eq!(
        replies[2]["result"]["structuredContent"]["name"], "Scout",
        "{}",
        replies[2]
    );
    assert!(!text.contains(&token), "token echoed to the client");

    // Without a token, pairing tools work and an authenticated tool maps to
    // NOT_PAIRED; a pairing round trip then teaches the bridge its token.
    let fresh = Arc::new(MemoryStore::default());
    let bridge = Bridge::start_with(&options, None, Box::new(Shared(Arc::clone(&fresh))))?;
    let mut out = Vec::new();
    let request = json!({"jsonrpc":"2.0","id":4,"method":"tools/call",
        "params":{"name":"pair_request","arguments":{"name":"Codex"}}});
    let unpaired = json!({"jsonrpc":"2.0","id":5,"method":"tools/call",
        "params":{"name":"whoami","arguments":{}}});
    bridge
        .run(format!("{request}\n{unpaired}\n").as_bytes(), &mut out)
        .await;
    let text = String::from_utf8(out)?;
    let replies: Vec<Value> = text
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    assert_eq!(replies.len(), 2, "{text}");
    let request_id = replies[0]["result"]["structuredContent"]["request_id"]
        .as_str()
        .ok_or("no request id")?
        .to_owned();
    assert_eq!(replies[1]["error"]["code"], -32001, "{}", replies[1]);
    let pending = agents.pairing_requests()?;
    let pending_id = pending
        .iter()
        .find(|request| request.name == "Codex")
        .map(|request| request.id.clone())
        .ok_or("no pending request")?;
    assert_eq!(pending_id, request_id);
    let code = agents.approve(
        &pending_id,
        &[GrantChoice {
            space_id: space,
            level: GrantLevel::Read,
        }],
        &human,
    )?;
    let complete = json!({"jsonrpc":"2.0","id":6,"method":"tools/call",
        "params":{"name":"pair_complete","arguments":{"request_id":request_id,"code":code.expose()}}});
    let listing = json!({"jsonrpc":"2.0","id":7,"method":"tools/call",
        "params":{"name":"whoami","arguments":{}}});
    let bridge = Bridge::start_with(&options, None, Box::new(Shared(Arc::clone(&fresh))))?;
    let mut out = Vec::new();
    bridge
        .run(format!("{complete}\n{listing}\n").as_bytes(), &mut out)
        .await;
    let text = String::from_utf8(out)?;
    let replies: Vec<Value> = text
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    assert_eq!(replies.len(), 2, "{text}");
    assert_eq!(
        replies[0]["result"]["structuredContent"]["profile"], "Personal",
        "{}",
        replies[0]
    );
    assert_eq!(
        replies[1]["result"]["structuredContent"]["name"], "Codex",
        "{}",
        replies[1]
    );
    let learned = fresh.load("Personal/claude").ok_or("token not stored")?;
    assert!(learned.starts_with("mrl_"));
    assert_ne!(learned.as_str(), token);

    handle.stop().await?;
    assert!(!discovery.exists());
    Ok(())
}

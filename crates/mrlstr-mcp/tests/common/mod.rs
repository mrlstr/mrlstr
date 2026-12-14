//! Shared fixtures: a Profile with Spaces in a temporary state root, the
//! server, and a small MCP client over reqwest.
#![allow(dead_code)]

use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use mrlstr_core::{
    Actor, GrantLevel,
    agents::{self, AgentInput, Agents, GrantChoice},
    profile::Profile,
};
use mrlstr_mcp::{Limits, ServerHandle, serve_http_with};
use reqwest::{
    Client, Response, StatusCode,
    header::{HeaderMap, HeaderValue},
};
use serde_json::{Value, json};
use ulid::Ulid;

pub type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub const LOOPBACK: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
pub const RELAXED: Limits = Limits {
    verify_wait: Duration::from_millis(200),
    pre_auth_per_second: 1000,
};

pub struct Setup {
    pub state_root: tempfile::TempDir,
    _data: tempfile::TempDir,
    pub profile: Arc<Profile>,
    pub spaces: Vec<Ulid>,
}

impl Setup {
    pub fn new(spaces: usize) -> TestResult<Self> {
        Self::with_confirm_deletes(spaces, true)
    }

    pub fn with_confirm_deletes(spaces: usize, confirm_deletes: bool) -> TestResult<Self> {
        let state_root = tempfile::Builder::new().prefix("mcp-http-").tempdir()?;
        let data_root = tempfile::tempdir()?;
        let data = data_root.path().join("Personal");
        let mut profile = mrlstr_core::profile::create(
            &data,
            mrlstr_core::Author {
                name: "Alex".into(),
                email: "alex@laptop".into(),
            },
        )?;
        let actor = Actor::human(profile.manifest());
        let mut ids = vec![];
        for n in 0..spaces {
            let created = mrlstr_core::space::create(
                &mut profile,
                mrlstr_core::SpaceInput {
                    name: format!("Space {n}"),
                    icon: "home".into(),
                    color: "blue".into(),
                    confirm_deletes,
                },
                &actor,
            )?;
            ids.push(created.value.id().ok_or("missing id")?);
        }
        let profile = profile.with_state_root(state_root.path());
        Ok(Self {
            state_root,
            _data: data_root,
            profile: Arc::new(profile),
            spaces: ids,
        })
    }

    pub fn agents(&self) -> TestResult<Arc<Agents>> {
        Ok(Arc::new(agents::open(&self.profile)?))
    }

    pub fn human(&self) -> Actor {
        Actor::human(self.profile.manifest())
    }

    pub fn token(&self, agents: &Agents) -> TestResult<(Ulid, String)> {
        let issued = agents.create(
            AgentInput {
                name: "Scout".into(),
                instance: None,
                client_hint: None,
            },
            &[GrantChoice {
                space_id: self.spaces[0],
                level: GrantLevel::Write,
            }],
            &self.human(),
        )?;
        Ok((issued.agent_id, issued.expose().to_owned()))
    }

    pub async fn serve(&self, agents: &Arc<Agents>) -> TestResult<ServerHandle> {
        Ok(serve_http_with(
            Arc::clone(&self.profile),
            Arc::clone(agents),
            LOOPBACK,
            RELAXED,
        )
        .await?)
    }

    pub fn discovery(&self) -> std::path::PathBuf {
        self.state_root.path().join("mcp.json")
    }
}

pub fn client() -> Client {
    Client::builder().no_proxy().build().expect("client")
}

pub struct Mcp {
    pub client: Client,
    pub url: String,
    pub bearer: Option<String>,
    pub session: Option<String>,
}

impl Mcp {
    pub fn new(handle: &ServerHandle, bearer: Option<&str>) -> Self {
        Self {
            client: client(),
            url: handle.url().to_owned(),
            bearer: bearer.map(str::to_owned),
            session: None,
        }
    }

    pub fn headers(&self) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            "accept",
            HeaderValue::from_static("application/json, text/event-stream"),
        );
        headers.insert("content-type", HeaderValue::from_static("application/json"));
        if let Some(bearer) = &self.bearer {
            headers.insert(
                "authorization",
                HeaderValue::from_str(&format!("Bearer {bearer}")).expect("header"),
            );
        }
        if let Some(session) = &self.session {
            headers.insert(
                "mcp-session-id",
                HeaderValue::from_str(session).expect("header"),
            );
        }
        headers
    }

    pub async fn post_raw(&self, body: &str) -> TestResult<Response> {
        Ok(self
            .client
            .post(&self.url)
            .headers(self.headers())
            .body(body.to_owned())
            .send()
            .await?)
    }

    pub async fn post(&self, body: Value) -> TestResult<Response> {
        self.post_raw(&body.to_string()).await
    }

    pub async fn initialize(&mut self) -> TestResult<Response> {
        let response = self
            .post(
                json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
                "protocolVersion":"2025-03-26","capabilities":{},
                "clientInfo":{"name":"test","version":"0"}}}),
            )
            .await?;
        if let Some(id) = response.headers().get("mcp-session-id") {
            self.session = Some(id.to_str()?.to_owned());
        }
        Ok(response)
    }

    pub async fn call(&self, id: u64, tool: &str) -> TestResult<Response> {
        self.post(json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
            "params":{"name":tool,"arguments":{}}}))
            .await
    }

    pub async fn get(&self) -> TestResult<Response> {
        Ok(self
            .client
            .get(&self.url)
            .headers(self.headers())
            .header("accept", "text/event-stream")
            .send()
            .await?)
    }

    pub async fn delete(&self) -> TestResult<Response> {
        Ok(self
            .client
            .delete(&self.url)
            .headers(self.headers())
            .send()
            .await?)
    }

    pub async fn list_tools(&self, id: u64) -> TestResult<Response> {
        self.post(json!({"jsonrpc":"2.0","id":id,"method":"tools/list"}))
            .await
    }
}

pub async fn code_of(response: Response) -> TestResult<(StatusCode, String)> {
    let status = response.status();
    let body = response.text().await?;
    Ok((status, body))
}

/// The JSON-RPC payload out of either a JSON or an SSE answer.
pub async fn payload(response: Response) -> TestResult<Value> {
    let text = response.text().await?;
    for line in text.lines() {
        if let Some(data) = line.strip_prefix("data:")
            && !data.trim().is_empty()
        {
            return Ok(serde_json::from_str(data.trim())?);
        }
    }
    Ok(serde_json::from_str(&text)?)
}

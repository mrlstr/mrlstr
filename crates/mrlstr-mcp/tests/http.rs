//! The loopback HTTP boundary: bind refusal, discovery file, lock, and the
//! five layers in front of rmcp, exercised in-process with a real client.

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
    time::{Duration, Instant},
};

use mrlstr_core::{
    Actor, Error, GrantLevel,
    agents::{self, AgentInput, Agents, GrantChoice},
    profile::Profile,
};
use mrlstr_mcp::{Limits, ServerHandle, serve_http, serve_http_with};
use reqwest::{
    Client, Response, StatusCode,
    header::{HeaderMap, HeaderValue},
};
use serde_json::{Value, json};
use ulid::Ulid;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

const LOOPBACK: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
const RELAXED: Limits = Limits {
    verify_wait: Duration::from_millis(200),
    pre_auth_per_second: 1000,
};

struct Setup {
    state_root: tempfile::TempDir,
    _data: tempfile::TempDir,
    profile: Arc<Profile>,
    spaces: Vec<Ulid>,
}

impl Setup {
    fn new(spaces: usize) -> TestResult<Self> {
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
                    confirm_deletes: true,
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

    fn agents(&self) -> TestResult<Arc<Agents>> {
        Ok(Arc::new(agents::open(&self.profile)?))
    }

    fn human(&self) -> Actor {
        Actor::human(self.profile.manifest())
    }

    fn token(&self, agents: &Agents) -> TestResult<(Ulid, String)> {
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

    async fn serve(&self, agents: &Arc<Agents>) -> TestResult<ServerHandle> {
        Ok(serve_http_with(
            Arc::clone(&self.profile),
            Arc::clone(agents),
            LOOPBACK,
            RELAXED,
        )
        .await?)
    }

    fn discovery(&self) -> std::path::PathBuf {
        self.state_root.path().join("mcp.json")
    }
}

fn client() -> Client {
    Client::builder().no_proxy().build().expect("client")
}

struct Mcp {
    client: Client,
    url: String,
    bearer: Option<String>,
    session: Option<String>,
}

impl Mcp {
    fn new(handle: &ServerHandle, bearer: Option<&str>) -> Self {
        Self {
            client: client(),
            url: handle.url().to_owned(),
            bearer: bearer.map(str::to_owned),
            session: None,
        }
    }

    fn headers(&self) -> HeaderMap {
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

    async fn post_raw(&self, body: &str) -> TestResult<Response> {
        Ok(self
            .client
            .post(&self.url)
            .headers(self.headers())
            .body(body.to_owned())
            .send()
            .await?)
    }

    async fn post(&self, body: Value) -> TestResult<Response> {
        self.post_raw(&body.to_string()).await
    }

    async fn initialize(&mut self) -> TestResult<Response> {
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

    async fn call(&self, id: u64, tool: &str) -> TestResult<Response> {
        self.post(json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
            "params":{"name":tool,"arguments":{}}}))
            .await
    }

    async fn get(&self) -> TestResult<Response> {
        Ok(self
            .client
            .get(&self.url)
            .headers(self.headers())
            .header("accept", "text/event-stream")
            .send()
            .await?)
    }

    async fn delete(&self) -> TestResult<Response> {
        Ok(self
            .client
            .delete(&self.url)
            .headers(self.headers())
            .send()
            .await?)
    }

    async fn list_tools(&self, id: u64) -> TestResult<Response> {
        self.post(json!({"jsonrpc":"2.0","id":id,"method":"tools/list"}))
            .await
    }
}

async fn code_of(response: Response) -> TestResult<(StatusCode, String)> {
    let status = response.status();
    let body = response.text().await?;
    Ok((status, body))
}

/// The JSON-RPC payload out of either a JSON or an SSE answer.
async fn payload(response: Response) -> TestResult<Value> {
    let text = response.text().await?;
    for line in text.lines() {
        if let Some(data) = line.strip_prefix("data:") {
            return Ok(serde_json::from_str(data.trim())?);
        }
    }
    Ok(serde_json::from_str(&text)?)
}

#[tokio::test]
async fn non_loopback_bind_refused() -> TestResult {
    let setup = Setup::new(0)?;
    let agents = setup.agents()?;
    for address in [
        SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 0),
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20)), 0),
    ] {
        let result = serve_http(Arc::clone(&setup.profile), Arc::clone(&agents), address).await;
        assert!(matches!(result, Err(Error::Validation(_))), "{address}");
    }
    assert!(!setup.discovery().exists());
    assert!(!setup.state_root.path().join("mcp.lock").exists());
    assert_eq!(agents.port()?, None);
    Ok(())
}

#[tokio::test]
async fn discovery_file_round_trip() -> TestResult {
    let setup = Setup::new(0)?;
    let agents = setup.agents()?;
    let handle = setup.serve(&agents).await?;
    let text = std::fs::read_to_string(setup.discovery())?;
    let value: Value = serde_json::from_str(&text)?;
    assert_eq!(value["url"], json!(handle.url()));
    assert_eq!(value["profile"], json!("Personal"));
    assert_eq!(value["version"], json!(1));
    assert_eq!(value.as_object().map(serde_json::Map::len), Some(3));
    assert!(!text.contains(setup.profile.paths().data.to_string_lossy().as_ref()));
    assert_eq!(agents.port()?, Some(handle.port()));
    handle.stop().await?;
    assert!(!setup.discovery().exists());
    assert!(setup.state_root.path().join("mcp.lock").exists());
    Ok(())
}

#[tokio::test]
async fn port_survives_restart() -> TestResult {
    let setup = Setup::new(0)?;
    let agents = setup.agents()?;
    let first = setup.serve(&agents).await?;
    let port = first.port();
    first.stop().await?;
    assert!(!setup.discovery().exists());
    let second = setup.serve(&agents).await?;
    assert_eq!(second.port(), port);
    assert_eq!(agents.port()?, Some(port));
    second.stop().await?;
    // A taken port falls back to a fresh one and records it.
    let squatter =
        tokio::net::TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port))
            .await?;
    let third = setup.serve(&agents).await?;
    assert_ne!(third.port(), port);
    assert_eq!(agents.port()?, Some(third.port()));
    drop(squatter);
    third.stop().await?;
    Ok(())
}

#[tokio::test]
async fn second_instance_serves_no_agents() -> TestResult {
    let setup = Setup::new(0)?;
    let agents = setup.agents()?;
    let first = setup.serve(&agents).await?;
    let before = std::fs::read_to_string(setup.discovery())?;
    let second = serve_http(Arc::clone(&setup.profile), Arc::clone(&agents), LOOPBACK).await;
    match second {
        Err(Error::Io(error)) => assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock),
        other => panic!("second instance: {other:?}"),
    }
    assert_eq!(std::fs::read_to_string(setup.discovery())?, before);
    assert_eq!(agents.port()?, Some(first.port()));
    first.stop().await?;
    let third = setup.serve(&agents).await?;
    third.stop().await?;
    Ok(())
}

#[tokio::test]
async fn origin_rejected_dns_rebinding() -> TestResult {
    let setup = Setup::new(0)?;
    let agents = setup.agents()?;
    let handle = setup.serve(&agents).await?;
    let mcp = Mcp::new(&handle, None);
    let body = json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}).to_string();
    for origin in [
        "http://evil.example",
        "https://127.0.0.1.evil.example",
        "http://127.0.0.1:1",
    ] {
        let response = mcp
            .client
            .post(&mcp.url)
            .headers(mcp.headers())
            .header("origin", origin)
            .body(body.clone())
            .send()
            .await?;
        let (status, text) = code_of(response).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{origin}");
        assert_eq!(text, r#"{"code":"FORBIDDEN"}"#);
    }
    for host in [
        "evil.example",
        &format!("evil.example:{}", handle.port()),
        "127.0.0.1:1",
    ] {
        let response = mcp
            .client
            .post(&mcp.url)
            .headers(mcp.headers())
            .header("host", host)
            .body(b"not json at all".to_vec())
            .send()
            .await?;
        let (status, text) = code_of(response).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{host}");
        assert_eq!(text, r#"{"code":"FORBIDDEN"}"#);
    }
    for origin in [
        "null",
        &format!("http://localhost:{}", handle.port()),
        "http://127.0.0.1",
    ] {
        let response = mcp
            .client
            .post(&mcp.url)
            .headers(mcp.headers())
            .header("origin", origin)
            .body(body.clone())
            .send()
            .await?;
        assert_eq!(response.status(), StatusCode::OK, "{origin}");
    }
    handle.flush_audit().await;
    let audit = agents.audit_recent(10)?;
    let forbidden = audit
        .iter()
        .find(|event| event.code == "403")
        .ok_or("no 403 audit")?;
    assert_eq!(forbidden.count, 6);
    handle.stop().await?;
    Ok(())
}

#[tokio::test]
async fn unauthenticated_401_has_no_www_authenticate() -> TestResult {
    let setup = Setup::new(1)?;
    let agents = setup.agents()?;
    let (agent_id, token) = setup.token(&agents)?;
    agents.revoke(agent_id, &setup.human())?;
    let handle = setup.serve(&agents).await?;
    let malformed = "mrl_notatoken";
    for bearer in [None, Some(malformed), Some(token.as_str())] {
        let mcp = Mcp::new(&handle, bearer);
        let response = mcp.call(1, "whoami").await?;
        assert!(response.headers().get("www-authenticate").is_none());
        let (status, text) = code_of(response).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{bearer:?}");
        assert_eq!(text, r#"{"code":"NOT_PAIRED"}"#);
    }
    // The open allowlist still answers without a bearer.
    let mcp = Mcp::new(&handle, None);
    assert_eq!(mcp.list_tools(2).await?.status(), StatusCode::OK);
    let batch = mcp
        .post_raw(r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#)
        .await?;
    assert_eq!(batch.status(), StatusCode::BAD_REQUEST);
    handle.flush_audit().await;
    let audit = agents.audit_recent(10)?;
    let denied = audit
        .iter()
        .find(|event| event.code == "401")
        .ok_or("no 401 audit")?;
    assert_eq!(denied.count, 3);
    assert_eq!(denied.tool.as_deref(), Some("whoami"));
    handle.stop().await?;
    Ok(())
}

#[tokio::test]
async fn unauthenticated_initialize_creates_no_session() -> TestResult {
    let setup = Setup::new(1)?;
    let agents = setup.agents()?;
    let (_, token) = setup.token(&agents)?;
    let handle = setup.serve(&agents).await?;
    let mut anonymous = Mcp::new(&handle, None);
    let response = anonymous.initialize().await?;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        anonymous.session.is_none(),
        "no session for an unauthenticated initialize"
    );
    let mut paired = Mcp::new(&handle, Some(&token));
    let response = paired.initialize().await?;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(paired.session.is_some());
    handle.stop().await?;
    Ok(())
}

#[tokio::test]
async fn session_bound_to_token() -> TestResult {
    let setup = Setup::new(1)?;
    let agents = setup.agents()?;
    let (_, first) = setup.token(&agents)?;
    let (second_id, second) = setup.token(&agents)?;
    let handle = setup.serve(&agents).await?;
    let mut owner = Mcp::new(&handle, Some(&first));
    owner.initialize().await?;
    let session = owner.session.clone().ok_or("no session")?;
    assert_eq!(owner.list_tools(2).await?.status(), StatusCode::OK);
    let mut thief = Mcp::new(&handle, Some(&second));
    thief.session = Some(session.clone());
    assert_eq!(thief.list_tools(3).await?.status(), StatusCode::NOT_FOUND);
    assert_eq!(thief.get().await?.status(), StatusCode::NOT_FOUND);
    assert_eq!(thief.delete().await?.status(), StatusCode::NOT_FOUND);
    // The owner's session is intact after the attempts.
    assert_eq!(owner.list_tools(4).await?.status(), StatusCode::OK);
    // A session presented with no bearer is 401, never served.
    let mut anonymous = Mcp::new(&handle, None);
    anonymous.session = Some(session.clone());
    assert_eq!(
        anonymous.list_tools(5).await?.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(anonymous.get().await?.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(anonymous.delete().await?.status(), StatusCode::UNAUTHORIZED);
    // A wrong secret under a live token id does not close the owner's sessions.
    let bogus = format!("{}{}", &first[..31], "z".repeat(52));
    let mut forger = Mcp::new(&handle, Some(&bogus));
    forger.session = Some(session.clone());
    assert_eq!(
        forger.list_tools(6).await?.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(owner.list_tools(7).await?.status(), StatusCode::OK);
    // Revoking the second token deletes its sessions, with no request from
    // the revoked token: the session id is gone for everyone.
    let mut other = Mcp::new(&handle, Some(&second));
    other.initialize().await?;
    let other_session = other.session.clone().ok_or("no session")?;
    agents.revoke(second_id, &setup.human())?;
    let mut resurrect = Mcp::new(&handle, Some(&first));
    resurrect.session = Some(other_session);
    assert_eq!(
        resurrect.list_tools(8).await?.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        other.list_tools(9).await?.status(),
        StatusCode::UNAUTHORIZED
    );
    handle.stop().await?;
    Ok(())
}

#[tokio::test]
async fn revoke_closes_open_streams() -> TestResult {
    let setup = Setup::new(1)?;
    let agents = setup.agents()?;
    let (agent_id, token) = setup.token(&agents)?;
    let handle = setup.serve(&agents).await?;
    let mut mcp = Mcp::new(&handle, Some(&token));
    mcp.initialize().await?;
    // The standalone SSE stream stays open until the session ends.
    let stream = mcp.get().await?;
    assert_eq!(stream.status(), StatusCode::OK);
    agents.revoke(agent_id, &setup.human())?;
    let ended = tokio::time::timeout(Duration::from_secs(5), stream.bytes()).await;
    assert!(ended.is_ok(), "the stream outlived the revoke");
    handle.stop().await?;
    Ok(())
}

#[tokio::test]
async fn revoked_token_denied_next_call() -> TestResult {
    let setup = Setup::new(1)?;
    let agents = setup.agents()?;
    let (agent_id, token) = setup.token(&agents)?;
    let handle = setup.serve(&agents).await?;
    let mut mcp = Mcp::new(&handle, Some(&token));
    mcp.initialize().await?;
    assert_eq!(mcp.list_tools(2).await?.status(), StatusCode::OK);
    agents.revoke(agent_id, &setup.human())?;
    let response = mcp.list_tools(3).await?;
    assert!(response.headers().get("www-authenticate").is_none());
    let (status, text) = code_of(response).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(text, r#"{"code":"NOT_PAIRED"}"#);
    // The revoked client can still pair again, stale session id and all.
    let pairing = mcp
        .post(json!({"jsonrpc":"2.0","id":4,"method":"tools/call",
            "params":{"name":"pair_request","arguments":{"name":"Scout"}}}))
        .await?;
    assert_eq!(pairing.status(), StatusCode::OK);
    handle.stop().await?;
    Ok(())
}
#[tokio::test]
async fn paused_refuses_every_call() -> TestResult {
    let setup = Setup::new(1)?;
    let agents = setup.agents()?;
    let (_, token) = setup.token(&agents)?;
    let handle = setup.serve(&agents).await?;
    agents.set_paused(true, &setup.human())?;
    let paired = Mcp::new(&handle, Some(&token));
    let anonymous = Mcp::new(&handle, None);
    for tool in agents::TOOLS {
        let client = if ["pair_request", "pair_complete"].contains(&tool) {
            &anonymous
        } else {
            &paired
        };
        let response = client.call(9, tool).await?;
        assert_eq!(response.status(), StatusCode::OK, "{tool}");
        let value = payload(response).await?;
        assert_eq!(value["id"], json!(9), "{tool}");
        assert_eq!(value["result"]["isError"], json!(true), "{tool}");
        assert_eq!(
            value["result"]["structuredContent"]["code"],
            json!("PAUSED"),
            "{tool}"
        );
    }
    let read = paired
        .post(json!({"jsonrpc":"2.0","id":"r1","method":"resources/read","params":{"uri":"mrlstr://x"}}))
        .await?;
    let value = payload(read).await?;
    assert_eq!(value["id"], json!("r1"));
    assert_eq!(value["error"]["data"]["code"], json!("PAUSED"));
    // tools/list and ping still answer while Paused.
    assert_eq!(paired.list_tools(10).await?.status(), StatusCode::OK);
    handle.flush_audit().await;
    let audit = agents.audit_recent(100)?;
    let paused: u32 = audit
        .iter()
        .filter(|e| e.code == "PAUSED")
        .map(|e| e.count)
        .sum();
    assert_eq!(paused, 19);
    agents.set_paused(false, &setup.human())?;
    let response = paired.call(11, "whoami").await?;
    let value = payload(response).await?;
    assert_ne!(
        value["result"]["structuredContent"]["code"],
        json!("PAUSED")
    );
    handle.stop().await?;
    Ok(())
}

#[tokio::test]
async fn rate_limit_and_payload_caps() -> TestResult {
    let setup = Setup::new(1)?;
    let agents = setup.agents()?;
    let (_, token) = setup.token(&agents)?;
    let handle = setup.serve(&agents).await?;
    let mcp = Arc::new(Mcp::new(&handle, Some(&token)));
    // Warm the cache; the per-token windows start with the first call.
    assert_eq!(mcp.list_tools(1).await?.status(), StatusCode::OK);
    // 21 concurrent mutating calls: exactly 20 pass and the 21st is 429.
    let mut tasks = vec![];
    for n in 0..21 {
        let mcp = Arc::clone(&mcp);
        tasks.push(tokio::spawn(async move {
            mcp.call(n, "add_items").await.map(|r| r.status())
        }));
    }
    let mut statuses = vec![];
    for task in tasks {
        statuses.push(task.await??);
    }
    let ok = statuses.iter().filter(|s| **s == StatusCode::OK).count();
    let limited = statuses
        .iter()
        .filter(|s| **s == StatusCode::TOO_MANY_REQUESTS)
        .count();
    assert_eq!((ok, limited), (20, 1), "{statuses:?}");
    let last = mcp.call(99, "add_items").await?;
    assert_eq!(last.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(last.headers().get("retry-after").is_some());
    assert_eq!(last.text().await?, r#"{"code":"RATE_LIMITED"}"#);
    // The other budget is separate: reads still pass.
    assert_eq!(mcp.list_tools(2).await?.status(), StatusCode::OK);
    // Body cap: declared and streamed.
    let oversized = "x".repeat(1024 * 1024 + 1);
    let response = mcp.post_raw(&oversized).await?;
    let (status, text) = code_of(response).await?;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(text, r#"{"code":"VALIDATION"}"#);
    // No Content-Length: chunked transfer past the cap is still 413.
    let status = chunked_post(handle.port(), &token, oversized.len()).await?;
    assert_eq!(status, 413);
    // Far past the cap the stream is cut off; the status is 413 or the
    // connection is gone, never a success.
    let status = chunked_post(handle.port(), &token, 8 * 1024 * 1024)
        .await
        .unwrap_or(413);
    assert_eq!(status, 413);
    // Exactly at the cap is accepted by layer 1 (rmcp then rejects the junk).
    let exact = "x".repeat(1024 * 1024);
    let response = mcp.post_raw(&exact).await?;
    assert_ne!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    handle.flush_audit().await;
    let audit = agents.audit_recent(100)?;
    let limited: u32 = audit
        .iter()
        .filter(|e| e.code == "429")
        .map(|e| e.count)
        .sum();
    assert_eq!(limited, 2);
    handle.stop().await?;
    Ok(())
}
/// POST `total` bytes in 64 KiB chunks with no Content-Length; returns the status.
async fn chunked_post(port: u16, token: &str, total: usize) -> TestResult<u16> {
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
    let head = format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\n\
         Accept: application/json, text/event-stream\r\nContent-Type: application/json\r\n\
         Transfer-Encoding: chunked\r\n\r\n"
    );
    stream.write_all(head.as_bytes()).await?;
    let chunk = vec![b'x'; 64 * 1024];
    let mut sent = 0;
    while sent < total {
        let size = chunk.len().min(total - sent);
        let frame = format!("{size:x}\r\n");
        // The server may answer and close before the body ends; that is the point.
        if stream.write_all(frame.as_bytes()).await.is_err()
            || stream.write_all(&chunk[..size]).await.is_err()
            || stream.write_all(b"\r\n").await.is_err()
        {
            break;
        }
        sent += size;
    }
    let _ = stream.write_all(b"0\r\n\r\n").await;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).await?;
    let status = line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("bad status line {line:?}"))?;
    Ok(status)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pre_auth_bucket_limits_401_flood() -> TestResult {
    let setup = Setup::new(1)?;
    let agents = setup.agents()?;
    let (_, token) = setup.token(&agents)?;
    let handle = serve_http_with(
        Arc::clone(&setup.profile),
        Arc::clone(&agents),
        LOOPBACK,
        Limits {
            verify_wait: Duration::from_millis(200),
            pre_auth_per_second: 20,
        },
    )
    .await?;
    let paired = Arc::new(Mcp::new(&handle, Some(&token)));
    assert_eq!(paired.list_tools(1).await?.status(), StatusCode::OK);
    let anonymous = Arc::new(Mcp::new(&handle, None));
    // The flood and the cached Agent's calls run at the same time.
    let mut flood = vec![];
    for n in 0..40 {
        let anonymous = Arc::clone(&anonymous);
        flood.push(tokio::spawn(async move {
            anonymous.call(n, "whoami").await.map(|r| r.status())
        }));
    }
    let mut warm = vec![];
    for n in 0..50 {
        let paired = Arc::clone(&paired);
        warm.push(tokio::spawn(async move {
            paired.list_tools(100 + n).await.map(|r| r.status())
        }));
    }
    let mut seen = vec![];
    for task in flood {
        seen.push(task.await??);
    }
    for task in warm {
        assert_eq!(task.await??, StatusCode::OK);
    }
    let unauthorized = seen
        .iter()
        .filter(|s| **s == StatusCode::UNAUTHORIZED)
        .count();
    let limited = seen
        .iter()
        .filter(|s| **s == StatusCode::TOO_MANY_REQUESTS)
        .count();
    assert_eq!(unauthorized + limited, 40, "{seen:?}");
    assert!(unauthorized <= 20 && limited >= 20, "{seen:?}");
    handle.flush_audit().await;
    let audit = agents.audit_recent(100)?;
    let rows_401 = audit.iter().filter(|e| e.code == "401").count();
    let rows_429 = audit.iter().filter(|e| e.code == "429").count();
    assert!(
        rows_401 <= 2 && rows_429 <= 2,
        "coalesced per minute: {rows_401} {rows_429}"
    );
    let count_401: u32 = audit
        .iter()
        .filter(|e| e.code == "401")
        .map(|e| e.count)
        .sum();
    assert_eq!(count_401 as usize, unauthorized);
    handle.stop().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn argon2_concurrency_capped() -> TestResult {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let setup = Setup::new(1)?;
    let in_flight = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let (counter, high) = (Arc::clone(&in_flight), Arc::clone(&peak));
    let agents = Arc::new(
        agents::open(&setup.profile)?.with_cold_verification_hook(move || {
            // Hold every verification inside the cold path for a while so
            // the eight requests overlap and the cap is what bounds them.
            let now = counter.fetch_add(1, Ordering::SeqCst) + 1;
            high.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(300));
            counter.fetch_sub(1, Ordering::SeqCst);
        }),
    );
    let mut tokens = vec![];
    for _ in 0..8 {
        tokens.push(setup.token(&agents)?.1);
    }
    let handle = serve_http_with(
        Arc::clone(&setup.profile),
        Arc::clone(&agents),
        LOOPBACK,
        Limits {
            verify_wait: Duration::from_millis(50),
            pre_auth_per_second: 1000,
        },
    )
    .await?;
    let mut tasks = vec![];
    for token in &tokens {
        let mcp = Mcp::new(&handle, Some(token));
        tasks.push(tokio::spawn(async move {
            mcp.list_tools(1).await.map(|r| r.status())
        }));
    }
    let mut ok = 0;
    let mut limited = 0;
    for task in tasks {
        match task.await?? {
            StatusCode::OK => ok += 1,
            StatusCode::TOO_MANY_REQUESTS => limited += 1,
            other => panic!("{other}"),
        }
    }
    // Four slots, 300 ms each, 50 ms of patience: exactly four verify and
    // the rest are turned away after waiting.
    assert_eq!((ok, limited), (4, 4));
    assert_eq!(peak.load(Ordering::SeqCst), 4);
    // Disconnecting mid-verification does not free a slot early: a client
    // that gives up still occupies its slot until argon2id finishes.
    peak.store(0, Ordering::SeqCst);
    let mut tasks = vec![];
    for token in &tokens {
        let mcp = Mcp::new(&handle, Some(token));
        tasks.push(tokio::spawn(async move {
            tokio::time::timeout(Duration::from_millis(100), mcp.list_tools(1)).await
        }));
    }
    for task in tasks {
        let _ = task.await?;
    }
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(
        peak.load(Ordering::SeqCst) <= 4,
        "peak {}",
        peak.load(Ordering::SeqCst)
    );
    assert_eq!(in_flight.load(Ordering::SeqCst), 0);
    handle.stop().await?;
    // With a patient wait every token verifies, four at a time.
    peak.store(0, Ordering::SeqCst);
    let handle = serve_http_with(
        Arc::clone(&setup.profile),
        Arc::clone(&agents),
        LOOPBACK,
        Limits {
            verify_wait: Duration::from_secs(5),
            pre_auth_per_second: 1000,
        },
    )
    .await?;
    let mut tasks = vec![];
    for token in &tokens {
        let mcp = Mcp::new(&handle, Some(token));
        tasks.push(tokio::spawn(async move {
            mcp.list_tools(1).await.map(|r| r.status())
        }));
    }
    for task in tasks {
        assert_eq!(task.await??, StatusCode::OK);
    }
    assert_eq!(peak.load(Ordering::SeqCst), 4);
    handle.stop().await?;
    Ok(())
}
#[tokio::test]
async fn token_never_logged_or_in_discovery() -> TestResult {
    let setup = Setup::new(1)?;
    let agents = setup.agents()?;
    let (_, token) = setup.token(&agents)?;
    let token_id = &token[4..30];
    let handle = setup.serve(&agents).await?;
    let mcp = Mcp::new(&handle, Some(&token));
    assert_eq!(mcp.list_tools(1).await?.status(), StatusCode::OK);
    let discovery = std::fs::read_to_string(setup.discovery())?;
    assert!(!discovery.contains(&token) && !discovery.contains(token_id));
    let debug = format!("{handle:?}");
    assert!(!debug.contains(&token) && !debug.contains(token_id));
    let db = std::fs::read(setup.profile.paths().state.join(agents::GRANTS_DB))?;
    let haystack = String::from_utf8_lossy(&db);
    assert!(!haystack.contains(&token));
    handle.stop().await?;
    Ok(())
}

#[tokio::test]
async fn state_files_owner_only() -> TestResult {
    let setup = Setup::new(0)?;
    let agents = setup.agents()?;
    let handle = setup.serve(&agents).await?;
    let files = [setup.discovery(), setup.state_root.path().join("mcp.lock")];
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        for path in &files {
            let mode = std::fs::metadata(path)?.permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{}", path.display());
        }
    }
    #[cfg(windows)]
    {
        for path in &files {
            assert!(path.exists(), "{}", path.display());
            for broad in ["S-1-1-0", "S-1-5-32-545", "S-1-5-11"] {
                let output = std::process::Command::new("icacls.exe")
                    .arg(path)
                    .arg("/findsid")
                    .arg(format!("*{broad}"))
                    .output()?;
                let stdout = String::from_utf8_lossy(&output.stdout);
                assert!(
                    output.status.success() && !stdout.contains("SID Found"),
                    "{broad} on {}: {stdout}",
                    path.display()
                );
            }
        }
    }
    handle.stop().await?;
    Ok(())
}

#[tokio::test]
async fn mcp_round_trip_warm() -> TestResult {
    let setup = Setup::new(1)?;
    let agents = setup.agents()?;
    let (_, token) = setup.token(&agents)?;
    let handle = setup.serve(&agents).await?;
    let mcp = Mcp::new(&handle, Some(&token));
    assert_eq!(mcp.list_tools(1).await?.status(), StatusCode::OK);
    let mut worst = Duration::ZERO;
    for n in 0..20 {
        let start = Instant::now();
        assert_eq!(mcp.list_tools(10 + n).await?.status(), StatusCode::OK);
        worst = worst.max(start.elapsed());
    }
    eprintln!(
        "PERF mcp_round_trip_warm(tools/list, debug): {:.3}s",
        worst.as_secs_f64()
    );
    // The 50 ms gate is the release perf suite's; here only the cache path is asserted.
    let (hits, lookups, verifications) = agents.counters();
    assert_eq!(
        verifications, 1,
        "one cold verification: {lookups} lookups, {hits} hits"
    );
    assert!(hits >= 20);
    handle.stop().await?;
    Ok(())
}

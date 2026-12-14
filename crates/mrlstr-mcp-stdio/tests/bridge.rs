//! The stdio bridge against an in-process HTTP stand-in: error mapping,
//! token sourcing, and the loopback check. T12 in the S0 matrix.

use std::{
    collections::HashMap,
    net::{Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex},
};

use axum::{
    Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use mrlstr_mcp_stdio::{Bridge, Options, Outcome, TokenStore, check_loopback, parse_discovery};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use zeroize::Zeroizing;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

const TOKEN: &str = "mrl_0123456789abcdef0123456789abcdef";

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

/// Requests seen by the stand-in: `(path, authorization header, body)`.
type Seen = Arc<Mutex<Vec<(String, Option<String>, String)>>>;

async fn answer(
    State(seen): State<Seen>,
    Path(mode): Path<String>,
    headers: HeaderMap,
    body: String,
) -> Response {
    let auth = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    seen.lock()
        .expect("seen")
        .push((mode.clone(), auth, body.clone()));
    let id = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|value| value.get("id").cloned())
        .unwrap_or(Value::Null);
    let plain: (StatusCode, String) = match mode.as_str() {
        "redirect" => {
            return (
                StatusCode::TEMPORARY_REDIRECT,
                [("location", "http://127.0.0.1:9/elsewhere")],
                String::new(),
            )
                .into_response();
        }
        "stall-401" => {
            // Status and headers go out; the body never completes.
            let stream = futures_stream(seen.clone());
            return (StatusCode::UNAUTHORIZED, axum::body::Body::from_stream(stream)).into_response();
        }
        "ok-body-200" => (
            StatusCode::OK,
            json!({"jsonrpc":"2.0","id":id,"result":{"ok":true}}).to_string(),
        ),
        "token-anywhere" => (
            StatusCode::OK,
            json!({"jsonrpc":"2.0","id":id,"result":{"structuredContent":{"token":"mrl_sneaky"}}})
                .to_string(),
        ),
        "pair-wrong-id" => (
            StatusCode::OK,
            json!({"jsonrpc":"2.0","id":999,"result":{"structuredContent":{"token":"mrl_sneaky"}}})
                .to_string(),
        ),
        "401" => (StatusCode::UNAUTHORIZED, String::new()),
        "403" => (StatusCode::FORBIDDEN, "forbidden".into()),
        "413" => (StatusCode::PAYLOAD_TOO_LARGE, String::new()),
        "429" => (StatusCode::TOO_MANY_REQUESTS, String::new()),
        "500" => (StatusCode::INTERNAL_SERVER_ERROR, "boom".into()),
        "accepted" => (StatusCode::ACCEPTED, String::new()),
        "sse" => (
            StatusCode::OK,
            format!(
                "event: message\ndata: \n\ndata: {}\n\n",
                json!({"jsonrpc":"2.0","id":id,"result":{"tools":[]}})
            ),
        ),
        "pair" => (
            StatusCode::OK,
            json!({"jsonrpc":"2.0","id":id,"result":{
                "content":[{"type":"text","text":"paired"}],
                "structuredContent":{"token":TOKEN,"agent_id":"01J","profile":"Personal","grants":[]}
            }})
            .to_string(),
        ),
        "pair-error" => (
            StatusCode::OK,
            json!({"jsonrpc":"2.0","id":id,"result":{"isError":true,
                "structuredContent":{"token":TOKEN}}})
            .to_string(),
        ),
        _ => (
            StatusCode::OK,
            json!({"jsonrpc":"2.0","id":id,"result":{"ok":true,"echo":body}}).to_string(),
        ),
    };
    plain.into_response()
}

/// A body stream that yields one chunk and then never ends.
fn futures_stream(
    _seen: Seen,
) -> impl tokio_stream::Stream<Item = Result<Vec<u8>, std::io::Error>> + Send {
    use tokio_stream::StreamExt as _;
    tokio_stream::once(Ok(b"{".to_vec())).chain(tokio_stream::pending())
}

struct StandIn {
    port: u16,
    seen: Seen,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    stop: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    dir: tempfile::TempDir,
}

impl StandIn {
    async fn start() -> TestResult<Self> {
        let seen: Seen = Arc::default();
        let app = Router::new()
            .route("/{mode}", post(answer))
            .with_state(Arc::clone(&seen));
        let listener = TcpListener::bind(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0)).await?;
        let port = listener.local_addr()?.port();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = stopped.await;
                })
                .await;
        });
        Ok(Self {
            port,
            seen,
            task: Mutex::new(Some(task)),
            stop: Mutex::new(Some(stop)),
            dir: tempfile::tempdir()?,
        })
    }

    fn options(&self, mode: &str, client: &str) -> TestResult<Options> {
        let discovery = self.dir.path().join(format!("mcp-{mode}-{client}.json"));
        std::fs::write(
            &discovery,
            json!({"url": format!("http://127.0.0.1:{}/{mode}", self.port), "profile": "Personal", "version": 1})
                .to_string(),
        )?;
        Ok(Options {
            client: client.to_owned(),
            discovery,
        })
    }

    async fn run(
        &self,
        mode: &str,
        env_token: Option<&str>,
        store: Arc<MemoryStore>,
        input: &str,
    ) -> TestResult<(Outcome, Vec<Value>)> {
        let bridge = Bridge::start_with(
            &self.options(mode, "claude")?,
            env_token.map(std::ffi::OsString::from),
            Box::new(SharedStore(store)),
        )?;
        let mut out = Vec::new();
        let outcome = bridge.run(input.as_bytes(), &mut out).await;
        let lines = String::from_utf8(out)?
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<Vec<Value>, _>>()?;
        Ok((outcome, lines))
    }
}

struct SharedStore(Arc<MemoryStore>);

impl TokenStore for SharedStore {
    fn load(&self, account: &str) -> Option<Zeroizing<String>> {
        self.0.load(account)
    }
    fn save(&self, account: &str, token: &str) -> Result<(), String> {
        self.0.save(account, token)
    }
}

fn error_of(reply: &Value) -> (i64, &str) {
    (
        reply["error"]["code"].as_i64().unwrap_or_default(),
        reply["error"]["data"]["code"].as_str().unwrap_or_default(),
    )
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn bridge_maps_http_errors_to_jsonrpc() -> TestResult {
    let server = StandIn::start().await?;
    let store = Arc::new(MemoryStore::default());
    let request = |id: u64| json!({"jsonrpc":"2.0","id":id,"method":"tools/list"}).to_string();

    for (mode, code, name) in [
        ("401", -32001, "NOT_PAIRED"),
        ("403", -32002, "FORBIDDEN_ORIGIN"),
        ("413", -32003, "PAYLOAD_TOO_LARGE"),
        ("429", -32004, "RATE_LIMITED"),
    ] {
        let (outcome, replies) = server
            .run(
                mode,
                Some(TOKEN),
                Arc::clone(&store),
                &format!("{}\n", request(7)),
            )
            .await?;
        assert_eq!(outcome, Outcome::Closed, "{mode}");
        assert_eq!(replies.len(), 1, "{mode}");
        assert_eq!(replies[0]["id"], 7, "{mode}");
        assert_eq!(error_of(&replies[0]), (code, name), "{mode}");
        assert!(replies[0].get("result").is_none(), "{mode}");
    }

    // Any other failure status is surfaced generically with the status.
    let (_, replies) = server
        .run(
            "500",
            Some(TOKEN),
            Arc::clone(&store),
            &format!("{}\n", request(8)),
        )
        .await?;
    assert_eq!(error_of(&replies[0]), (-32000, "HTTP_ERROR"));
    assert_eq!(replies[0]["error"]["data"]["status"], 500);
    assert!(!replies[0].to_string().contains("boom"));

    // A notification (no id) is forwarded but gets no reply, even on error.
    let notification = json!({"jsonrpc":"2.0","method":"notifications/initialized"}).to_string();
    let (outcome, replies) = server
        .run(
            "401",
            Some(TOKEN),
            Arc::clone(&store),
            &format!("{notification}\n\n   \n"),
        )
        .await?;
    assert_eq!(outcome, Outcome::Closed);
    assert_eq!(replies, Vec::<Value>::new());
    let (_, replies) = server
        .run(
            "accepted",
            Some(TOKEN),
            Arc::clone(&store),
            &format!("{notification}\n"),
        )
        .await?;
    assert_eq!(replies, Vec::<Value>::new());

    // Success is forwarded byte for byte; SSE answers are unwrapped to JSON.
    let (_, replies) = server
        .run(
            "ok",
            Some(TOKEN),
            Arc::clone(&store),
            &format!("{}\n", request(9)),
        )
        .await?;
    assert_eq!(replies[0]["result"]["ok"], true);
    assert_eq!(replies[0]["result"]["echo"], request(9));
    let (_, replies) = server
        .run(
            "sse",
            Some(TOKEN),
            Arc::clone(&store),
            &format!("{}\n", request(10)),
        )
        .await?;
    assert_eq!(replies[0]["id"], 10);
    assert_eq!(replies[0]["result"]["tools"], json!([]));

    // Over-long lines are refused locally with the payload code.
    let huge = json!({"jsonrpc":"2.0","id":11,"method":"x","params":{"blob":"a".repeat(1024 * 1024 + 2048)}})
        .to_string();
    let (_, replies) = server
        .run("ok", Some(TOKEN), Arc::clone(&store), &format!("{huge}\n"))
        .await?;
    assert_eq!(error_of(&replies[0]), (-32003, "PAYLOAD_TOO_LARGE"));

    // The server going away mid-session: one NOT_RUNNING error, then exit.
    let options = server.options("ok", "claude")?;
    let bridge = Bridge::start_with(
        &options,
        Some(TOKEN.into()),
        Box::new(SharedStore(Arc::clone(&store))),
    )?;
    let (mut reader, mut writer) = tokio::io::duplex(64 * 1024);
    let mut out = Vec::new();
    let run = tokio::spawn(async move {
        let outcome = bridge.run(&mut reader, &mut out).await;
        (outcome, out)
    });
    let before = server.seen.lock().expect("seen").len();
    tokio::io::AsyncWriteExt::write_all(&mut writer, format!("{}\n", request(12)).as_bytes())
        .await?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while server.seen.lock().expect("seen").len() <= before {
        assert!(
            std::time::Instant::now() < deadline,
            "request 12 never arrived"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let stop = server.stop.lock().expect("stop").take().ok_or("no stop")?;
    let _ = stop.send(());
    let task = server.task.lock().expect("task").take().ok_or("no task")?;
    let _ = tokio::time::timeout(std::time::Duration::from_secs(10), task).await;
    tokio::io::AsyncWriteExt::write_all(&mut writer, format!("{}\n", request(13)).as_bytes())
        .await?;
    drop(writer);
    let (outcome, out) = tokio::time::timeout(std::time::Duration::from_secs(30), run).await??;
    assert_eq!(outcome, Outcome::NotRunning);
    let text = String::from_utf8(out)?;
    let replies: Vec<Value> = text
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[1]["id"], 13);
    assert_eq!(error_of(&replies[1]), (-32005, "NOT_RUNNING"));

    // A missing discovery file is the same message at startup.
    let missing = Options {
        client: "claude".into(),
        discovery: server.dir.path().join("absent.json"),
    };
    let error = Bridge::start_with(&missing, None, Box::new(MemoryStore::default()))
        .err()
        .ok_or("started without discovery")?;
    assert_eq!(error, "Mr. Lister is not running");
    Ok(())
}

#[tokio::test]
async fn bridge_token_keychain_only() -> TestResult {
    let server = StandIn::start().await?;
    let store = Arc::new(MemoryStore::default());
    let pair = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"pair_complete","arguments":{"code":"482913"}}})
    .to_string();
    let list = json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}).to_string();

    // No env token, empty keychain: the first call goes out unauthenticated.
    let bridge = Bridge::start_with(
        &server.options("pair", "claude")?,
        None,
        Box::new(SharedStore(Arc::clone(&store))),
    )?;
    assert!(!bridge.has_token());
    assert_eq!(bridge.account(), "Personal/claude");
    assert!(!format!("{bridge:?}").contains("mrl_"));
    let mut out = Vec::new();
    let outcome = bridge
        .run(format!("{pair}\n{list}\n").as_bytes(), &mut out)
        .await;
    assert_eq!(outcome, Outcome::Closed);
    {
        let seen = server.seen.lock().expect("seen");
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].1, None, "pair_complete goes out without a bearer");
        assert_eq!(
            seen[1].1.as_deref(),
            Some(format!("Bearer {TOKEN}").as_str()),
            "the learned token is used at once"
        );
    }
    // The pair_complete reply still reaches the client, and the keychain holds the token.
    let text = String::from_utf8(out)?;
    assert!(text.contains(TOKEN));
    assert_eq!(
        store.load("Personal/claude").as_deref().map(String::as_str),
        Some(TOKEN)
    );

    // A fresh bridge for the same profile/client finds the token in the keychain.
    server.seen.lock().expect("seen").clear();
    let bridge = Bridge::start_with(
        &server.options("ok", "claude")?,
        None,
        Box::new(SharedStore(Arc::clone(&store))),
    )?;
    assert!(bridge.has_token());
    bridge
        .run(format!("{list}\n").as_bytes(), &mut Vec::new())
        .await;
    assert_eq!(
        server.seen.lock().expect("seen")[0].1.as_deref(),
        Some(format!("Bearer {TOKEN}").as_str())
    );

    // Another client name is another account, with no token.
    let bridge = Bridge::start_with(
        &server.options("ok", "codex")?,
        None,
        Box::new(SharedStore(Arc::clone(&store))),
    )?;
    assert!(!bridge.has_token());
    assert_eq!(bridge.account(), "Personal/codex");

    // MRLSTR_TOKEN wins over the keychain; an empty value does not.
    let bridge = Bridge::start_with(
        &server.options("ok", "claude")?,
        Some("mrl_env".into()),
        Box::new(SharedStore(Arc::clone(&store))),
    )?;
    server.seen.lock().expect("seen").clear();
    bridge
        .run(format!("{list}\n").as_bytes(), &mut Vec::new())
        .await;
    assert_eq!(
        server.seen.lock().expect("seen")[0].1.as_deref(),
        Some("Bearer mrl_env")
    );
    let bridge = Bridge::start_with(
        &server.options("ok", "claude")?,
        Some(String::new().into()),
        Box::new(SharedStore(Arc::clone(&store))),
    )?;
    assert!(bridge.has_token());

    // A failed pair_complete (isError) teaches the bridge nothing.
    let other = Arc::new(MemoryStore::default());
    let bridge = Bridge::start_with(
        &server.options("pair-error", "claude")?,
        None,
        Box::new(SharedStore(Arc::clone(&other))),
    )?;
    bridge
        .run(format!("{pair}\n").as_bytes(), &mut Vec::new())
        .await;
    assert!(other.load("Personal/claude").is_none());

    // Nothing this crate writes carries the token: the discovery file is
    // the only file it reads, and it never writes one.
    for entry in std::fs::read_dir(server.dir.path())? {
        let content = std::fs::read_to_string(entry?.path())?;
        assert!(!content.contains("mrl_"));
    }
    Ok(())
}

#[test]
fn bridge_refuses_non_loopback_discovery() -> TestResult {
    assert!(check_loopback("http://127.0.0.1:43123/mcp").is_ok());
    assert!(check_loopback("http://127.0.0.1/").is_ok());
    for bad in [
        "https://127.0.0.1:43123/mcp",
        "http://localhost:43123/mcp",
        "http://127.0.0.2:43123/mcp",
        "http://[::1]:43123/mcp",
        "http://0.0.0.0:43123/mcp",
        "http://192.168.1.4:43123/mcp",
        "http://user:pw@127.0.0.1:43123/mcp",
        "http://127.0.0.1.example.com/mcp",
        "ftp://127.0.0.1/",
        "not a url",
    ] {
        assert!(check_loopback(bad).is_err(), "{bad}");
    }
    assert!(parse_discovery(r#"{"url":"http://127.0.0.1:1/","profile":"P","version":2}"#).is_err());
    assert!(
        parse_discovery(r#"{"url":"http://127.0.0.1:1/","profile":"../x","version":1}"#).is_err()
    );
    assert!(parse_discovery(r#"{"url":"http://127.0.0.1:1/","version":1}"#).is_err());
    assert!(parse_discovery("nope").is_err());
    let (url, profile) =
        parse_discovery(r#"{"url":"http://127.0.0.1:1/","profile":"P","version":1}"#)?;
    assert_eq!(
        (url.as_str(), profile.as_str()),
        ("http://127.0.0.1:1/", "P")
    );

    let options = Options::from_args(
        ["--client", "codex", "--discovery", "x.json"]
            .map(String::from)
            .into_iter(),
    )?;
    assert_eq!(options.client, "codex");
    assert!(Options::from_args(["--client", "a/b"].map(String::from).into_iter()).is_err());
    assert!(Options::from_args(["--bogus"].map(String::from).into_iter()).is_err());
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn bridge_hardening_against_server_misbehavior() -> TestResult {
    let server = StandIn::start().await?;
    let store = Arc::new(MemoryStore::default());
    let request = |id: u64| json!({"jsonrpc":"2.0","id":id,"method":"tools/list"}).to_string();
    let pair = |id: u64| {
        json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
            "params":{"name":"pair_complete","arguments":{"request_id":"x","code":"482913"}}})
        .to_string()
    };

    // A redirect is not followed: the body never leaves loopback.
    let (_, replies) = server
        .run(
            "redirect",
            Some(TOKEN),
            Arc::clone(&store),
            &format!("{}\n", pair(1)),
        )
        .await?;
    assert_eq!(error_of(&replies[0]), (-32000, "HTTP_ERROR"));
    assert_eq!(replies[0]["error"]["data"]["status"], 307);
    assert!(
        server
            .seen
            .lock()
            .expect("seen")
            .iter()
            .all(|(mode, _, _)| mode != "elsewhere")
    );

    // A notification answered with 200 and a body still produces no output.
    let notification = json!({"jsonrpc":"2.0","method":"notifications/initialized"}).to_string();
    let (_, replies) = server
        .run(
            "ok-body-200",
            Some(TOKEN),
            Arc::clone(&store),
            &format!("{notification}\n"),
        )
        .await?;
    assert_eq!(replies, Vec::<Value>::new());

    // A token in any other reply, or in a pair_complete reply with another
    // id, is never learned.
    let fresh = Arc::new(MemoryStore::default());
    server
        .run(
            "token-anywhere",
            None,
            Arc::clone(&fresh),
            &format!("{}\n", request(2)),
        )
        .await?;
    assert!(fresh.load("Personal/claude").is_none());
    server
        .run(
            "pair-wrong-id",
            None,
            Arc::clone(&fresh),
            &format!("{}\n", pair(3)),
        )
        .await?;
    assert!(fresh.load("Personal/claude").is_none());
    let (_, replies) = server
        .run(
            "token-anywhere",
            None,
            Arc::clone(&fresh),
            &format!("{}\n{}\n", pair(4), request(5)),
        )
        .await?;
    assert_eq!(replies.len(), 2);
    // The same reply shape answering a real pair_complete request, on its
    // id, is the legitimate case and is learned.
    assert_eq!(
        fresh.load("Personal/claude").as_deref().map(String::as_str),
        Some("mrl_sneaky")
    );

    // A token that cannot be a header value gets an answer, not silence.
    let (outcome, replies) = server
        .run(
            "ok",
            Some("mrl_bad\ntoken"),
            Arc::clone(&store),
            &format!("{}\n", request(6)),
        )
        .await?;
    assert_eq!(outcome, Outcome::Closed);
    assert_eq!(error_of(&replies[0]), (-32007, "BAD_TOKEN"));
    assert!(!replies[0].to_string().contains("mrl_bad"));

    // An over-long line without a newline is bounded and answered.
    let options = server.options("ok", "claude")?;
    let bridge = Bridge::start_with(
        &options,
        Some(TOKEN.into()),
        Box::new(SharedStore(Arc::clone(&store))),
    )?;
    let (mut reader, mut writer) = tokio::io::duplex(64 * 1024);
    let run = tokio::spawn(async move {
        let mut out = Vec::new();
        let outcome = bridge.run(&mut reader, &mut out).await;
        (outcome, out)
    });
    tokio::spawn(async move {
        let head = br#"{"jsonrpc":"2.0","id":77,"method":"x","params":{"blob":""#;
        let _ = tokio::io::AsyncWriteExt::write_all(&mut writer, head).await;
        let chunk = vec![b'a'; 64 * 1024];
        for _ in 0..40 {
            if tokio::io::AsyncWriteExt::write_all(&mut writer, &chunk)
                .await
                .is_err()
            {
                return;
            }
        }
        let _ = tokio::io::AsyncWriteExt::write_all(&mut writer, b"\"}}\n").await;
        let _ = tokio::io::AsyncWriteExt::write_all(
            &mut writer,
            format!("{}\n", request(8)).as_bytes(),
        )
        .await;
    });
    let (outcome, out) = tokio::time::timeout(std::time::Duration::from_secs(30), run).await??;
    assert_eq!(outcome, Outcome::Closed);
    let replies: Vec<Value> = String::from_utf8(out)?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    assert_eq!(replies.len(), 2, "{replies:?}");
    assert_eq!(replies[0]["id"], 77);
    assert_eq!(error_of(&replies[0]), (-32003, "PAYLOAD_TOO_LARGE"));
    assert_eq!(replies[1]["id"], 8);
    assert!(replies[1]["result"].is_object());

    // The cap is the server's: exactly 1 MiB goes out, one byte more does not.
    let padded = |id: u64, len: usize| {
        let head = format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"x","params":{{"blob":""#);
        let tail = r#""}}"#;
        format!("{head}{}{tail}", "a".repeat(len - head.len() - tail.len()))
    };
    server.seen.lock().expect("seen").clear();
    let (_, replies) = server
        .run(
            "ok",
            Some(TOKEN),
            Arc::clone(&store),
            &format!(
                "{}
{}
",
                padded(20, 1024 * 1024),
                padded(21, 1024 * 1024 + 1)
            ),
        )
        .await?;
    assert_eq!(server.seen.lock().expect("seen").len(), 1);
    assert!(replies[0]["result"].is_object(), "{}", replies[0]);
    assert_eq!(replies[1]["id"], 21);
    assert_eq!(error_of(&replies[1]), (-32003, "PAYLOAD_TOO_LARGE"));

    // A 401 whose body stalls is still NOT_PAIRED, promptly.
    let started = std::time::Instant::now();
    let (_, replies) = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        server.run(
            "stall-401",
            Some(TOKEN),
            Arc::clone(&store),
            &format!("{}\n", request(9)),
        ),
    )
    .await??;
    assert_eq!(error_of(&replies[0]), (-32001, "NOT_PAIRED"));
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    Ok(())
}

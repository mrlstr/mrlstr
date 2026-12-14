//! The stdio bridge as a library, so tests drive it against an in-process
//! HTTP stand-in without spawning the binary.
//!
//! The bridge reads `mcp.json`, refuses any URL that is not plain HTTP on
//! exactly `127.0.0.1`, and forwards each stdio line as one HTTP POST with
//! the bearer it holds. Token source order: `MRLSTR_TOKEN`, then the OS
//! keychain under service `mrlstr`, account `<profile>/<client>`. The one
//! payload it understands is a successful `pair_complete` result, whose
//! `token` it stores and then uses. The token never reaches stderr, logs,
//! or a file this crate writes.

use std::{path::PathBuf, time::Duration};

use reqwest::{
    Client, StatusCode,
    header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderValue},
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncRead, AsyncWrite, AsyncWriteExt as _, BufReader};
use zeroize::Zeroizing;

/// Keychain service name.
pub const SERVICE: &str = "mrlstr";
/// Client name used when neither `--client` nor `.mcp.json` names one.
pub const DEFAULT_CLIENT: &str = "default";
/// Discovery file format version this bridge understands.
pub const DISCOVERY_VERSION: u64 = 1;
/// Largest stdio line the bridge forwards; the server caps bodies at 1 MiB.
const MAX_LINE: usize = 1024 * 1024 + 1024;
const HTTP_TIMEOUT: Duration = Duration::from_secs(120);

/// Command-line options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// Keychain account suffix; `<profile>/<client>`.
    pub client: String,
    /// Where `mcp.json` lives; defaults to `~/.mrlstr/mcp.json`.
    pub discovery: PathBuf,
}

impl Options {
    /// Parse `--client <name>` and `--discovery <path>`.
    ///
    /// # Errors
    /// A human-readable message for an unknown or incomplete argument, or
    /// when the home directory cannot be found and no `--discovery` is given.
    pub fn from_args(mut args: impl Iterator<Item = String>) -> Result<Self, String> {
        let mut client = None;
        let mut discovery = None;
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--client" => client = Some(args.next().ok_or("--client needs a name")?),
                "--discovery" => {
                    discovery = Some(PathBuf::from(
                        args.next().ok_or("--discovery needs a path")?,
                    ));
                }
                other => {
                    if let Some(name) = other.strip_prefix("--client=") {
                        client = Some(name.to_owned());
                    } else if let Some(path) = other.strip_prefix("--discovery=") {
                        discovery = Some(PathBuf::from(path));
                    } else {
                        return Err(format!("unknown argument {other}"));
                    }
                }
            }
        }
        let client = client.unwrap_or_else(|| DEFAULT_CLIENT.to_owned());
        if client.is_empty() || client.contains('/') || client.chars().any(char::is_control) {
            return Err("--client must be a non-empty name without '/'".into());
        }
        let discovery = match discovery {
            Some(path) => path,
            None => default_discovery().ok_or("home directory is unavailable")?,
        };
        Ok(Self { client, discovery })
    }
}

fn default_discovery() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(|home| PathBuf::from(home).join(".mrlstr").join("mcp.json"))
}

/// Where a bridge keeps the token between runs.
pub trait TokenStore: Send + Sync {
    /// The stored token for `account`, if any.
    fn load(&self, account: &str) -> Option<Zeroizing<String>>;
    /// Replace the stored token for `account`.
    ///
    /// # Errors
    /// A message naming the failure without the token.
    fn save(&self, account: &str, token: &str) -> Result<(), String>;
}

/// The OS keychain through `keyring` (native stores only, no file fallback).
#[derive(Debug, Default, Clone, Copy)]
pub struct Keychain;

impl TokenStore for Keychain {
    fn load(&self, account: &str) -> Option<Zeroizing<String>> {
        let entry = keyring::Entry::new(SERVICE, account).ok()?;
        entry.get_password().ok().map(Zeroizing::new)
    }

    fn save(&self, account: &str, token: &str) -> Result<(), String> {
        let entry = keyring::Entry::new(SERVICE, account)
            .map_err(|error| format!("keychain unavailable: {error}"))?;
        entry
            .set_password(token)
            .map_err(|error| format!("keychain write failed: {error}"))
    }
}

/// Why the bridge stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The client closed stdin.
    Closed,
    /// The server refused a connection mid-session; the error was flushed.
    NotRunning,
    /// Stdout or stdin failed.
    Io,
}

/// A started bridge: the verified URL, the account, and the token it holds.
pub struct Bridge {
    url: String,
    account: String,
    token: Option<Zeroizing<String>>,
    store: Box<dyn TokenStore>,
    client: Client,
}

impl std::fmt::Debug for Bridge {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Bridge")
            .field("url", &self.url)
            .field("account", &self.account)
            .field("has_token", &self.token.is_some())
            .finish_non_exhaustive()
    }
}

impl Bridge {
    /// Read the discovery file, check the URL, and load the token from
    /// `MRLSTR_TOKEN` or the OS keychain.
    ///
    /// # Errors
    /// "Mr. Lister is not running" when the discovery file is missing;
    /// a message naming the problem for an unreadable file or a URL that
    /// is not plain HTTP on `127.0.0.1`.
    pub fn start(options: &Options, env_token: Option<std::ffi::OsString>) -> Result<Self, String> {
        Self::start_with(options, env_token, Box::new(Keychain))
    }

    /// [`Bridge::start`] with an explicit token store.
    ///
    /// # Errors
    /// As [`Bridge::start`].
    pub fn start_with(
        options: &Options,
        env_token: Option<std::ffi::OsString>,
        store: Box<dyn TokenStore>,
    ) -> Result<Self, String> {
        let raw = match std::fs::read_to_string(&options.discovery) {
            Ok(raw) => raw,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err("Mr. Lister is not running".into());
            }
            Err(error) => return Err(format!("cannot read the discovery file: {error}")),
        };
        let (url, profile) = parse_discovery(&raw)?;
        let account = format!("{profile}/{}", options.client);
        let token = match env_token {
            Some(value) => {
                let value = value
                    .into_string()
                    .map_err(|_| "MRLSTR_TOKEN is not valid UTF-8".to_owned())?;
                if value.is_empty() {
                    store.load(&account)
                } else {
                    Some(Zeroizing::new(value))
                }
            }
            None => store.load(&account),
        };
        let client = Client::builder()
            .no_proxy()
            .timeout(HTTP_TIMEOUT)
            .build()
            .map_err(|error| format!("cannot build the HTTP client: {error}"))?;
        Ok(Self {
            url,
            account,
            token,
            store,
            client,
        })
    }

    /// The verified loopback URL.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The keychain account, `<profile>/<client>`.
    pub fn account(&self) -> &str {
        &self.account
    }

    /// Whether a token is held.
    pub fn has_token(&self) -> bool {
        self.token.is_some()
    }

    /// Forward stdio lines until the client closes stdin or the server
    /// refuses a connection.
    pub async fn run<R, W>(mut self, input: R, mut output: W) -> Outcome
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let mut lines = BufReader::with_capacity(64 * 1024, input).split(b'\n');
        loop {
            let line = match lines.next_segment().await {
                Ok(Some(line)) => line,
                Ok(None) => return Outcome::Closed,
                Err(_) => return Outcome::Io,
            };
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let id = request_id(&line);
            let reply = if line.len() > MAX_LINE {
                Some(Err(Failure::TooLarge))
            } else {
                self.forward(&line).await
            };
            match reply {
                Some(Ok(bytes)) => {
                    if write_line(&mut output, &bytes).await.is_err() {
                        return Outcome::Io;
                    }
                }
                Some(Err(failure)) => {
                    let fatal = failure == Failure::NotRunning;
                    if let Some(id) = id {
                        let body = failure.json_rpc(&id).to_string();
                        if write_line(&mut output, body.as_bytes()).await.is_err() {
                            return Outcome::Io;
                        }
                    }
                    if fatal {
                        return Outcome::NotRunning;
                    }
                }
                None => {}
            }
        }
    }

    /// POST one message; `None` means the server answered with no body
    /// (a notification was accepted).
    async fn forward(&mut self, body: &[u8]) -> Option<Result<Vec<u8>, Failure>> {
        let mut request = self
            .client
            .post(&self.url)
            .header(CONTENT_TYPE, HeaderValue::from_static("application/json"))
            .header(
                ACCEPT,
                HeaderValue::from_static("application/json, text/event-stream"),
            )
            .body(body.to_vec());
        if let Some(token) = &self.token {
            let value = HeaderValue::from_str(&format!("Bearer {}", token.as_str())).ok()?;
            request = request.header(AUTHORIZATION, value);
        }
        let response = match request.send().await {
            Ok(response) => response,
            Err(error) if error.is_connect() => return Some(Err(Failure::NotRunning)),
            Err(_) => return Some(Err(Failure::Transport)),
        };
        let status = response.status();
        let Ok(bytes) = response.bytes().await else {
            return Some(Err(Failure::Transport));
        };
        if status == StatusCode::ACCEPTED || (status.is_success() && bytes.is_empty()) {
            return None;
        }
        if !status.is_success() {
            return Some(Err(Failure::from_status(status)));
        }
        let payload = unwrap_sse(&bytes);
        self.learn_token(&payload);
        Some(Ok(payload))
    }

    /// Store the token out of a successful `pair_complete` result.
    fn learn_token(&mut self, payload: &[u8]) {
        let Ok(value) = serde_json::from_slice::<Value>(payload) else {
            return;
        };
        let result = &value["result"];
        if result.is_null() || result["isError"].as_bool() == Some(true) {
            return;
        }
        let Some(token) = result["structuredContent"]["token"].as_str() else {
            return;
        };
        if !token.starts_with("mrl_") {
            return;
        }
        let token = Zeroizing::new(token.to_owned());
        // A failed keychain write is not fatal: the token still serves this
        // session, and the next run pairs again.
        let _ = self.store.save(&self.account, &token);
        self.token = Some(token);
    }
}

/// `(url, profile)` out of a discovery file, with the loopback check.
///
/// # Errors
/// A message for malformed JSON, a wrong version, or a URL that is not
/// plain HTTP on exactly `127.0.0.1`.
pub fn parse_discovery(raw: &str) -> Result<(String, String), String> {
    let value: Value =
        serde_json::from_str(raw).map_err(|_| "the discovery file is not JSON".to_owned())?;
    if value["version"].as_u64() != Some(DISCOVERY_VERSION) {
        return Err("the discovery file has an unsupported version".into());
    }
    let url = value["url"]
        .as_str()
        .ok_or("the discovery file has no url")?;
    let profile = value["profile"]
        .as_str()
        .filter(|profile| !profile.is_empty() && !profile.contains(['/', '\\']))
        .ok_or("the discovery file has no profile")?;
    check_loopback(url)?;
    Ok((url.to_owned(), profile.to_owned()))
}

/// Accept only `http://127.0.0.1[:port]/...`.
///
/// # Errors
/// A message for any other scheme or host.
pub fn check_loopback(url: &str) -> Result<(), String> {
    let parsed = reqwest::Url::parse(url).map_err(|_| "the discovery url is invalid".to_owned())?;
    if parsed.scheme() != "http" {
        return Err("the discovery url must use http".into());
    }
    if parsed.host_str() != Some("127.0.0.1") {
        return Err("the discovery url must point at 127.0.0.1".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("the discovery url must carry no credentials".into());
    }
    Ok(())
}

/// Why a forwarded request failed at the HTTP layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Failure {
    NotPaired,
    ForbiddenOrigin,
    TooLarge,
    RateLimited,
    NotRunning,
    Transport,
    Other(u16),
}

impl Failure {
    fn from_status(status: StatusCode) -> Self {
        match status {
            StatusCode::UNAUTHORIZED => Self::NotPaired,
            StatusCode::FORBIDDEN => Self::ForbiddenOrigin,
            StatusCode::PAYLOAD_TOO_LARGE => Self::TooLarge,
            StatusCode::TOO_MANY_REQUESTS => Self::RateLimited,
            other => Self::Other(other.as_u16()),
        }
    }

    fn json_rpc(self, id: &Value) -> Value {
        let (code, message, data) = match self {
            Self::NotPaired => (-32001, "Not paired", "NOT_PAIRED"),
            Self::ForbiddenOrigin => (-32002, "Forbidden origin", "FORBIDDEN_ORIGIN"),
            Self::TooLarge => (-32003, "Payload too large", "PAYLOAD_TOO_LARGE"),
            Self::RateLimited => (-32004, "Rate limited", "RATE_LIMITED"),
            Self::NotRunning => (-32005, "Mr. Lister is not running", "NOT_RUNNING"),
            Self::Transport => (-32006, "Mr. Lister did not answer", "TRANSPORT"),
            Self::Other(_) => (-32000, "Mr. Lister refused the request", "HTTP_ERROR"),
        };
        let mut data = json!({ "code": data });
        if let Self::Other(status) = self {
            data["status"] = json!(status);
        }
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message, "data": data },
        })
    }
}

/// The `id` of a JSON-RPC request line; `None` for a notification or
/// unparseable input (which then gets no reply, as the spec says).
fn request_id(line: &[u8]) -> Option<Value> {
    let value: Value = serde_json::from_slice(line).ok()?;
    let id = value.get("id")?;
    if id.is_null() {
        return None;
    }
    Some(id.clone())
}

/// The JSON-RPC payload out of a JSON or SSE answer. The server answers a
/// session call over SSE with one `data:` line (after an empty priming
/// line); the bridge hands the client plain JSON either way. A plain JSON
/// body is forwarded byte for byte.
fn unwrap_sse(bytes: &[u8]) -> Vec<u8> {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return bytes.to_vec();
    };
    if !text.starts_with("event:")
        && !text.starts_with("data:")
        && !text.starts_with('\n')
        && !text.starts_with("\r\n")
        && !text.starts_with(':')
    {
        return bytes.to_vec();
    }
    for line in text.lines() {
        if let Some(data) = line.strip_prefix("data:")
            && !data.trim().is_empty()
        {
            return data.trim().as_bytes().to_vec();
        }
    }
    bytes.to_vec()
}

async fn write_line<W: AsyncWrite + Unpin>(output: &mut W, bytes: &[u8]) -> std::io::Result<()> {
    output.write_all(bytes).await?;
    output.write_all(b"\n").await?;
    output.flush().await
}

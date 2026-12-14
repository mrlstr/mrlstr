//! Layers 1 to 5 in front of rmcp, run in order inside one axum handler:
//! body cap, Host and Origin, pre-auth limits and bearer verification with
//! session binding, Paused, per-token rate limit. Unauthenticated and
//! sessionless requests go to a stateless rmcp service, so an
//! unauthenticated `initialize` creates no session; a verified bearer's
//! `initialize` goes to the session service and the session id it returns
//! is bound to that token id.

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use axum::{
    body::{Body, Bytes},
    extract::{Request, State},
    http::{
        HeaderMap, HeaderName, HeaderValue, Method, StatusCode,
        header::{AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, HOST, ORIGIN, RETRY_AFTER},
        request::Parts,
    },
    response::{IntoResponse, Response},
};
use mrlstr_core::{
    AgentSession, AuditEvent, Error,
    agents::{Agents, authenticate, authenticate_cached},
};
use rmcp::transport::streamable_http_server::{
    SessionManager as _, StreamableHttpServerConfig, StreamableHttpService,
    session::local::LocalSessionManager,
};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use zeroize::Zeroizing;

use super::BODY_CAP;
use crate::Server;

/// Mutating tool calls per token id per second.
pub(crate) const MUTATING_PER_SECOND: u32 = 20;
/// Other requests per token id per second.
pub(crate) const OTHER_PER_SECOND: u32 = 100;
/// Concurrent cold argon2id verifications.
const VERIFY_SLOTS: usize = 4;
/// How much of an oversized body is read before answering 413.
const DRAIN_CAP: usize = 4 * BODY_CAP;
/// Registry entries past which stale session bindings are pruned.
const BINDINGS_PRUNE_AT: usize = 1024;
/// Idle token buckets are dropped once the map grows past this.
const BUCKETS_PRUNE_AT: usize = 256;
const BUCKET_IDLE: Duration = Duration::from_secs(10);
const SESSION_HEADER: HeaderName = HeaderName::from_static("mcp-session-id");
const OPEN_METHODS: [&str; 4] = [
    "initialize",
    "notifications/initialized",
    "ping",
    "tools/list",
];
const PAIRING_TOOLS: [&str; 2] = ["pair_request", "pair_complete"];
const MUTATING_TOOLS: [&str; 6] = [
    "add_items",
    "update_items",
    "delete_items",
    "create_list",
    "context_set",
    "context_delete",
];
const PAUSED_METHODS: [&str; 3] = ["tools/call", "resources/read", "prompts/get"];
const PAUSED_MESSAGE: &str = "Mr. Lister has paused all Agents";
const PAUSED_HINT: &str = "ask the user to resume Agents in Mr. Lister";

/// Timing knobs for the pre-auth path; production uses the defaults.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// How long a cold verification waits for one of the four argon2id
    /// slots before answering 429.
    pub verify_wait: Duration,
    /// Global pre-auth bucket: requests per second with no bearer or a
    /// cache miss.
    pub pre_auth_per_second: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            verify_wait: Duration::from_secs(2),
            pre_auth_per_second: 20,
        }
    }
}

type Cancel = Box<dyn Fn() + Send + Sync>;

/// Everything the handler needs, shared by every request.
pub(crate) struct Shared {
    agents: Arc<Agents>,
    pub(crate) port: u16,
    limits: Limits,
    stateless: StreamableHttpService<Server, LocalSessionManager>,
    sessions: StreamableHttpService<Server, LocalSessionManager>,
    session_manager: Arc<LocalSessionManager>,
    cancel: Cancel,
    /// rmcp session id to the token id that created it.
    bindings: Mutex<HashMap<String, String>>,
    pre_auth: Mutex<super::limits::Window>,
    buckets: Mutex<HashMap<String, super::limits::TokenBuckets>>,
    verify_slots: Semaphore,
    cold_in_flight: AtomicUsize,
    cold_peak: AtomicUsize,
}

impl Shared {
    pub(crate) fn new(agents: Arc<Agents>, port: u16, limits: Limits) -> Self {
        let hosts = vec![format!("127.0.0.1:{port}"), format!("localhost:{port}")];
        let origins = vec![
            "null".to_owned(),
            format!("http://127.0.0.1:{port}"),
            format!("http://localhost:{port}"),
            "http://127.0.0.1:80".to_owned(),
            "http://localhost:80".to_owned(),
        ];
        let base = StreamableHttpServerConfig::default();
        let token = base.cancellation_token.clone();
        let cancel_token = token.clone();
        let cancel: Cancel = Box::new(move || cancel_token.cancel());
        let config = |legacy: bool| {
            let mut config = StreamableHttpServerConfig::default();
            config.cancellation_token = token.clone();
            config.legacy_session_mode = legacy;
            config.json_response = !legacy;
            config.max_request_body_bytes = BODY_CAP;
            config.allowed_hosts.clone_from(&hosts);
            config.allowed_origins.clone_from(&origins);
            config
        };
        let session_manager = Arc::new(LocalSessionManager::default());
        let sessions =
            StreamableHttpService::new(|| Ok(Server), Arc::clone(&session_manager), config(true));
        let stateless = StreamableHttpService::new(
            || Ok(Server),
            Arc::new(LocalSessionManager::default()),
            config(false),
        );
        let now = Instant::now();
        Self {
            agents,
            port,
            limits,
            stateless,
            sessions,
            session_manager,
            cancel,
            bindings: Mutex::new(HashMap::new()),
            pre_auth: Mutex::new(super::limits::Window::new(limits.pre_auth_per_second, now)),
            buckets: Mutex::new(HashMap::new()),
            verify_slots: Semaphore::new(VERIFY_SLOTS),
            cold_in_flight: AtomicUsize::new(0),
            cold_peak: AtomicUsize::new(0),
        }
    }

    pub(crate) fn cancel_sessions(&self) {
        (self.cancel)();
        self.bindings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    pub(crate) fn peak_cold_verifications(&self) -> usize {
        self.cold_peak.load(Ordering::Relaxed)
    }

    fn audit(&self, code: &str, session: Option<&AgentSession>, tool: Option<&str>) {
        // A failed audit write must not change the answer to the Agent.
        let _ = self.agents.record(AuditEvent {
            agent: session.map(AgentSession::agent_id),
            tool: tool.map(str::to_owned),
            ..AuditEvent::now(code)
        });
    }

    fn take_pre_auth(&self) -> Result<(), Duration> {
        self.pre_auth
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take(Instant::now())
    }

    fn take_token_budget(&self, token_id: &str, mutating: bool) -> Result<(), Duration> {
        let now = Instant::now();
        let mut buckets = self.buckets.lock().unwrap_or_else(PoisonError::into_inner);
        if buckets.len() > BUCKETS_PRUNE_AT {
            buckets.retain(|_, bucket| {
                bucket.mutating.idle_since(now) < BUCKET_IDLE
                    || bucket.other.idle_since(now) < BUCKET_IDLE
            });
        }
        let bucket = buckets
            .entry(token_id.to_owned())
            .or_insert_with(|| super::limits::TokenBuckets::new(now));
        if mutating {
            bucket.mutating.take(now)
        } else {
            bucket.other.take(now)
        }
    }

    fn is_bound(&self, session_id: &str, token_id: &str) -> bool {
        self.bindings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(session_id)
            .is_some_and(|bound| bound == token_id)
    }

    async fn bind(&self, session_id: String, token_id: &str) {
        let stale: Vec<String> = {
            let mut bindings = self.bindings.lock().unwrap_or_else(PoisonError::into_inner);
            bindings.insert(session_id, token_id.to_owned());
            if bindings.len() > BINDINGS_PRUNE_AT {
                bindings.keys().cloned().collect()
            } else {
                Vec::new()
            }
        };
        for id in stale {
            let session_id = id.clone().into();
            if !self
                .session_manager
                .has_session(&session_id)
                .await
                .unwrap_or(true)
            {
                self.bindings
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&id);
            }
        }
    }

    fn unbind(&self, session_id: &str) {
        self.bindings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(session_id);
    }

    /// Forget and close every session a token created; called when that
    /// token stops verifying, which is how a revoke reaches the sessions.
    async fn drop_sessions_of(&self, token_id: &str) {
        let dropped: Vec<String> = {
            let mut bindings = self.bindings.lock().unwrap_or_else(PoisonError::into_inner);
            let dropped = bindings
                .iter()
                .filter(|(_, bound)| bound.as_str() == token_id)
                .map(|(session, _)| session.clone())
                .collect::<Vec<_>>();
            for session in &dropped {
                bindings.remove(session);
            }
            dropped
        };
        for session in dropped {
            let _ = self.session_manager.close_session(&session.into()).await;
        }
    }

    /// Verify a presented bearer: cache first, then the pre-auth bucket, a
    /// verification slot, and one argon2id check off the async runtime.
    async fn verify(
        &self,
        presented: &Zeroizing<String>,
        tool: Option<&str>,
    ) -> Result<Arc<AgentSession>, Response> {
        if let Some(session) = authenticate_cached(&self.agents, presented) {
            return Ok(session);
        }
        if let Err(retry) = self.take_pre_auth() {
            self.audit("429", None, tool);
            return Err(rate_limited(retry));
        }
        let permit =
            tokio::time::timeout(self.limits.verify_wait, self.verify_slots.acquire()).await;
        let Ok(Ok(_permit)) = permit else {
            self.audit("429", None, tool);
            return Err(rate_limited(self.limits.verify_wait));
        };
        let in_flight = self.cold_in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.cold_peak.fetch_max(in_flight, Ordering::SeqCst);
        let agents = Arc::clone(&self.agents);
        let token = presented.clone();
        let verified = tokio::task::spawn_blocking(move || authenticate(&agents, &token)).await;
        self.cold_in_flight.fetch_sub(1, Ordering::SeqCst);
        match verified {
            Ok(Ok(session)) => Ok(session),
            Ok(Err(Error::NotPaired)) => {
                if let Some(id) = token_id_of(presented) {
                    self.drop_sessions_of(id).await;
                }
                self.audit("401", None, tool);
                Err(reject(StatusCode::UNAUTHORIZED, "NOT_PAIRED"))
            }
            Ok(Err(_)) | Err(_) => Err(reject(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL")),
        }
    }
}

/// The axum handler for `/mcp`.
pub(crate) async fn handle(State(shared): State<Arc<Shared>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    // Layer 1: a body over the cap is 413, not audited. Up to DRAIN_CAP is
    // read first so a client that is still sending gets the answer instead
    // of a reset; anything past that is cut off while streaming.
    let declared_over = parts
        .headers
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok())
        .is_some_and(|length| length > DRAIN_CAP);
    if declared_over {
        return reject(StatusCode::PAYLOAD_TOO_LARGE, "VALIDATION");
    }
    let bytes = match axum::body::to_bytes(body, DRAIN_CAP).await {
        Ok(bytes) if bytes.len() <= BODY_CAP => bytes,
        _ => return reject(StatusCode::PAYLOAD_TOO_LARGE, "VALIDATION"),
    };
    // Layer 2: before any JSON-RPC parsing.
    if let Err(response) = check_host_origin(&parts, shared.port) {
        shared.audit("403", None, None);
        return response;
    }
    shared.guard(parts, bytes).await
}

impl Shared {
    async fn guard(&self, mut parts: Parts, bytes: Bytes) -> Response {
        let envelope = if parts.method == Method::POST {
            Envelope::peek(&bytes)
        } else {
            Envelope::default()
        };
        if envelope.batch {
            return reject(StatusCode::BAD_REQUEST, "VALIDATION");
        }
        let method = envelope.method.as_deref();
        let tool = envelope.tool.as_deref();
        let pairing =
            method == Some("tools/call") && tool.is_some_and(|t| PAIRING_TOOLS.contains(&t));
        let session_id = parts
            .headers
            .get(SESSION_HEADER)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let bearer = bearer_of(&parts.headers);
        parts.headers.remove(AUTHORIZATION);

        // Layer 3: pairing tools ignore the bearer; anything else with one
        // verifies it; anything without one draws from the pre-auth bucket.
        let session = if let (Some(presented), false) = (&bearer, pairing) {
            match self.verify(presented, tool).await {
                Ok(session) => Some(session),
                Err(response) => return response,
            }
        } else {
            if let Err(retry) = self.take_pre_auth() {
                self.audit("429", None, tool);
                return rate_limited(retry);
            }
            None
        };
        let open = pairing || method.is_some_and(|m| OPEN_METHODS.contains(&m));
        if session.is_none() && (!open || session_id.is_some()) {
            self.audit("401", None, tool);
            return reject(StatusCode::UNAUTHORIZED, "NOT_PAIRED");
        }
        if let (Some(id), Some(verified)) = (&session_id, &session)
            && !pairing
            && !self.is_bound(id, verified.token_id())
        {
            return reject(StatusCode::NOT_FOUND, "NOT_FOUND");
        }

        // Layer 4.
        if method.is_some_and(|m| PAUSED_METHODS.contains(&m)) && self.agents.is_paused() {
            self.audit("PAUSED", session.as_deref(), tool);
            return paused_response(method.unwrap_or_default(), envelope.id);
        }

        // Layer 5.
        if let Some(verified) = &session {
            let mutating =
                method == Some("tools/call") && tool.is_some_and(|t| MUTATING_TOOLS.contains(&t));
            if let Err(retry) = self.take_token_budget(verified.token_id(), mutating) {
                self.audit("429", Some(verified), tool);
                return rate_limited(retry);
            }
        }

        self.dispatch(
            parts,
            bytes,
            session,
            session_id,
            pairing,
            method == Some("initialize"),
        )
        .await
    }

    async fn dispatch(
        &self,
        mut parts: Parts,
        bytes: Bytes,
        session: Option<Arc<AgentSession>>,
        session_id: Option<String>,
        pairing: bool,
        initialize: bool,
    ) -> Response {
        let http_method = parts.method.clone();
        if let Some(verified) = &session {
            parts.extensions.insert(Arc::clone(verified));
        }
        if pairing {
            parts.headers.remove(SESSION_HEADER);
        }
        let opens_session = initialize && session.is_some() && session_id.is_none();
        let request = Request::from_parts(parts, Body::from(bytes));
        if pairing || (session_id.is_none() && !opens_session) {
            return self.stateless.handle(request).await.into_response();
        }
        let response = self.sessions.handle(request).await;
        if opens_session
            && let (Some(created), Some(verified)) =
                (response.headers().get(SESSION_HEADER), &session)
            && let Ok(created) = created.to_str()
        {
            self.bind(created.to_owned(), verified.token_id()).await;
        }
        if http_method == Method::DELETE
            && let Some(id) = &session_id
        {
            self.unbind(id);
        }
        response.into_response()
    }
}

/// What layer 3 reads from a POST body: the envelope, never the arguments.
#[derive(Debug, Default)]
struct Envelope {
    batch: bool,
    method: Option<String>,
    id: Option<Value>,
    tool: Option<String>,
}

impl Envelope {
    fn peek(bytes: &[u8]) -> Self {
        match serde_json::from_slice::<Value>(bytes) {
            Ok(Value::Array(_)) => Self {
                batch: true,
                ..Self::default()
            },
            Ok(Value::Object(mut object)) => {
                let method = object
                    .get("method")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let tool = if method.as_deref() == Some("tools/call") {
                    object
                        .get("params")
                        .and_then(|params| params.get("name"))
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                } else {
                    None
                };
                Self {
                    batch: false,
                    method,
                    id: object.remove("id"),
                    tool,
                }
            }
            _ => Self::default(),
        }
    }
}

fn bearer_of(headers: &HeaderMap) -> Option<Zeroizing<String>> {
    let value = headers.get(AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    Some(Zeroizing::new(token.trim().to_owned()))
}

/// The token id of a well-formed `mrl_<id>_<secret>`; the id is a
/// rate-limit and session key, never logged.
fn token_id_of(presented: &str) -> Option<&str> {
    let rest = presented.strip_prefix("mrl_")?;
    let (id, secret) = rest.split_once('_')?;
    (id.len() == 26 && secret.len() == 52).then_some(id)
}

fn check_host_origin(parts: &Parts, port: u16) -> Result<(), Response> {
    let host = parts
        .headers
        .get(HOST)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
        .or_else(|| parts.uri.authority().map(ToString::to_string));
    let loopback = format!("127.0.0.1:{port}");
    let local = format!("localhost:{port}");
    let host_ok = host
        .as_deref()
        .is_some_and(|host| host == loopback || host.eq_ignore_ascii_case(&local));
    if !host_ok {
        return Err(reject(StatusCode::FORBIDDEN, "FORBIDDEN"));
    }
    if let Some(origin) = parts.headers.get(ORIGIN) {
        let origin = origin.to_str().unwrap_or_default();
        let allowed = [
            "null".to_owned(),
            "http://127.0.0.1".to_owned(),
            format!("http://{loopback}"),
            "http://localhost".to_owned(),
            format!("http://{local}"),
        ];
        if !allowed
            .iter()
            .any(|entry| origin.eq_ignore_ascii_case(entry))
        {
            return Err(reject(StatusCode::FORBIDDEN, "FORBIDDEN"));
        }
    }
    Ok(())
}

/// A rejection that carries nothing but its code.
fn reject(status: StatusCode, code: &str) -> Response {
    (
        status,
        [(CONTENT_TYPE, HeaderValue::from_static("application/json"))],
        format!("{{\"code\":\"{code}\"}}"),
    )
        .into_response()
}

fn rate_limited(retry: Duration) -> Response {
    let mut response = reject(StatusCode::TOO_MANY_REQUESTS, "RATE_LIMITED");
    let seconds = retry.as_secs_f64().ceil().max(1.0);
    if let Ok(value) = HeaderValue::from_str(&format!("{seconds:.0}")) {
        response.headers_mut().insert(RETRY_AFTER, value);
    }
    response
}

fn paused_response(method: &str, id: Option<Value>) -> Response {
    let id = id.unwrap_or(Value::Null);
    let detail = json!({"code": "PAUSED", "message": PAUSED_MESSAGE, "hint": PAUSED_HINT});
    let body = if method == "tools/call" {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "isError": true,
                "content": [{"type": "text", "text": PAUSED_MESSAGE}],
                "structuredContent": detail,
            },
        })
    } else {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": -32000, "message": PAUSED_MESSAGE, "data": detail},
        })
    };
    (
        StatusCode::OK,
        [(CONTENT_TYPE, HeaderValue::from_static("application/json"))],
        body.to_string(),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_peeks_only_the_envelope() {
        let envelope = Envelope::peek(
            br#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"add_items","arguments":{"x":1}}}"#,
        );
        assert!(!envelope.batch);
        assert_eq!(envelope.method.as_deref(), Some("tools/call"));
        assert_eq!(envelope.tool.as_deref(), Some("add_items"));
        assert_eq!(envelope.id, Some(json!(7)));
        assert!(Envelope::peek(b"[]").batch);
        assert!(Envelope::peek(b"not json").method.is_none());
    }

    #[test]
    fn token_id_needs_the_full_shape() {
        let id = "a".repeat(26);
        let secret = "b".repeat(52);
        assert_eq!(
            token_id_of(&format!("mrl_{id}_{secret}")),
            Some(id.as_str())
        );
        assert_eq!(token_id_of(&format!("mrl_{id}_short")), None);
        assert_eq!(token_id_of("nope"), None);
    }
}

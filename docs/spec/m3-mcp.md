# M3: MCP server, pairing, and Grants

Status: Draft · 2026-12-12

Authority: [ADR 0001](../adr/0001-sha256-git-per-space.md),
[ADR 0004](../adr/0004-pathspec-grant-rules.md),
[DECISIONS](../DECISIONS.md) ("M3 design interview", "#10 commits",
"#11 CRUD"), the [M1 core spec](m1-core.md), and the threat model in
[SECURITY-MODEL.md](../../SECURITY-MODEL.md).

## Goal

Let a paired Agent work in the Spaces a human granted it, and nowhere else,
through a loopback MCP server that runs inside the desktop app. Ship the
agent-initiated and human-initiated pairing flows, an Agents page for human
approval, a stdio bridge for clients that only speak stdio, and the 18-tool
contract. Core keeps every permission decision; MCP and desktop stay clients.

## Non-goals

- Proposals, `get_proposal`, `ask_user`, `PROPOSED_INSTEAD` (M4); a Propose
  Grant is storable but cannot write.
- `move_items`, `update_list_schema`, `create_view` (M2/M4); `list_history`,
  `undo_batch`, `restore_list` over MCP (M6); filters and the Grant-filtered
  index query (M2).
- Profile switching (M5), tray and keep-serving (M7), the styled Agents page
  (M5), Audit Events in the Activity Feed (M6).
- Reveal, Secret Field writes, encryption (M9); per-List or custom pathspec
  Grants; OAuth, remote access, or any bind other than `127.0.0.1`.

## Process model and lifecycle

The HTTP server runs inside the desktop app process and serves exactly one
Profile, chosen at launch with `--profile <name>`; the default is the first
directory under `~/MrLister` (sorted by name) that contains `mrlstr.toml`.
`mrlstr-mcp` stays a library:

```rust
pub async fn serve_http(profile: Arc<Profile>, agents: Arc<Agents>, bind: SocketAddr) -> Result<ServerHandle>;
impl ServerHandle { pub fn url(&self) -> &str; pub async fn stop(self) -> Result<()>; }
```

Integration tests call `serve_http` in-process without Tauri. There is no
separate HTTP binary. The server starts when the app starts and stops when the
app quits. `ServerHandle::stop` stops accepting connections, drains in-flight
requests, clears the verification cache, and deletes `~/.mrlstr/mcp.json`.
After a crash the file may remain; the bridge then finds the port refused and
reports "Mr. Lister is not running", exactly as for a missing file.

One app instance serves Agents at a time. Before binding, the server takes an
exclusive lock on `~/.mrlstr/mcp.lock` (`std::fs::File::try_lock`, held for
the life of the `ServerHandle`; the lock file is never deleted). A second
app instance that cannot take the lock serves no Agents: it does not bind,
does not write or delete `mcp.json`, opens `grants.db` read-only, and
disables every mutating Agents command (`pairing_approve`, `pairing_deny`, `pairing_deny_all`,
`agent_create`, `agent_revoke`, `agent_set_grants`, `agents_pause`). Its
Agents page shows state only and says that another Mr. Lister window owns
agent connections, so no Grant change can bypass the serving instance's
verification cache. The OS releases the lock when the
serving process exits, crash included. Single-instance enforcement for the
whole app is M7.

## Discovery file

`~/.mrlstr/mcp.json` is written atomically (temporary file in the same
directory, fsync, rename) after the listener is bound:

```json
{ "url": "http://127.0.0.1:48731/mcp", "profile": "Personal", "version": 1 }
```

`profile` is the served Profile's directory name, never a path and never a
secret; the bridge keys its keychain account from it before it holds a
token. `version` is the file format version. The file holds no token, no
path, and no server version. Mode 0600 on Unix
inside a 0700 `~/.mrlstr`; Windows relies on the user-profile DACL (see
[File permissions](#file-permissions)). The file is a run-time advertisement
only: it is written at start, deleted on clean shutdown, and a missing file
means the server is not running.

The port lives in `grants.db` `settings` under key `mcp_port`
(`Agents::port` and `Agents::set_port`), not in `mcp.json`, so a clean
shutdown never loses it. On first run the server binds port 0, records the
port the OS chose, and binds the recorded port on later starts so HTTP client
snippets stay valid. If the recorded port is taken it binds port 0 again and
records the new port before writing `mcp.json`.

## HTTP boundary

The listener binds `127.0.0.1` only. `serve_http` returns an error before
binding when the address is not `127.0.0.1` (including `::1`, `0.0.0.0`, and
any LAN address). rmcp gains feature `transport-streamable-http-server`; axum
0.8 routes `/mcp` to `StreamableHttpService` with `LocalSessionManager`.
rmcp has no per-request auth hook, so authentication is a tower layer in
front. Layers, outermost first:

| # | Layer | Rejects with |
|---|---|---|
| 1 | Body cap: 1 MiB, enforced while streaming | 413 `{"code":"VALIDATION"}` |
| 2 | Host and Origin check | 403 `{"code":"FORBIDDEN"}` |
| 3 | Pre-auth limits, envelope peek, bearer extraction, `agents::authenticate`, session binding | 400 batch; 429 `{"code":"RATE_LIMITED"}`; 401 `{"code":"NOT_PAIRED"}`; 404 unknown session |
| 4 | Paused check | tool result `PAUSED` |
| 5 | Per-token rate limit | 429 `{"code":"RATE_LIMITED"}` + `Retry-After` |
| 6 | `StreamableHttpService` (rmcp) | JSON-RPC and tool results |

Layer 2: `Host` must equal `127.0.0.1:<port>` or `localhost:<port>`; when
`Origin` is present it must be `null`, `http://127.0.0.1[:port]`, or
`http://localhost[:port]`; a POST must declare `Content-Type:
application/json`, which keeps a page's no-CORS form POST out of every
bucket. Anything else is 403 before any JSON-RPC parsing, and before a byte
of body is read. A body that takes longer than 15 seconds to arrive is 408.
rmcp's own host and origin allowlists are also configured with the same
values as a second net, never as the primary check.

Layer 3 peeks only the JSON-RPC envelope (`method`, `id`, tool `name`);
batches (arrays) are 400. Without `Authorization`, only `initialize`,
`notifications/initialized`, `ping`, `tools/list`, `pair_request`, and
`pair_complete` pass (the header is ignored on the two pairing tools so a
revoked client can pair again). Everything else needs a Bearer Agent Token
that `authenticate` accepts, else a bare 401 with body exactly
`{"code":"NOT_PAIRED"}` and no `WWW-Authenticate` header. Clients find
pairing through the tool list and error hints, not through HTTP auth
negotiation, so no client is prompted into OAuth discovery. On success the layer inserts
`Arc<AgentSession>` into the request extensions.

Before cold token verification, layer 3 checks any presented bearer in the
verification cache, keyed by SHA-256 of the presented token with a
constant-time digest comparison. A hit attaches the `Arc<AgentSession>` and
proceeds to layers 4 and 5 without touching the pre-auth bucket. Only requests
with no bearer or a cache miss draw from the global pre-auth bucket of
20 requests per second; cold verification is limited to four concurrent
argon2id slots. A request that finds no free verification slot waits for
one, then gets 429. A successful cold verification populates the cache.
An unauthenticated flood cannot reduce a paired Agent's 20 mutating and
100 other per-second budgets once that Agent has made one successful call
in the last ten minutes and its cache entry remains valid. The first call
after a cache miss may wait on the pre-auth bucket. An unauthenticated
`initialize` creates no rmcp session; a session is created only once a bearer
verifies.

Layer 4, while Paused, answers every `tools/call` (pairing tools included),
`resources/read`, and `prompts/get` from the peeked `id` with `PAUSED`.
Layer 5 keeps two buckets per token id: 20 mutating calls per second
(`add_items`, `update_items`, `delete_items`, `create_list`,
`context_set`, `context_delete`) and 100 other requests per second; fixed.
Unauthenticated pairing calls fall under the pre-auth bucket and the pairing
flood rules instead. tower-http `SetSensitiveRequestHeadersLayer` marks
`Authorization` sensitive, and no `TraceLayer` logs request headers.

Rejections from layers 1 to 3 carry no body beyond the code. Rejections from
layers 2 to 5 write Audit Events under the `audit` rules below; a 413 from
layer 1 is not audited.

rmcp passes the remaining `http::request::Parts`, extensions included, to
the handler through `RequestContext`. The handler reads the `AgentSession`
from those per-request parts. Authorization is derived from the bearer on
every request and never from the rmcp session: an rmcp session id is
accepted for transport continuity only, and no Actor, Grant, or token is
stored in rmcp session state. A token revoked mid-session gets 401 on its
next request. Layer 3 records the `token_id` that created each
`Mcp-Session-Id`; a request presenting that session id with a different
token gets 404 (session unknown), and revoking a token deletes its sessions
through `Agents::on_revoke`, without waiting for the revoked token's next
request. A failed verification never deletes sessions: the token id is not
secret, so a wrong secret under a live id must not disturb the real Agent.

```mermaid
sequenceDiagram
  participant A as Agent
  participant L as axum layers
  participant G as core::agents
  participant R as rmcp service
  participant D as MCP dispatcher
  participant C as mrlstr-core
  A->>L: POST /mcp tools/call add_items, Bearer mrl_...
  L->>L: body cap, Host and Origin check
  L->>G: authenticate(presented)
  G-->>L: AgentSession (cache hit, or one argon2id check)
  L->>L: Paused check, rate limit (token id)
  L->>R: request + Arc<AgentSession> in extensions
  R->>D: call_tool(params, context with Parts)
  D->>G: ensure_live(session)
  D->>D: resolve "Work/Bugs" against granted Spaces only
  D->>C: space::open(profile, id, actor, Some(grant)) then item::add(..., actor, grant)
  C-->>D: WriteResult or Error
  D-->>A: tool result, or isError {code, message, hint}
```

## Agent Token

Format: `mrl_<token_id>_<secret>`. `token_id` is 128 random bits and
`secret` is 256 random bits, both from the OS CSPRNG (`getrandom` via `rand`
0.10), encoded as RFC 4648 base32, lowercase alphabet `a-z2-7`, no padding:
26 and 52 characters, 83 characters in all. The fixed `mrl_` prefix lets
secret scanners (gitleaks rule in `.gitleaks.toml`) catch leaked tokens.

Storage: the `tokens` row keyed by `token_id` holds the argon2id PHC string of
the secret (m = 19 MiB, t = 2, p = 1, 16-byte salt), `created`, `last_used`
(written at most once a minute), and `revoked_at`. The raw token is returned
once, to `pair_complete` or `agent_create`, and never logged or stored.
`token_id` is an in-memory rate-limit and session key only: it is not
secret, but it is never logged and never written to the audit table, which
records `agent_id`.

Verification: parse the two parts (malformed is `NotPaired`), select the row
by `token_id` joined to its Agent, require `agents.revoked_at IS NULL AND
tokens.revoked_at IS NULL`, run one argon2id verification. Never a scan.
`revoke` sets both `revoked_at` columns in one transaction. Secret buffers are `Zeroizing`; hash and token comparisons use
`subtle` constant-time equality.

Verification cache: in memory inside `Agents`, keyed by SHA-256 of the full
presented token (never the raw token), value `Arc<AgentSession>`, hard TTL ten
minutes from insertion. A hit compares the stored digest in constant time.
Entries for an Agent are dropped on revoke, any Grant change, pause, and
server stop. Required, not optional: argon2id at these parameters costs 30 to
50 ms, and the budget for a warm MCP tool round trip is **< 50 ms**. The cold
path is measured and reported separately.

## The `agents` module (core, MIT)

New module `mrlstr-core::agents` owns `~/.mrlstr/<profile>/grants.db`: a
separate file from `index.sqlite`, so `index::rebuild` can never touch it.
WAL mode, one connection behind a mutex, migrations keyed by `user_version`.
`Agents::open` creates `~/.mrlstr/<profile>/` with mode 0700 and the database
with 0600 when missing. The MCP crate never opens `grants.db` and never
constructs a `Grant`; the desktop app reaches the same module through IPC.
`open` records the owning Profile ULID in `settings` and refuses a database recorded for another Profile, because the state directory is keyed by the data directory name.

M3 Grants are Space-level `Grant::default_rules(space_id, agent, level)`.
The UI offers Read and Write; Propose is storable; Reveal is always false.
Default rules, in order, last match wins (ADR 0004):

| Pathspec | Level |
|---|---|
| `lists/**` | Grant level |
| `context/**` | Grant level |
| `_list.toml` | Propose, except an Added `lists/<slug>/_list.toml` whose List ULID is not in HEAD gets the Grant level |
| `_space.toml` | none |

So a Write Agent writes Items and Context Entries and creates Lists, a Read
Agent reads them and mutates nothing, and changing or deleting an existing
List manifest needs Propose (an M4 Proposal) at every level.

These rules are a core change that T6 makes in `permission.rs`, not existing
behavior: M1 core gives `context/**` Write for every Grant and has no Added
exception.

```sql
CREATE TABLE agents (
  id TEXT PRIMARY KEY,                    -- Agent ULID, also the Actor ULID
  name TEXT NOT NULL,                     -- 1..64 printable chars, checked in Rust
  instance TEXT,
  client_hint TEXT,
  created TEXT NOT NULL,
  revoked_at TEXT
);
CREATE TABLE tokens (
  id TEXT PRIMARY KEY,                    -- token_id, 26 base32 chars
  agent_id TEXT NOT NULL UNIQUE REFERENCES agents(id),
  secret_hash TEXT NOT NULL,              -- argon2id PHC string
  created TEXT NOT NULL,
  last_used TEXT,
  revoked_at TEXT
);
CREATE TABLE grants (
  agent_id TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  space_id TEXT NOT NULL,
  level TEXT NOT NULL CHECK (level IN ('read', 'propose', 'write')),
  reveal INTEGER NOT NULL DEFAULT 0 CHECK (reveal = 0),
  PRIMARY KEY (agent_id, space_id)
);
CREATE TABLE pairing_requests (
  id TEXT PRIMARY KEY,                    -- 128-bit random handle, base32
  name TEXT NOT NULL,
  instance TEXT,
  client_hint TEXT,
  created TEXT NOT NULL,
  expires TEXT NOT NULL,                  -- created + 5 minutes
  state TEXT NOT NULL CHECK (state IN ('pending', 'approved', 'denied', 'completed', 'locked')),
  code_hash TEXT,                         -- SHA-256(salt || code), set on approval
  code_salt BLOB,
  attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts BETWEEN 0 AND 5),
  grants_json TEXT,                       -- levels chosen at approval
  agent_id TEXT REFERENCES agents(id)
);
CREATE TABLE audit (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  at TEXT NOT NULL,
  agent_id TEXT,
  tool TEXT,                              -- one of the 18 tool names or 'other'
  code TEXT NOT NULL,
  space_id TEXT,
  path TEXT,                              -- only when the Agent had Read on it
  count INTEGER NOT NULL DEFAULT 1        -- coalesced repeats
);
CREATE TABLE settings (
  key TEXT PRIMARY KEY CHECK (key IN ('paused', 'mcp_port', 'profile_id')),
  value TEXT NOT NULL
);
```

`audit` is a ring buffer of 10,000 rows per Profile; each insert deletes rows
with `seq` at or below `max(seq) - 10000` in the same transaction. Audit
Events record denials (HTTP 401/403/429, `FORBIDDEN_SPACE`, `LEVEL_TOO_LOW`,
`PAUSED`, `PAIRING_LOCKED`) and security-relevant actions (pairing approved or
denied, Agent created or revoked, Grants changed, pause toggled). A 413 is
not audited. Every denial code (401, 403, 404, 429, `PAUSED`, and the tool
codes such as `FORBIDDEN_SPACE`) is coalesced to one row per (code, Agent id
or `unknown`) per minute carrying a `count`, so a flood cannot cycle the
ring; only the security-action codes are one row each. `tool` is one of the 18 tool names or `other`, never
raw request text. No Item content, no token, no token id, no code. No MCP
tool exposes the audit table.

### Core API

Signature sketches; `Result<T>` is `std::result::Result<T, Error>`.

```rust
// agents: store
pub fn open(profile: &Profile) -> Result<Agents>;
pub fn authenticate(agents: &Agents, presented: &str) -> Result<Arc<AgentSession>>; // a cache hit returns the shared handle
impl Agents {
    pub fn ensure_live(&self, session: &AgentSession) -> Result<()>; // NotPaired or Paused
    pub fn is_paused(&self) -> bool;
    pub fn set_paused(&self, paused: bool, actor: &Actor) -> Result<()>; // human only
    pub fn list(&self) -> Result<Vec<AgentSummary>>;
    pub fn create(&self, input: AgentInput, grants: &[GrantChoice], actor: &Actor) -> Result<IssuedToken>;
    pub fn revoke(&self, agent: Ulid, actor: &Actor) -> Result<()>;
    pub fn set_grants(&self, agent: Ulid, grants: &[GrantChoice], actor: &Actor) -> Result<()>;
    pub fn record(&self, event: AuditEvent) -> Result<()>;
    pub fn audit_recent(&self, limit: usize) -> Result<Vec<AuditEvent>>; // limit <= 100
    pub fn port(&self) -> Result<Option<u16>>;
    pub fn set_port(&self, port: u16) -> Result<()>;
}
// agents: pairing
impl Agents {
    pub fn pair_request(&self, input: AgentInput) -> Result<PairingTicket>;
    pub fn pairing_requests(&self) -> Result<Vec<PairingRequestSummary>>; // newest first
    pub fn approve(&self, request: &str, grants: &[GrantChoice], actor: &Actor) -> Result<PairingCode>;
    pub fn deny(&self, request: &str, actor: &Actor) -> Result<()>;
    pub fn deny_all(&self, actor: &Actor) -> Result<usize>;
    pub fn pair_complete(&self, request: &str, code: &str) -> Result<(IssuedToken, AgentSession)>;
}

/// Private fields; only `authenticate` and `pair_complete` construct one.
pub struct AgentSession { /* actor, token_id, grants, issued */ }
impl AgentSession {
    pub fn actor(&self) -> &Actor;                 // Actor::Agent { id, name }
    pub fn token_id(&self) -> &str;                // rate-limit and session key; never logged
    pub fn grants(&self) -> &[Grant];
    pub fn grant_for(&self, space: Ulid) -> Option<&Grant>;
}
pub struct AgentInput { pub name: String, pub instance: Option<String>, pub client_hint: Option<String> }
pub struct GrantChoice { pub space_id: Ulid, pub level: GrantLevel }
pub struct PairingTicket { pub request_id: String, pub expires_in: Duration }
/// Zeroized on drop; `Debug` prints `PairingCode(******)`.
pub struct PairingCode(Zeroizing<String>);
/// Zeroized on drop; `Debug` prints `IssuedToken(******)`.
pub struct IssuedToken { pub agent_id: Ulid, token: Zeroizing<String> }
impl IssuedToken { pub fn expose(&self) -> &str; }
pub struct AuditEvent { pub at: Timestamp, pub agent: Option<Ulid>, pub tool: Option<String>,
    pub code: String, pub space: Option<Ulid>, pub path: Option<String>, pub count: u32 }
```

Mutating `Agents` methods take a human `Actor` and return `Error::Permission`
with an empty path for an Agent Actor, so an Agent can never approve,
revoke, or re-grant through any route. `approve` and `create` reject unknown
Space ids with `Validation`. Approving with no Space checked is allowed and
yields an Agent with no Grants. D5's `authenticate(profile, presented)` is
realized as `authenticate(&Agents, presented)` because the cache and the
single connection need a long-lived handle opened from the Profile.

New `Error` variants (additive):

```rust
/// The presented Agent Token is missing, malformed, unknown, or revoked.
NotPaired,
/// The Profile is Paused; every Agent call is refused.
Paused,
/// A fixed limit was exceeded; retry after the delay.
RateLimited { retry_after: Duration },
/// A Pairing Request cannot proceed.
Pairing { reason: PairingFailure },

pub enum PairingFailure { Expired, Locked, WrongCode { attempts_left: u8 }, NotApproved }
```

`Expired` covers unknown, denied, expired, and completed requests alike, so
those four are indistinguishable; a 128-bit `request_id` makes probing for
pending or approved ones infeasible.

## Pairing

```mermaid
sequenceDiagram
  participant A as Agent
  participant S as MCP server
  participant G as core::agents
  participant UI as Agents page
  participant H as Human
  A->>S: pair_request(name, instance?, client_hint?) (no token)
  S->>G: pair_request(input)
  G-->>S: {request_id (128-bit), expires_in: 300}
  S-->>A: {request_id, expires_in: 300} (no code)
  UI->>G: pairing_requests_list (poll)
  H->>UI: check Spaces, pick Read or Write, Approve
  UI->>G: pairing_approve(request_id, grants)
  G-->>UI: six-digit Pairing Code (shown once, live region)
  H->>A: tells the Agent the code
  A->>S: pair_complete(request_id, code)
  S->>G: pair_complete(request_id, code)
  G-->>S: Agent Token + AgentSession
  S-->>A: {token, agent_id, grants}
```

Rules:

- The Pairing Code is six digits drawn from the CSPRNG with rejection
  sampling (uniform over 000000 to 999999), generated only at approval,
  shown only in the app window, stored only as a salted SHA-256, and never
  returned by any MCP tool.
- A request expires five minutes after `pair_request`, whatever its state.
  Five wrong codes lock it (`PAIRING_LOCKED`) until it expires. `pair_complete`
  before approval is `VALIDATION` ("not approved yet") and costs no attempt.
- `request_id` is a 128-bit random handle, so a process that guesses or
  watches codes cannot complete a request it did not create.
- Flood limits: at most five pending requests per Profile (the sixth is
  `RATE_LIMITED`, hint "ask the user to clear pending requests"); one
  `pair_request` per ten seconds across the Profile, because loopback carries
  no source identity. `name` and `instance` are 1 to 64 characters of
  printable Unicode with no control, format, or line-separator characters.
- Identity: one Agent row per paired token, displayed `name (instance)`; the
  Actor ULID is the Agent row ULID. A repeated `pair_request` with the same
  name and instance creates a new Agent; nothing rotates silently.
- Defaults: every Space is unchecked; a checked Space defaults to Write, with
  Read as the alternative. Pairing never changes `confirm_deletes`. Agents
  cannot create Spaces.

Pairing Request states:

| State | Entered when | `approve`, `deny` | `pair_complete` returns |
|---|---|---|---|
| `pending` | `pair_request` succeeds | `approve` moves it to `approved` and issues the code; `deny` moves it to `denied` | `NotApproved`, no attempt used |
| `approved` | `approve` on `pending` | `Expired`; no new code | the token for the right code, else `WrongCode { attempts_left }` |
| `completed` | right code on `approved` | `Expired` | `Expired` |
| `locked` | fifth wrong code on `approved` | `Expired` | `Locked` until `expires`, then `Expired` |
| `denied` | `deny` on `pending`, or `deny_all` | `Expired` | `Expired` |
| `expired` | `expires` passes, in any state | `Expired` | `Expired` |

`expired` is not stored: a row past `expires` reads as expired whatever its
stored state, and an unknown `request_id` reads the same. `approve` and
`deny` act only on a `pending` request before `expires`; `deny_all` moves
every `pending` and `approved` request to `denied`. Completion is one
`UPDATE pairing_requests SET state = 'completed' WHERE id = ? AND state =
'approved' AND expires > now`, and the loser of a race gets `Expired`. An
`approved` request survives an app restart unchanged, and its expiry still
applies. While Paused, `pair_request` and `pair_complete` both return
`PAUSED`, so no request completes while Paused.

Human-initiated: Add agent on the Agents page takes name, instance, Spaces,
and levels, calls `agent_create`, and shows the Agent Token once with the
snippet `claude mcp add --transport http mrlstr <url> --header
"Authorization: Bearer <token>"`, for clients that take the header at
configuration time.

## Permission boundary

Where each check runs:

| Check | Runs in | Notes |
|---|---|---|
| Loopback bind, Host, Origin, body cap | `mrlstr-mcp` layers | before JSON-RPC parsing |
| Token validity, revocation | `core::agents::authenticate` | per request; cache invalidated on change |
| Paused | layer 4, then `Agents::ensure_live` | re-checked right before each core call |
| Rate limits, pairing flood | layer 5; `core::agents` | |
| Space access (repository boundary) | core `space::open(.., Some(grant))` | first lock, ADR 0004 |
| Path rules on reads | core file-backed reads | `list::all`/`item::all` omit, `get` denies |
| Path rules on writes | core Writer, implied paths then actual diff | second lock, authoritative; `ChangeKind` from core's tree diff |
| `confirm_deletes` | core Writer | Agent never sets `deletes_confirmed` |
| Batch size, Secret Field omission and write refusal | `mrlstr-mcp` dispatcher | deny-only |

The MCP crate **may**: read the `AgentSession` from the request parts; pick
`session.grant_for(space)` and pass it unchanged to core; resolve names to
ids among granted Spaces; refuse early (deny-only pre-checks such as a
Propose Grant on a write tool, batch size, Secret Field writes); shape and
redact output; map errors; record Audit Events.

The MCP crate **may not**: construct or modify a `Grant`; open `grants.db`;
call `Grant::implicit_human` or pass `None` to `space::open`; use `Index`
reads to answer an Agent except where this spec names a prior Grant check;
read any Space without a Grant; set `CommitRequest::deletes_confirmed`;
allow anything core would deny; or cache authorization outside `Agents`.

Disclosure rules:

- An ungranted Space and a nonexistent Space are indistinguishable: both
  return `FORBIDDEN_SPACE`, by id or by path, and so does a granted Space
  that no longer exists. Name resolution never searches ungranted Spaces.
- A path appears in a message, hint, Audit Event, or `CONFLICT` detail only
  when `grant.level_for(path)` is at least Read. Under default rules
  `_space.toml` is never named.
- Enumerations come from core reads that already omit entries below Read.
- A read `Permission` error whose `level_for(path)` is below Read maps to
  `NOT_FOUND`, so an unreadable Item and an absent Item are indistinguishable.
- Message text is never a core `Display` string; it comes from the mapping
  table in [Error model](#error-model).

Secret Fields (D26): Item payloads omit the key and value of every Field
whose schema has `secret = true`; `list_lists` and `get_list` mark such
Fields `secret: true`. Any write that sets or clears a Secret Field returns
`VALIDATION` with hint "secret writes arrive with encryption (M9)" before
core is called. There is no Reveal path.

Propose (D5): a write tool under a Propose Grant returns `LEVEL_TOO_LOW`
with hint "Proposals arrive in M4" before core is called; core's own
`Permission { level: Propose }` maps the same way.

`confirm_deletes` (D11c): only `delete_items` in a Space with
`confirm_deletes` returns `CONFIRMATION_REQUIRED` (hint "the user must delete
these in Mr. Lister"). There is no Agent-side override. Context Entries are
Agent scratch with TTLs (DECISIONS #12), so `context_delete` never requires
confirmation; core's `context::delete` keeps `deletes_confirmed` set.
M5 Space creation defaults `confirm_deletes` on; the M3 dogfood and test
harness set it `true`.

Limits (D10): at most 500 Items or ids per batch tool call (`VALIDATION`);
1 MiB request body (413); 20 mutating and 100 other calls per second per
token (429). Core's 1 MiB per file and 16 MiB per Commit still apply; a
batch over core's 16 MiB cap is `VALIDATION` from core even under 500 Items.

List manifests (ADR 0004): `Grant::check_commit` (the Writer's check; the
plain `Grant::check` lifts nothing) gives a `lists/<slug>/_list.toml`
whose tree-diff `ChangeKind` is `Added` the Grant level, only if no List
with the same ULID exists in HEAD, so a Write Agent can create a List but
cannot reuse an existing List's id under a new slug. This is a core change
T6 makes in `permission.rs`, not existing behavior. Any other change to a `_list.toml` (`Modified`,
`Deleted`, or either side of `Renamed`) is checked at Propose and fails
with `LEVEL_TOO_LOW` in M3. The exception covers exactly one path shape,
`lists/<one segment>/_list.toml`; a `_list.toml` anywhere deeper stays
Propose. Core computes the `ChangeKind` from the Commit's actual tree diff
against the expected HEAD inside the Writer, so the MCP crate cannot
influence it: claiming a new List over an existing slug produces `Modified`,
not `Added`, and is denied. `level_for(path)` for disclosure still reports
Propose for every `_list.toml`, which is at least Read.

Context Entries (ADR 0004): `context/**` follows the Grant level, a T6
change in `permission.rs` (M1 core gives it Write). A Read
Agent can call `context_get` and `context_list`; `context_set` and
`context_delete` return `LEVEL_TOO_LOW` from core's check, because Read is
observation, never mutation.

## Tool contract

All tools return JSON structured content. Spaces and Lists are addressed by
ULID or path (`"Work"`, `"Work/Bugs"`): an exact slug match first, then an
exact name match, among granted Spaces and readable Lists only; two name
matches are `VALIDATION` ("ambiguous; use the slug or id"). Every tool except
`pair_request` and `pair_complete` can also return `NOT_PAIRED`, `PAUSED`,
and `INTERNAL`; tools taking a Space can return `FORBIDDEN_SPACE`; tools
taking a List can return `NOT_FOUND`. Write tools can return `LEVEL_TOO_LOW`,
`SPACE_DIRTY`, `READ_ONLY_FORMAT`, `RETRY`, `PARTIAL`, and `CONFLICT`.
Write outputs include `batch` (ULID) and `commit` (64-hex OID).

### `pair_request`
In: `name`, `instance?`, `client_hint?` (128 chars). Out: `request_id`,
`expires_in` (300). Level: none. Errors: `VALIDATION`, `RATE_LIMITED`, `PAUSED`,
`INTERNAL`.

### `pair_complete`
In: `request_id`, `code` (six digits; one space allowed). Out: `token`,
`agent_id`, `profile` (the Profile directory name, never a path),
`grants[] {space_id, space_name, level}`. Level: none. Errors:
`PAIRING_EXPIRED`, `PAIRING_LOCKED`, `VALIDATION` (wrong code with
`attempts_left`, or not approved yet), `PAUSED`, `INTERNAL`.

### `whoami`
In: none. Out: `agent_id`, `name`, `instance`, `profile` (the Profile
directory name, never a path), `grants[]`, `server_version`. Level: paired.

### `get_onboarding`
In: none. Out: `prompt` (the `mrlstr:onboarding` text), `version`. Level:
paired. The acceptance path for clients without MCP prompts.

### `list_spaces`
In: none. Out: `spaces[] {id, name, slug, level, read_only}` from
`space::list(profile, actor, session.grants())`. Level: paired.

### `list_lists`
In: `space`. Out: `lists[] {id, name, slug, kind, completable, fields[]
{key, name, type, options, secret}}` from `list::all`. Level: Read.

### `get_list`
In: `list`. Out: as one `list_lists` entry plus `item_count` (from
`item::all`) and `last_commit {oid, when, subject}` or `null` (from `history::log`,
limit 1, with the Grant). Level: Read. Errors: `LEVEL_TOO_LOW`.

### `get_item`
In: `list`, `id`. Out: `{id, title, done?, sort, created, parent?, fields,
body}`, Secret Fields omitted. Level: Read. Errors: `NOT_FOUND`,
`LEVEL_TOO_LOW`, `VALIDATION` (ULID and file name mismatch).

### `query_items`
In: `list`, `filter?`, `sort?`, `limit?` (default 100, max 500), `cursor?`.
Out: `items[]` (as `get_item`), `next_cursor?`. Level: Read. M3 orders by
sort key then ULID from `item::all`; the cursor is opaque (list id, last sort
key, last ULID). Any `filter` or `sort` returns `VALIDATION` with hint
"filters arrive in M2"; a bad cursor is `VALIDATION`.

### `add_items`
In: `list`, `items[] {title, done?, parent?, fields?, body?}` (1..500).
Out: `batch`, `commit`, `items[] {id, title}`. Level: Write. Errors:
`VALIDATION`, including a batch over core's 16 MiB cap even when under 500
Items.

### `update_items`
In: `list`, `patches[] {id, title?, done?, sort?, body?, fields?}` (1..500;
`null` clears `done` or a Field). Out: `batch`, `commit`, `items[]`. Level:
Write. Errors: `NOT_FOUND`, `VALIDATION` (including a batch over core's
16 MiB cap even when under 500 Items).

### `delete_items`
In: `list`, `ids[]` (1..500). Out: `batch`, `commit`, `deleted` (count).
Level: Write. Errors: `CONFIRMATION_REQUIRED`, `NOT_FOUND`.

### `create_list`
In: `space`, `name`, `kind`, `completable?`, `fields?[]`. Out: `batch`,
`commit`, `list {id, slug}`. Level: Write. Creates a new List through
`list::create`, whose Commit adds `lists/<slug>/_list.toml`; core picks a
free slug under the Space write lock, and the Added manifest passes the Write
Grant (see [List manifests](#permission-boundary)). Errors: `VALIDATION`
(bad name, kind, or Field schema), `LEVEL_TOO_LOW` (Read or Propose Grant).
Changing a List's schema or deleting a List is not an M3 tool; both modify
an existing manifest and arrive as M4 Proposals.

### `get_digest`
In: `space`, `since?` (RFC 3339), `max_tokens?`, `cursor?`. Out:
`lists[] {id, name, item_count}`, `changed[] {list, item, title, op, when,
actor}`, `context[] {key, expires}`, `open_proposals: 0`, `truncated`,
`cursor?`. Level: Read. Errors: `VALIDATION` (bad `since` or `cursor`).
`item_count` counts readable Item paths only, for Lists whose `_list.toml`
the Grant can read: from the file-backed read in M3, from the Grant-filtered
index query after M2. Changes come from `history::log` with the Grant;
`title` comes from `item::get` under the Grant and is omitted for deleted or
unreadable Items; `actor` is `{kind, id}` only. `max_tokens` caps `changed`
(estimate four bytes per token) and sets `truncated` and `cursor`. Pinned
notes are M5.

### `context_get`
In: `space`, `key`. Out: `{key, value, author, updated, expires?}`. Level:
Read. Errors: `NOT_FOUND` (absent or expired), `VALIDATION` (bad key).

### `context_set`
In: `space`, `key`, `value` (64 KiB), `ttl_days?` (1..90, default 7). Out:
`batch`, `commit`, `entry` (as `context_get`). Level: Write, through the
Grant level on `context/<key>.md`. Errors: `VALIDATION`, `LEVEL_TOO_LOW`
(Read or Propose Grant).

### `context_list`
In: `space`. Out: `entries[] {key, author, updated, expires?, preview}`
(`preview` is the first 200 characters). Level: Read.

### `context_delete`
In: `space`, `key`. Out: `batch`, `commit`. Level: Write, through the
Grant level on `context/<key>.md`. Context Entries are Agent scratch with
TTLs (DECISIONS #12), so this tool never requires confirmation; core's
`context::delete` keeps `deletes_confirmed` set. Errors: `NOT_FOUND`,
`LEVEL_TOO_LOW` (Read or Propose Grant).

### Resources and prompt

`mrlstr://spaces`, `mrlstr://space/{id}/lists`, `mrlstr://list/{id}/schema`,
`mrlstr://space/{id}/context`, and `mrlstr://space/{id}/digest` return the
same payloads as `list_spaces`, `list_lists`, `get_list` (schema part),
`context_list`, and `get_digest` through the same dispatcher, session, and
Grant. The `mrlstr:onboarding` prompt returns the `get_onboarding` text.
Acceptance is tools-only.

## Error model

Auth and transport failures are HTTP: 400 JSON-RPC batch, 401 not paired or
invalid token (bare, no `WWW-Authenticate`), 403 Host or Origin, 404 rmcp
session unknown or bound to another token, 413 body cap, 429 rate limit
(pre-auth or per token).
After authentication, failures are tool results with `isError: true` and
structured content `{code, message, hint}`. `PROPOSED_INSTEAD` is reserved for M4.

| Core `Error` | Code | Detail |
|---|---|---|
| `Permission { path: "", level: None }` | `FORBIDDEN_SPACE` | no Space name, no id echo beyond the input |
| `NotFound` from `space::open` (granted Space missing on disk) | `FORBIDDEN_SPACE` | the existence of a deleted Space is not the Agent's to learn |
| `Permission { path, level }` on a read, `level_for(path) < Read` | `NOT_FOUND` | unreadable and absent Items are indistinguishable |
| `Permission { path, level }` otherwise | `LEVEL_TOO_LOW` | path named only if `level_for(path) >= Read` |
| `ConfirmationRequired { paths }` | `CONFIRMATION_REQUIRED` | readable paths only |
| `Conflict { items, paths }` | `CONFLICT` | Item ids and readable paths |
| `HeadMoved { .. }` | `RETRY` | hint "retry once" |
| `Published { oid, batch, .. }` | `PARTIAL` | `commit`, `batch`; hint "the change is saved; tell the user" |
| `Format { .. }` | `READ_ONLY_FORMAT` | hint "update Mr. Lister" |
| `DirtyWorktree` | `SPACE_DIRTY` | hint "the user has unsaved external edits" |
| `NotFound` | `NOT_FOUND` | |
| `Validation(msg)` | `VALIDATION` | core message only when it contains no repository or filesystem path; otherwise "invalid request" |
| `NotPaired` | `NOT_PAIRED` (401 at the layer) | |
| `Paused` | `PAUSED` | |
| `RateLimited { retry_after }` | `RATE_LIMITED` (429 at the layer) | `retry_after_ms` |
| `Pairing { Expired }` | `PAIRING_EXPIRED` | |
| `Pairing { Locked }` | `PAIRING_LOCKED` | |
| `Pairing { WrongCode, NotApproved }` | `VALIDATION` | `attempts_left` |
| `Io`, `Repository`, `Parse`, `Serialize`, `Index`, `IndexJson`, `IndexParse` | `INTERNAL` | generic message; detail to the local log only, never a path |

Message text is never a core `Display` string (`Error::Permission` prints
its path); every message comes from this table. T6 owns an allowlist of
`Validation` messages that pass through, verified by
`validation_messages_carry_no_paths`.

`INTERNAL` extends D9's code list for storage and parsing failures. Its
message is fixed ("Mr. Lister could not complete the request") so it never
carries a path, file name, or Space name; the core error detail goes only to
the local log.

## stdio bridge

`mrlstr-mcp-stdio` is spawned by the client from the committed `.mcp.json`,
so no token lives in configuration. It reads `~/.mrlstr/mcp.json`, forwards
each stdio JSON-RPC message to the loopback URL over HTTP, and writes replies
back. Token source, in order: `MRLSTR_TOKEN`, then the OS keychain (`keyring`
4, `v1` feature, platform-native stores only) under service `mrlstr`, account
`<profile>/<client>`, where `--client <name>` defaults from `.mcp.json`.
`<profile>` is the `profile` field of `mcp.json`, so the bridge knows the
account before it holds a token; `pair_complete` and `whoami` return the
same name. The bridge refuses to connect unless the `url` scheme is `http`
and the host is exactly `127.0.0.1`.

The bridge recognizes exactly one payload: a successful `pair_complete`
result, whose `token` it stores in the keychain and then sends as the bearer.
It has no auth, Grant, or tool logic otherwise. Successful HTTP responses
are forwarded byte for byte. HTTP failures are mapped to JSON-RPC error
responses correlated to the request id the bridge forwarded:

| HTTP failure | Error code | Message | Data |
|---|---|---|---|
| 401 | -32001 | Not paired | `{"code":"NOT_PAIRED"}` |
| 403 | -32002 | Forbidden origin | `{"code":"FORBIDDEN_ORIGIN"}` |
| 413 | -32003 | Payload too large | `{"code":"PAYLOAD_TOO_LARGE"}` |
| 429 | -32004 | Rate limited | `{"code":"RATE_LIMITED"}` |
| Connection refused mid-session | -32005 | Mr. Lister is not running | `{"code":"NOT_RUNNING"}` |

403 is reachable only if the bridge itself is misconfigured. On a refused
connection mid-session, the bridge flushes the error response and exits
non-zero. For a notification (no id), it emits nothing, including on failure.
A missing discovery file or refused connection at startup yields one
stdio-side error "Mr. Lister is not running" and a non-zero exit. The token
is never written to stderr, logs, or files.

## Desktop IPC and the Agents page

Twelve Tauri commands, each a thin call into core with the human
Actor of the served Profile. Agents commands call `core::agents`;
`spaces_list` calls `space::list` to supply the approve card's Space catalog:

| Command | Returns |
|---|---|
| `agents_list()` | Agents with name, instance, created, last_used, Grants |
| `pairing_requests_list()` | pending requests, newest first |
| `spaces_list()` | `[{id, name, slug, read_only}]` via `space::list` with the human Actor |
| `pairing_approve(request_id, grants[])` | Pairing Code |
| `pairing_deny(request_id)` | (); calls `Agents::deny`, pending only |
| `pairing_deny_all()` | (); calls `Agents::deny_all`, moves pending and approved requests to denied |
| `agent_create(name, instance, grants[])` | raw Agent Token |
| `agent_revoke(agent_id)` | () |
| `agent_set_grants(agent_id, grants[])` | () |
| `agents_pause(paused: bool)` | () |
| `audit_recent(limit)` | up to 100 Audit Events |
| `server_status()` | `{url, paused}` |

`grants[]` is `[{space_id, level: "read" | "write"}]`. `build.rs` declares
exactly these commands in the app manifest, and
`capabilities/default.json` lists exactly their twelve `allow-*` permissions;
no plugin permissions are added and the CSP is unchanged. The frontend never
receives a hash, salt, or stored secret; the raw token and the Pairing Code
are held for one render and dropped. The page polls `pairing_requests_list`
every two seconds while visible, lists pending requests newest first with
Deny all, announces the Pairing Code in an `aria-live="polite"` region (A0),
and is fully keyboard reachable. In a second instance that does not hold
`mcp.lock`, the seven mutating commands (`pairing_approve`, `pairing_deny`,
`pairing_deny_all`, `agent_create`, `agent_revoke`, `agent_set_grants`,
`agents_pause`) are disabled and the page shows state only. The five
read-only commands (`agents_list`, `pairing_requests_list`, `spaces_list`,
`audit_recent`, `server_status`) remain allowed in a second instance.

## File permissions

`~/.mrlstr/` and `~/.mrlstr/<profile>/` are created 0700; `grants.db` (and
its `-wal` and `-shm` files) and `mcp.json` are 0600 on Unix, set at
creation, not after. On Windows the files inherit the user-profile DACL; a
test reads the effective DACL and fails if any ACE grants access to
`Everyone`, `BUILTIN\Users`, or `Authenticated Users`, which also fails when
the state root sits somewhere permissive.

## M2 transition

`query_items` keeps its M2 input shape (`filter`, `sort`, `limit`, `cursor`)
so M2 fills it without a breaking change. M3 answers from `item::all`, which
reads and parses every Item file under the Grant; a 10,000-Item List costs a
full directory read per call (measured in `query_items_10k_cost`, reported,
not gated). M2 adds a Grant-filtered index query in core and `query_items`
switches to it; index reads stay trusted storage APIs, never Agent-facing
authorization shortcuts.

The switch point is M2's `query::items(reader, space, request, actor, grant)`
(`docs/spec/m2-views.md`, "Core API"), which lands with
[#41](https://github.com/mrlstr/mrlstr/issues/41). When `query_items` moves
onto it: the input gains `group_by?`; the output gains `groups?`,
`groups_omitted?`, and `state` (M2's Index State: committed, dirty, or
stale) alongside `items` and `next_cursor`; and M2's sealed per-process
Cursor replaces the M3 cursor outright, so a cursor minted before the switch
is `VALIDATION` after it. `get_digest` counts move to the same
Grant-filtered index query at that point and report M2's `state` from then
on. `create_view` over MCP
waits for M4: a View lives in an existing `_list.toml`, which the amended
ADR 0004 keeps at Propose. M2 adds `sha2`, `chacha20poly1305`, and a CSPRNG;
T2 reuses that CSPRNG (`rand` through `getrandom`) rather than adding a
second one, and one `Cargo.lock` merge between the milestones is expected.

## Tests and gates

The public seams are `serve_http` in-process with a real HTTP client, the
`agents` API, and temporary SHA-256 Spaces. The full S0 matrix with owners
is in [SECURITY-MODEL.md](../../SECURITY-MODEL.md#verified-in-tests).

| Named test | Gate (S0 bullet) |
|---|---|
| `origin_rejected_dns_rebinding` | Foreign `Origin` and foreign `Host` get 403 before parsing (Origin rejection) |
| `non_loopback_bind_refused` | `0.0.0.0`, `::1`, LAN address fail before bind |
| `revoked_token_denied_next_call` | Revoke between two calls on one rmcp session; second is 401 |
| `forbidden_space_outside_grant` | Ungranted and nonexistent Space, by id and path, give identical `FORBIDDEN_SPACE` |
| `pathspec_refuses_space_manifest_and_traversal` | Session Grant cannot write `_space.toml`; `../` in paths and keys is refused, nothing written |
| `rate_limit_and_payload_caps` | 21st mutating call in a second is 429; 1 MiB + 1 body is 413; 501 Items is `VALIDATION` |
| `paused_refuses_every_call` | Every tool and `pair_request` return `PAUSED`; resume restores |
| `token_never_logged_or_in_discovery` | Grep of captured logs, stderr, `mcp.json`, and audit rows finds neither the token nor its id |
| `pairing_code_rules` | Six digits, five-minute expiry, five attempts then lock, code absent from every MCP reply |
| `token_storage_argon2id_only` | `grants.db` holds a PHC argon2id string, never the secret |
| `state_files_owner_only` | Unix modes 0600/0700; Windows DACL has no broad ACE |
| `secret_fields_omitted` | Payloads omit Secret Fields; writes refused with the M9 hint |
| `mcp_round_trip_warm` | Warm authenticated `get_item`, release, < 50 ms (3x in CI) |
| `authenticate_cold_argon2` | Cold argon2id path measured and reported, not gated |
| `write_grant_adds_list_manifest` | Write Grant `create_list` commits an Added `lists/<slug>/_list.toml` |
| `write_grant_cannot_modify_list_manifest` | Write Grant Commit that modifies, deletes, or renames an existing `_list.toml` is `LEVEL_TOO_LOW`, nothing written |
| `write_grant_cannot_add_duplicate_list_ulid` | Write Grant Commit adding a `_list.toml` whose List ULID exists in HEAD is `LEVEL_TOO_LOW`, nothing written |
| `read_grant_cannot_set_context` | Read Grant `context_set` and `context_delete` are `LEVEL_TOO_LOW`; `context_get` and `context_list` succeed |
| `second_instance_serves_no_agents` | Second `serve_http` in the same state root fails to take `mcp.lock`, binds nothing, leaves `mcp.json` untouched |
| `port_survives_restart` | Stop then start binds the `mcp_port` from `grants.db` although `mcp.json` was deleted |
| `unauthenticated_401_has_no_www_authenticate` | Missing, malformed, and revoked tokens get 401 `{"code":"NOT_PAIRED"}` with no `WWW-Authenticate` header |
| `verification_cache_invalidation` | Cache dropped on revoke, Grant change, pause, server stop, and ten-minute TTL; keyed by SHA-256, never the raw token |
| `bridge_token_keychain_only` | Bridge stores the token only in the keychain under `<profile>/<client>` from `mcp.json`; `MRLSTR_TOKEN` overrides |
| `bridge_maps_http_errors_to_jsonrpc` | T12: 401/403/413/429 and mid-session connection refusal map to correlated JSON-RPC errors; notifications emit nothing; success is byte for byte; refused connection flushes before exit |
| `pre_auth_bucket_limits_401_flood` | Unauthenticated flood past 20 requests per second gets 429; its Audit Events coalesce to one row per code per minute with a count; a cached Agent keeps full per-token throughput during the flood |
| `argon2_concurrency_capped` | At most four argon2id verifications run at once; excess requests wait, then get 429 |
| `session_bound_to_token` | An `Mcp-Session-Id` presented with a different token gets 404; revoking the token deletes its sessions |
| `validation_messages_carry_no_paths` | No `VALIDATION` message contains a repository or filesystem path |

Performance tests follow the M1 pattern: ignored in the correctness suite,
release only, raw limit locally, 3x multiplier in CI on Linux and macOS,
Windows without time assertions, raw `PERF` lines in the PR.

**Done when:** Claude Code pairs through the agent-initiated flow, adds
Items, and gets `FORBIDDEN_SPACE` for a denied Space; Copilot CLI works
tools-only through `.mcp.json` and the bridge, including `get_onboarding`;
every S0 test passes on all three CI OSes; and `SECURITY-MODEL.md` is merged.

## Deliverables and tickets

Tiers are implementation / review. Every worker gets its own worktree
`D:\git\mrlstr-app-wtNN`, commits with `-s` (DCO) and the factory-droid
co-author trailer, works on a branch with a PR and squash merge, never pushes
to main, and runs `code-review` before merge.

| # | Ticket | Impl | Review | Depends on |
|---|---|---|---|---|
| T1 | DCO policy (#37): CONTRIBUTING.md (`git commit -s`, history before adoption exempt), SHA-pinned DCO check workflow, sixth required check | light | light | none |
| T2 | `core::agents` persistence: grants.db schema and migrations, Agent/Token/Grant/Paused/Audit, argon2id, `authenticate`, verification cache, audit coalescing, new crates + deny/Dependabot review list | heavy | heavy | none |
| T3 | `core::agents` pairing: request state machine, code generation, 5-attempt lockout, expiry, flood limits, approve/deny/complete | heavy | heavy | T2 |
| T4 | `Profile::try_lock(timeout)` + re-export `ProfileLock` (#33) | medium | light | none |
| T5 | HTTP server: axum layers (body cap, Host/Origin, bearer, Paused, rate limit), bind refusal, discovery file lifecycle, `serve_http` handle, rmcp feature, pre-auth bucket and argon2id concurrency cap, session-to-token binding, sensitive `Authorization` header | heavy | heavy | T2 |
| T6 | Tool dispatch boundary: session -> Actor + Grants, ULID/path addressing against granted Spaces, core Error -> `{code, message, hint}` mapping, Secret Field omission, `Validation` message allowlist, `pair_request`/`pair_complete`/`whoami`; core `permission.rs`: `context/**` -> Grant level, and `Grant::check` gives an Added `lists/<one segment>/_list.toml` the Grant level only if no List with the same ULID exists in HEAD | heavy | heavy | T3, T5 |
| T7 | Read tools: `get_onboarding`, `list_spaces`, `list_lists`, `get_list`, `get_item`, `query_items`, resources, `mrlstr:onboarding` prompt | medium | light + spec | T6 |
| T8 | Write and context tools: `add_items`, `update_items`, `delete_items`, `create_list`, `context_get/set/list/delete` | medium | light + spec | T6 |
| T9 | `get_digest` | medium | light | T7 |
| T10 | Desktop IPC commands + capabilities | heavy | heavy | T3 |
| T11 | Agents page UI (vanilla TS, A0 live region, keyboard reachable) | medium | light + browser screenshot | T10 |
| T12 | stdio bridge: forward to loopback HTTP, keyring token storage, `MRLSTR_TOKEN` override, not-running error | light | heavy (token storage) | T5 |
| T13 | S0 test matrix: every "verify in tests" bullet as a named test, Windows ACL test, cold-path argon2 timing | light | light | T5, T6 |
| T14 | Docs: real `skills/mrlstr/SKILL.md` (under 200 lines), `.mcp.json`, M1 spec corrections (#34 Conflict paths, `ContextInput` -> real signature), `m1-core.md` Permissions default rules updated to the amended ADR 0004, README status | light | light | T8 |
| T15 | Dogfood (D23) and manual acceptance with Claude Code and Copilot CLI | Will + light | n/a | T11, T12 |

New crates (T2, T5, T12): `argon2` 0.6, `zeroize` 1, `subtle` 2, `keyring` 4
(`v1` feature, native stores only), `axum` 0.8, `rand` 0.10 direct, and
`reqwest` 0.13 without default features as the bridge client. Provenance follows
the S1 pattern; `argon2`, `zeroize`, `rmcp`, `keyring`, and `reqwest` join the
review-on-bump list in `deny.toml` comments and the Dependabot config.

## Design notes

A Pairing Request approved near its five-minute expiry leaves the Agent little
time to complete; expiry still counts from `pair_request`, and the
`PAIRING_EXPIRED` hint tells the Agent to request again.

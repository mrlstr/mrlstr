# Security model

Status: Draft for M3 · 2026-12-12

This document is the S0 threat model for Mr. Lister. It covers the M3 design
in [docs/spec/m3-mcp.md](docs/spec/m3-mcp.md) (loopback MCP server, pairing,
Agent Tokens, Grants, stdio bridge) and the M1 core it relies on. Rows marked
M3 describe planned work owned by the named ticket; they are not implemented
until that ticket merges. Terms follow [GLOSSARY.md](GLOSSARY.md).

## Scope and assets

| Asset | Location | Why it matters |
|---|---|---|
| Space repositories | one SHA-256 Git repository per Space under the Profile directory | authoritative user data and its history |
| `grants.db` | `~/.mrlstr/<profile>/grants.db` (plus `-wal`, `-shm`) | Agents, argon2id token hashes, Grants, Pairing Requests, Paused flag, Audit Events |
| Agent Tokens | raw form only in the Agent's client, the OS keychain, or `MRLSTR_TOKEN` | bearer credential for every MCP call under a Grant |
| Pairing Codes | app memory for one render; salted SHA-256 in `grants.db` | the human's approval step for an Agent-initiated Pairing Request |
| Discovery file | `~/.mrlstr/mcp.json` | tells clients the loopback URL and the Profile directory name; holds a format version, but no token, path, or server version |
| Keychain entries | OS keychain, service `mrlstr`, account `<profile>/<client>` | stdio bridge token storage |
| Profile manifest | `mrlstr.toml` at the Profile root | selects which Spaces and settings one Profile owns |

The disposable SQLite index is not an asset: it is rebuilt from the Space
repositories and is never an authorization source for Agents.

## Trust boundaries

```mermaid
flowchart LR
  subgraph AgentSide["Agent process (untrusted)"]
    A[Agent / MCP client]
    B[stdio bridge<br/>mrlstr-mcp-stdio]
  end
  subgraph App["Desktop app process (trusted)"]
    H[loopback HTTP 127.0.0.1<br/>axum layers]
    M[mrlstr-mcp crate<br/>dispatcher]
    C[mrlstr-core<br/>agents, Writer, reads]
    UI[Desktop UI<br/>Agents page via IPC]
  end
  subgraph Disk["User profile on disk"]
    G[(grants.db)]
    S[(Space repositories)]
    D[mcp.json discovery file]
  end
  K[OS keychain]
  A -- stdio JSON-RPC --> B
  B -- HTTP + Bearer --> H
  A -- HTTP + Bearer --> H
  B -. reads URL .-> D
  B -- token --> K
  H --> M
  M -- AgentSession + Grant --> C
  UI -- 12 Tauri commands --> C
  C --> G
  C --> S
  H -. writes on start, deletes on stop .-> D
```

Boundaries, from least to most trusted:

1. Agent to server. Everything an Agent sends is untrusted input. The HTTP
   layers check transport properties; core decides every permission.
2. stdio bridge. Runs in the client's process tree with the user's rights. It
   forwards bytes and stores one token; it holds no authorization logic.
3. `mrlstr-mcp` to `mrlstr-core`. The MCP crate may only deny early; it never
   constructs a Grant, never opens `grants.db`, and never passes `None` to
   `space::open`. Core checks the Space boundary and the tree-diff pathspec
   (ADR 0004), so an MCP bug cannot widen access.
4. Desktop UI to core. The webview reaches core only through twelve Tauri
   commands listed in the capability file; no plugin is exposed; CSP unchanged.
5. Disk. Files are protected by the operating system account boundary
   (0600/0700 on Unix, user-profile DACL on Windows).

## Out of scope

- A malicious local administrator or root user.
- A compromised operating system, kernel, or hypervisor, including malware
  running as the same user with debugger or memory access to the app.
- An unlocked insider: a person using the signed-in, unlocked session.
- Sync, Backups and Devices, and remote transport (M9 and later).
- Encryption at rest, Secret Field encryption, and Reveal (M9).
- Multi-user machines beyond file permissions and the bearer token: another
  local account is in scope only for reading our files and calling the port.
- OAuth, remote access, and any bind other than `127.0.0.1`.
- Corporate and Ephemeral Profiles, leased keys, and wipe (M11).

## STRIDE by surface

Status values: **M1 shipped**, **M3 Tn** (planned, owning ticket), or a
later milestone.

### MCP endpoint

| | Threat | Mitigation | Status |
|---|---|---|---|
| S | Web page in a browser calls the port (CSRF, DNS rebinding) | `Host` must be `127.0.0.1:<port>` or `localhost:<port>`; `Origin`, if present, must be `null` or loopback; else 403 before JSON-RPC parsing | M3 T5 |
| S | Another local process presents a stolen or guessed token | 384 random bits; token id selects one row; one argon2id check; a token is refused unless both its Agent and its token row are unrevoked, and revoke sets both in one transaction | M3 T2 |
| T | Agent writes outside its Grant (other Space, `_space.toml`, `../`) | core `space::open` with the session Grant, then Writer checks implied paths and the actual tree diff | M1 shipped (core checks), M3 T6 (rule change, wiring) |
| T | Authorization reused from an rmcp session after revoke | bearer re-authenticated on every request; no Actor or Grant in rmcp session state; each `Mcp-Session-Id` is bound to the token that created it, another token gets 404, and revoke deletes the token's sessions | M3 T5 |
| R | Agent denies a denied action happened | 401, 403, 429, `FORBIDDEN_SPACE`, `LEVEL_TOO_LOW`, `PAUSED`, and `PAIRING_LOCKED` write Audit Events (time, Agent, tool name or `other`, code, Space), with every denial code coalesced per code and Agent per minute with a count, and only security actions one row each; 413 is not audited; Commits carry the Actor | M3 T2, M1 shipped (Actor in Commits) |
| I | Enumerating ungranted Spaces or hidden paths | ungranted and nonexistent Spaces both `FORBIDDEN_SPACE`; a granted Space missing on disk is also `FORBIDDEN_SPACE`; an unreadable Item is `NOT_FOUND` like an absent one; paths named only with Read; messages come from the mapping table, never a core `Display` string, and `VALIDATION` passes a core message only when it holds no path; 401 body is only `{"code":"NOT_PAIRED"}`, no version | M3 T6, T5 |
| I | Secret Field values reach an Agent | payloads omit Secret Fields; writes refused with the M9 hint | M3 T6 |
| I | Token leaks through request tracing | tower-http `SetSensitiveRequestHeadersLayer` marks `Authorization` sensitive; no `TraceLayer` header logging; `IssuedToken` `Debug` prints `IssuedToken(******)`; the token id is never logged or audited | M3 T2, T5 |
| D | Flooding with large or many requests | 1 MiB body cap; 500 Items per call; 20 mutating and 100 other calls per second per token; core 1 MiB per file, 16 MiB per Commit | M3 T5, T6; M1 shipped (core caps) |
| D | Unauthenticated flood (401s, sessions, argon2id work, audit ring churn) | bearer cache lookup first (SHA-256, constant-time comparison); a hit attaches the AgentSession and bypasses the pre-auth bucket for layers 4 and 5; only missing bearers and cache misses draw from the global 20 requests/s bucket and cold verification's four argon2id slots, others wait then 429; successful cold verification populates the cache; a cached Agent keeps its full 20/100 per-second budgets during a flood, while its first call after a cache miss may wait on the pre-auth bucket; unauthenticated `initialize` creates no session; 401/403/429/`PAUSED` Audit Events coalesced per minute | M3 T2, T5 |
| E | Agent approves itself, re-grants, or unpauses | mutating `Agents` methods require a human Actor; no MCP tool reaches them; Paused re-checked before each core call | M3 T2, T6 |
| E | Read Agent writes Context Entries | amended ADR 0004 gives `context/**` the Grant level, so Read cannot set or delete; test `read_grant_cannot_set_context` | M3 T6 (rule change) |
| E | Write Agent rewrites a List by adding a manifest that reuses its ULID | the Added `_list.toml` exception applies only if no List with the same ULID exists in HEAD; test `write_grant_cannot_add_duplicate_list_ulid` | M3 T6 (rule change) |

### Pairing flow

| | Threat | Mitigation | Status |
|---|---|---|---|
| S | Impostor process files a Pairing Request named like a real client | human approves in the app; card shows name, instance, client hint, and time; Spaces start unchecked | M3 T3, T11 |
| S | Local process completes someone else's request | `request_id` is a 128-bit random handle; the code is bound to it | M3 T3 |
| T | Agent approves its own request | Pairing Code is generated only at approval and shown only in the app window; no tool returns it | M3 T3, T6 |
| I | Code guessing | six digits from the CSPRNG with rejection sampling (uniform over 000000 to 999999); five wrong codes lock the request; five-minute expiry from `pair_request` | M3 T3 |
| I | Probing which `request_id` values exist | unknown, denied, expired, and completed requests are indistinguishable (`PAIRING_EXPIRED`); a 128-bit `request_id` makes probing for pending or approved ones infeasible | M3 T3 |
| I | Code or token leaks from storage or UI | code stored as salted SHA-256; raw token returned once; core-owned buffers are zeroized, HTTP and JSON buffers are not; frontend never sees a hash | M3 T3, T10 |
| D | Request flood buries the human | five pending requests per Profile; one `pair_request` per ten seconds; Deny all; names 1 to 64 printable characters | M3 T3, T11 |
| E | Pairing while Paused | `pair_request` and `pair_complete` return `PAUSED` | M3 T5 |

### Discovery file

| | Threat | Mitigation | Status |
|---|---|---|---|
| S | Attacker writes a fake `mcp.json` pointing clients at its own listener | 0700 `~/.mrlstr`, 0600 file, Windows DACL test; the URL is always `127.0.0.1` | M3 T5, T13 |
| T | Partial write leaves a corrupt file | temporary file, fsync, rename | M3 T5 |
| I | File leaks a credential | holds only `{url, profile, version}`, where `profile` is a directory name; test asserts no token or token id | M3 T5, T13 |
| D | Stale file after a crash; second app instance | bridge treats a refused port like a missing file; the serving instance holds `~/.mrlstr/mcp.lock`, and a second instance binds nothing, leaves `mcp.json` alone, opens `grants.db` read-only, and disables every mutating Agents command; test `second_instance_serves_no_agents` | M3 T5, T10, T12 |

### stdio bridge

| | Threat | Mitigation | Status |
|---|---|---|---|
| S | Bridge sends the token to a non-loopback URL | bridge refuses unless the `mcp.json` URL scheme is `http` and the host is exactly `127.0.0.1` | M3 T12 |
| T | Bridge alters or filters traffic | successful HTTP responses forwarded byte for byte; HTTP failures mapped to request-id-correlated JSON-RPC errors per the spec; notifications emit nothing; recognizes only a successful `pair_complete` result for token storage | M3 T12 |
| I | Token on disk, in config, stderr, or logs | token comes from `MRLSTR_TOKEN` or the native OS keychain; never written to files, stderr, or logs | M3 T12 |
| I | Weak keychain backend | `keyring` with platform-native backends only; no file fallback | M3 T12 |
| E | Bridge authorizes anything | no auth or Grant logic; the server authenticates every request | M3 T12 |

### Proposal branches (M4, design only)

| | Threat | Mitigation (design) | Status |
|---|---|---|---|
| S | Agent forges another Actor's Proposal | Proposal author is the authenticated Actor, set in core | M4 |
| T | Agent writes to the main branch through a Proposal ref | core creates and names Proposal branches; Agents cannot name refs; merge runs through the Writer with full checks | M4 |
| T | Agent changes a List schema silently | changing or deleting an existing `_list.toml` requires Propose under ADR 0004, so schema changes always become Proposals for human review | M1 shipped (Propose rule), M3 T6 (rule change: Added exception), M4 (flow) |
| I | Proposal content renders as active HTML | Agent content shown as text or sanitized Markdown | M4, S2 (M7) |
| D | Proposal spam | per-token rate limits; pending-Proposal cap to be set in M4 | M4 |

### File watcher (hostile edit on disk)

| | Threat | Mitigation | Status |
|---|---|---|---|
| T | Another process edits Space files so the next Agent write commits them | dirty-worktree rule: any tracked or staged difference, in-progress repository operation, or untracked file under `lists/`, `context/`, or `_space.toml` blocks every write | M1 shipped |
| T | Concurrent commit or ref change races a write | the Writer publishes with a compare-and-swap on HEAD; a moved HEAD returns `HeadMoved` (`RETRY`) | M1 shipped |
| T | Watcher turns an external edit into a Commit | the watcher only updates the index; it never commits | M1 shipped |
| E | Edited `_space.toml` changes the Space `id` so an old Grant authorizes a different Space | Space `id` is immutable; the write path rereads the manifest and rejects a changed `id` | M1 shipped |
| T | Symlink swapped in after path validation | no-symlink check repeated immediately before each worktree write or removal | M1 shipped |
| I | Hostile files hidden from the user | malformed managed content, symlinks, and non-regular files fail loudly; unknown files are reported as ignored | M1 shipped |
| D | Event storms | per-Space quiet window; bounded subscriber queues drop the newest event and report counts | M1 shipped |

### Profiles

| | Threat | Mitigation | Status |
|---|---|---|---|
| S | Grants from one Profile used in another | `grants.db` per Profile; server serves one Profile chosen at launch; no switching in M3 | M3 T2, T5 |
| T | Agent edits `grants.db` or the Profile manifest | neither is inside a Space repository; Agents reach disk only through core with a Grant | M1 shipped (Space boundary), M3 T2 |
| I | Tokens or credentials stored in a Space | tokens live in `grants.db` (hashed) or the keychain; Keychain References hold pointers only; S2 grep test | M3 T2, M7 (S2) |
| T | Space path escapes the Profile directory | Profile path containment validated before discovery | M1 shipped |
| D | Index rebuild destroys Grants | `grants.db` is a separate file; `index::rebuild` never touches it | M3 T2 |

### Updater (M2 readiness gate, design only)

| | Threat | Mitigation (design) | Status |
|---|---|---|---|
| S | Fake update server or tampered package | Tauri updater signatures; signing key generated offline; public key in the repository | M2 gate |
| T | Unsigned platform binaries | macOS notarization and Windows signing before any build leaves the maintainer's machine | M2 gate, M3 done criteria |
| T | Supply chain compromise | SHA-pinned Actions, build provenance attestation, SBOM, `cargo deny`, review on bump for `argon2`, `zeroize`, `rmcp`, `keyring`, `reqwest`, `rand`, `getrandom` | M0 shipped (S1), M3 T2 (review list) |
| D | Rollback to a vulnerable version | updater refuses versions older than installed | M2 gate |

## Verified in tests

Each S0 "verify in tests" bullet maps to one named test. The implementing
ticket owns the behavior; T13 owns the matrix and the cross-OS run.

| S0 bullet | Test | Owner |
|---|---|---|
| `Origin` rejection, including DNS rebinding (foreign `Host`) | `origin_rejected_dns_rebinding` | T5, T13 |
| Non-loopback bind refused (`0.0.0.0`, `::1`, LAN) | `non_loopback_bind_refused` | T5, T13 |
| Revoked token denied on the next call, same rmcp session | `revoked_token_denied_next_call` | T2, T5, T13 |
| `FORBIDDEN_SPACE` outside the Grant, by id and path, identical for nonexistent Spaces | `forbidden_space_outside_grant` | T6, T13 |
| Pathspec guard refuses `_space.toml` and `../` | `pathspec_refuses_space_manifest_and_traversal` | T6, T8, T13 |
| Rate limit and payload caps (429, 413, 501 Items) | `rate_limit_and_payload_caps` | T5, T6, T13 |
| Paused state refuses every call, resume restores | `paused_refuses_every_call` | T2, T5, T13 |
| Neither the token nor its id in any log, stderr, audit row, or discovery file | `token_never_logged_or_in_discovery` | T2, T5, T12, T13 |
| Pairing Code: six digits, five-minute expiry, five attempts then lock, never in an MCP reply | `pairing_code_rules` | T3, T6, T13 |
| Token storage: argon2id PHC only, never the secret | `token_storage_argon2id_only` | T2, T13 |
| Write Grant adds a new List manifest | `write_grant_adds_list_manifest` | T6, T8, T13 |
| Write Grant cannot modify, delete, or rename an existing List manifest | `write_grant_cannot_modify_list_manifest` | T6, T13 |
| Write Grant cannot add a List manifest whose ULID exists in HEAD | `write_grant_cannot_add_duplicate_list_ulid` | T6, T13 |
| Read Grant cannot set or delete Context Entries | `read_grant_cannot_set_context` | T6, T8, T13 |
| `VALIDATION` messages carry no repository or filesystem path | `validation_messages_carry_no_paths` | T6, T13 |
| Second instance serves no Agents (`mcp.lock`) | `second_instance_serves_no_agents` | T5, T13 |
| Port persists in `grants.db` across restart | `port_survives_restart` | T2, T5, T13 |
| 401 is bare: no `WWW-Authenticate` header | `unauthenticated_401_has_no_www_authenticate` | T5, T13 |
| rmcp session bound to the token that created it | `session_bound_to_token` | T5, T13 |
| Pre-auth bucket limits a 401 flood; Audit Events coalesce; a cached Agent keeps full per-token throughput during the flood | `pre_auth_bucket_limits_401_flood` | T2, T5, T13 |
| argon2id verifications capped at four concurrent | `argon2_concurrency_capped` | T5, T13 |
| Owner-only files: 0600/0700 on Unix; Windows DACL has no `Everyone`, `Users`, or `Authenticated Users` ACE | `state_files_owner_only` | T2, T5, T13 |
| Verification cache dropped on revoke, Grant change, pause, server stop, and ten-minute TTL; keyed by SHA-256, never the raw token | `verification_cache_invalidation` | T2, T13 |
| Secret Fields omitted and writes refused | `secret_fields_omitted`, `list_addressing_and_secret_fields_omitted` | T6, T13 |
| Bridge stores the token only in the keychain; `MRLSTR_TOKEN` override | `bridge_token_keychain_only` | T12 |
| Bridge maps 401/403/413/429 and mid-session connection refusal to correlated JSON-RPC errors; notifications emit nothing; success is byte for byte; refused connection flushes before exit | `bridge_maps_http_errors_to_jsonrpc` | T12 |
| Cold argon2id path measured, not gated | `authenticate_cold_argon2` | T2, T13 |
| Warm round trip < 50 ms | `mcp_round_trip_warm` | T5, T13 |

All tests run on Linux, macOS, and Windows in CI. Performance tests follow the
M1 pattern (release only, 3x multiplier in CI, no time assertions on Windows).

## Residual risks

- **Loopback is shared by every local account.** Any local user or process can
  reach the port and file Pairing Requests. The bearer token is the real
  control; flood limits bound the noise, and a human must approve each card.
- **Same-user processes.** A process running as the user can read files the
  user can read, including client configuration that holds a token from the
  human-initiated flow, and on some platforms the keychain entry without a
  prompt. Revoke is the remedy; this sits close to the out-of-scope line.
- **Verification cache window.** A cached session lives up to ten minutes.
  Revoke, Grant change, pause, and stop clear it, but a request already past
  authentication may finish after a revoke. SHA-256 digests of live tokens
  sit in process memory.
- **Keychain backend trust.** Token safety in the bridge equals the platform
  keychain's access policy (Linux Secret Service unlocks per session).
- **Host header on IPv6 literals.** Only `127.0.0.1:<port>` and
  `localhost:<port>` are accepted; a client that resolves `localhost` to
  `::1` or sends `[::1]:<port>` fails closed (availability, not exposure).
- **`request_id` in client logs.** Agents may log the `request_id`. It alone
  cannot complete pairing without the code shown only in the app, and the
  five-attempt lock bounds guessing, but a process that sees both the log and
  the app window could race the real Agent.
- **Pairing card spoofing.** A local process can choose any `name`. The human
  must match the card to the Agent they are working with.
- **Port squatting.** Another local account can bind the recorded port while
  the app is down and receive a bearer from an HTTP client configured with
  the header; loopback is shared by all local users. The bridge's
  `127.0.0.1`-only rule does not prevent this.
- **Pairing Code brute force from `grants.db`.** A reader of `grants.db` can
  brute-force a salted SHA-256 six-digit code within the five-minute window.
  Mode 0600 limits who can read it, and the code is useless without the
  `request_id` and an `approved` request.
- **Windows protection is inherited.** No explicit DACL is set; a test catches
  a permissive state root but cannot prevent a later ACL change.
- **Index reads are trusted.** Agent-facing reads use `query::items`, which binds
  the Grant and filters every Item path with batched refill in one snapshot.
  Page and explicit-rule Group examination caps apply only after a readable
  Item is found; wholly denied Lists return no rows, no Cursor, and empty
  requested counts, like empty Lists. Undeclared select `eq` and `in` operands
  are accepted only when a readable Item holds them in that snapshot; denied-only
  and unknown values produce the identical Validation message.

## Cursor entropy dependency provenance

Index reader configuration uses rand 0.10 (Rust Rand project,
https://github.com/rust-random/rand, MIT OR Apache-2.0) from crates.io with
Cargo.lock checksums. SysRng fills the 32-byte process-local Cursor secret from
OS entropy through getrandom 0.4. Entropy failure aborts open with an I/O error;
Debug redacts the secret and it is never persisted. Review rand and getrandom
bumps for OS entropy behavior and supported platforms; deny.toml and Dependabot
carry the same review note. Cursor sealing uses a fresh 24-byte OS nonce for
each token; entropy failure returns an I/O error and never emits a token.

sha2 0.11 (RustCrypto, https://github.com/RustCrypto/hashes, MIT OR Apache-2.0)
comes from crates.io with Cargo.lock checksums. SHA-256 hashes a canonical
request into Cursor associated data, never Item secrets. Hashing is infallible;
serialization failures propagate rather than authenticating another request.
Review bumps for digest API, backend selection, and supported platforms.

chacha20poly1305 0.11 (RustCrypto, https://github.com/RustCrypto/AEADs,
MIT OR Apache-2.0) comes from crates.io with Cargo.lock checksums.
XChaCha20-Poly1305 seals Cursor values under the ReaderFactory's process-local
secret, including anchors the Grant cannot Read. Authentication or decoding
failure is the same Validation response. No sealing secret is persisted.
Review bumps for nonce handling, associated data, constant-time behavior,
upstream audits, and platform support.

base64 0.22 (https://github.com/marshallpierce/rust-base64,
MIT OR Apache-2.0) comes from crates.io with Cargo.lock checksums.
Unpadded URL-safe encoding wraps nonce and ciphertext. Decoding is bounded to
4 KiB before allocation; invalid encoding is the generic Cursor Validation.
Review bumps for alphabet, padding, allocation bounds, and decoder strictness.

proptest 1 (https://github.com/proptest-rs/proptest, MIT OR Apache-2.0)
comes from crates.io with Cargo.lock checksums and is a dev-dependency only.
It generates bounded query schemas, Items, Filters, Sorts, Groups, and Page
sizes to compare SQL with the Rust oracle. Failed cases fail the suite and
are shrunk for a plain regression test. Review bumps for generator bounds,
shrinking, reproducibility, and test runtime; it never runs in production.

## HTTP boundary dependency provenance

axum 0.8 (Tokio project, https://github.com/tokio-rs/axum, MIT) comes from
crates.io with Cargo.lock checksums, built with only the `http1` and `tokio`
features. It binds the loopback listener and runs the one handler that
applies the body cap, Host and Origin check, bearer verification, Paused
check, and per-token budgets before rmcp sees a request. Review bumps for
body collection limits, header parsing, graceful shutdown, and default
feature changes.

tower-http 0.7 (Tower project, https://github.com/tower-rs/tower-http, MIT)
comes from crates.io with Cargo.lock checksums, built with only the
`sensitive-headers` feature, which marks `Authorization` sensitive so no
tracing layer prints it; the handler also removes the header before rmcp
receives the request. Review bumps for the sensitive-header set and any new
default feature.

reqwest 0.13 (https://github.com/seanmonstar/reqwest, MIT OR Apache-2.0) is
a dev-dependency only, with no default features, used as the HTTP client in
the server tests. It never ships; review bumps for test behaviour only.

## Reporting

Report vulnerabilities through the process in [SECURITY.md](SECURITY.md):
GitHub private vulnerability reporting, 90-day disclosure window.

## stdio bridge dependency provenance

keyring 4 (Open Source Contributors, https://github.com/open-source-cooperative/keyring-rs,
MIT OR Apache-2.0) comes from crates.io with Cargo.lock checksums, built with
only the `v1` feature: the Apple keychain, Windows credential manager, and
Secret Service native stores, with no file-backed fallback. The stdio bridge
stores one Agent Token per `<profile>/<client>` under service `mrlstr`, so
the token never lives in `.mcp.json` or any file this repository ships.
reqwest 0.13 (Sean McArthur, https://github.com/seanmonstar/reqwest,
MIT OR Apache-2.0) is the bridge's HTTP client with no default features, so
no TLS, proxy, cookie, or compression code paths are compiled in; the bridge
refuses any URL that is not plain HTTP on exactly `127.0.0.1`. Both crates sit
in the review-on-bump list in `deny.toml` and the Dependabot `security-review`
group, and `cargo deny` checks their advisories and licenses on every push.

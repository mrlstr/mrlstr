# Mr. Lister

Your lists. Your files. Mr. Lister is a local-first list workspace for people
and their agents. Each space owns a small SHA-256 Git repository of readable
files, with a disposable SQLite index for queries. The shared Rust core will
own writes and enforce grants; the desktop and MCP layers are clients of that
core. Backups and Devices will add encrypted sync without taking ownership of
your data.

## Status

M0 foundation plus M1 manifests and documents: validated Profile/Space/List TOML,
Item and Context Entry Markdown, canonical serialization, portable slugs, and a
repository-backed forward-format write gate, plus attributed SHA-256 Commits
with Actor/Batch/Op trailers, the dirty-worktree rule, and the ADR 0004
tree-diff permission check. Profile/Space creation, List/Field/Item CRUD,
fractional ordering, and same- or cross-Space moves use that write seam.
Secret envelopes are reserved only;
encryption is not implemented. Completable Lists support optional `done`.
Empty sync modules remain scaffolds.
The core `agents` module stores Agents, Grants, Paused, and Audit Events in
the Profile's private `grants.db`, verifies argon2id-hashed Agent Tokens, and
runs the Pairing Request state machine (codes, lockout, expiry, flood limits).
`mrlstr_mcp::serve_http` serves one Profile over loopback Streamable HTTP
with bearer verification, Host and Origin checks, body and rate caps, the
`mcp.json` discovery file, pairing over MCP, and eighteen tools behind the
Grant-checked dispatch boundary. The desktop app's Agents page approves
pairing, issues and revokes Agents, edits Grants, pauses all Agents, and shows
the audit trail. `mrlstr-mcp-stdio` forwards a stdio client to that loopback
server, keeping the Agent Token in the OS keychain; the committed `.mcp.json`
and `skills/mrlstr/SKILL.md` configure Claude Code. No sync yet.
The disposable format-2 SQLite index supports transactional incremental
synchronization, rebuilds, three-valued Index State, and presence-only Secret
Fields. ReaderFactory opens independent IndexReader handles without taking the
writer mutex; each call reads one snapshot and idle readers hold no transaction.
Core Context Entries support shared Read, persisted TTL, and bounded writes.
M2 queries now compile a strict Filter AST from the index snapshot, order and
group Items, and return Read-filtered Pages with sealed Cursors and Index State.
The public Rust oracle and 256-case property harness verify SQL results and
paging. Saved Views and the release pipeline remain separate M2 work.

## Layout and profiles

- `crates/mrlstr-core`: domain, manifests, Item/Context Entry documents, slugs,
  format policy, Space handle, repository, Actors, pathspec Grants, the
  attributed commit seam (`commit`), Commit subjects, SHA-256 OIDs, index
  foundation, Profile persistence (`profile`), Space creation/discovery (`space`),
  List/Field CRUD (`list`), Item CRUD and moves (`item`), fractional ordering
  (`fractional`), and profile paths (MIT).
- `crates/mrlstr-mcp` and `crates/mrlstr-mcp-stdio`: MCP server and stdio bridge (MIT).
- `crates/mrlstr-sync`: future Backups and Devices (FSL-1.1-MIT).
- `apps/desktop`: desktop shell (FSL-1.1-MIT).
- `docs/adr`: architectural decisions.
- Profile data: `~/MrLister/<profile>/`; private state: `~/.mrlstr/<profile>/`.
  The profile manifest is not a parent repository. Each space is independent.
- `mrlstr-core::index`: format-2 EAV projections, Index State, `ReaderFactory`,
  and `IndexReader` in private Profile state;
  call `Index::after_write` or `sync_space` after each published Commit. Indexed
  reads are trusted storage APIs, not Agent-facing authorization shortcuts.
- `mrlstr-core::query`: strict Filter compilation, a public Rust oracle,
  Sort and Group counts, bounded Read refill, and process-local sealed Cursors;
  Agent clients call `query::items` rather than trusted raw index reads.
- `crates/mrlstr-core::context`: shared Context Entry CRUD, TTL, and size caps.
- `mrlstr-core::watcher`: native debounced Space/HEAD observation, external-change
  reports, and joined shutdown; never commits. Call `Index::after_write` under
  the shared index mutex to suppress redundant core-write projections.
- `mrlstr-core::agents`: `~/.mrlstr/<profile>/grants.db` (WAL, owner-only on
  Unix): Agents, Agent Tokens stored as argon2id hashes, Space-level Grants,
  Paused, the port setting, Pairing Requests, and a 10,000-row Audit Event
  ring, plus `authenticate` with a ten-minute verification cache. Mutations
  and pairing approval need a human Actor.
- `crates/mrlstr-core::history`: Commit log with Read filtering, revert Commit,
  undo Batch across Spaces, and restore List by ULID, all through the Writer.

## Build

Install stable Rust 1.100 or later, the Node.js Active LTS line (`.nvmrc` says
`lts/*`; 26 as of December 2026), pnpm 11.23, and the Tauri 2
platform prerequisites (https://v2.tauri.app/start/prerequisites/).
On Linux install WebKitGTK 4.1 and GTK 3 development packages.
On Windows use MSVC Build Tools and WebView2; on macOS use Xcode Command Line Tools.

```text
cargo install cargo-nextest --locked
cargo install cargo-deny --locked
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo nextest run --workspace
cargo deny check
pnpm install --frozen-lockfile
pnpm -r build
cargo check -p mrlstr-desktop
pnpm --filter @mrlstr/desktop tauri dev
```

The core SHA-256 test uses vendored git2 0.22.0-rc.1, not system Git.
A compatible system Git is required to clone this SHA-256 monorepo.
Rust lint/test checks use Tauri's development context and do not need dist;
release packaging requires the frontend build first. Do not add Git-based
Cargo or pnpm dependencies from SHA-256 repositories.

### Performance

The ignored release gates exercise public core writes plus SQLite projection:
10,000 Item inserts in < 3 s, one Item edit in < 20 ms, reader opening in < 5 ms,
four readers completing during a parked 10,000-Item rebuild in < 2 s, and a
filtered, sorted, grouped 10,000-Item query in < 50 ms. Run them explicitly;
the normal correctness suite skips them:

```text
cargo test --release -p mrlstr-core --test perf -- --ignored --nocapture --test-threads=1
```

CI uses `cargo nextest run --release -p mrlstr-core --test perf --run-ignored all --no-capture`
to run serially and print `PERF` measurements. Linux/macOS CI allows 3x the
raw budgets (< 9 s / < 60 ms); local Linux/macOS runs assert the raw budgets.
Windows measures the same scenarios without time assertions. The single-edit
result is the minimum of five complete edit-and-index runs after one warm-up,
against 100 Items. The Windows baseline is 16.6 s / 0.050 s; this is not a
claim that Windows meets the raw budgets. See [#16 decisions](docs/DECISIONS.md).
The query gate likewise takes the minimum of five runs after warm-up; the #41
Windows measurement is 0.011 s. Its Linux/macOS CI budget is 150 ms.

`windows_paths_crlf_longpaths` checks paths beyond 260 characters, CRLF
ingestion, LF output, and repository-local Git settings. To see the M1 journey
and its real terminal Git history:

```text
cargo test -p mrlstr-core --test end_to_end -- --nocapture
```

## License

This is a split license, not dual licensing. Core, MCP, stdio, and the public
file format are MIT. Applications and sync are FSL-1.1-MIT, converting each
version to MIT two years after it is made available. See LICENSE, LICENSE-MIT,
and LICENSE-FSL. Third-party vendored material retains its own licenses.

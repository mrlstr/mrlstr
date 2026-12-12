# Decisions

Design questions settled in conversation. Each entry says what was decided and why; ADRs under docs/adr/ hold the hard-to-reverse ones.

## 2026-12-11 — #9 serializer

- Front matter uses a deliberately strict JSON-compatible YAML subset: bare ASCII keys, double-quoted JSON strings, finite decimal numbers, booleans, and inline string arrays, one value per physical line. A small parser delegates scalar/array escaping to serde_json; a hand-written emitter sorts keys and fixes quoting and decimal formatting. General YAML features (comments, aliases, tags, multiline scalars, nested maps) are rejected rather than ambiguously interpreted. Timestamps use existing rmcp dependency jiff 1.x and canonical UTC `Z` spelling. Until a non-checklist opt-in key is specified, only Checklist allows `done`. Secret Fields reserve `age:` single-line envelopes for reading and lossless reserialization only; this neither verifies ciphertext nor encrypts/decrypts or authorizes a write.

## 2026-12-11 — M1 design interview, round 1

- M1 scope: core (repo format, git commits, SQLite index, CRUD, revert/restore) ships implemented; E2EE, List Templates, Commit Templates, and the context store ship as designs plus format reservations in M1 so no later migration is needed. E2EE implementation gets its own milestone before sync; template and context-store MCP tools land at M3.
- Secrecy unit is the Field. A list-level secret setting means every field in that list is secret. Whole-space encryption is not an M1 target because it would make `git log` unreadable; disk encryption and the encrypted sync branch cover that case.
- E2EE uses `age` (already chosen for sync). Ciphertext is stored as an armored string in the item's front matter so files stay valid YAML and diffs stay one line per field.
- Keys: one key per Space, wrapped by a per-Profile key held in the OS keychain. The wrapped space key lives in the profile's private state directory, never in the space repo.
- Agents with Read never see Secret Field plaintext. A separate Reveal permission, checked by the core, is required; default deny.
- Two mechanisms, not one: credentials (tokens, passwords, API keys) are Keychain References and never enter a Space; E2EE is for private content that must still sync and keep history.
- Three template concepts: List Template (new term; a Kind in the glossary is a layout, not a field schema), Commit Template (owned by a List), and context templates, which are ordinary Context Entries. "Clone this space" remains the space-level template mechanism.
- The agent context store is the in-space Context Entry store from the agent API (per-space, TTL, shared among agents with Read, committed to git). No separate agent-private scratch store in M1.
- Context Entries live at `context/<key>.md` in the space repo (01-architecture), not as a hidden list (02-agent-api); the pathspec lock already names `context/**`.

## 2026-12-11 — M1 design interview, round 2

- Space and list directories use human slugs derived from the name (lowercase ASCII, hyphens, unique per parent); rename is a `git mv` in one commit. Spaces and lists also carry a ULID in their manifest so relations and grants survive renames.
- Item front matter is flat. Reserved keys: `id`, `title`, `done`, `sort`, `created`, `parent`. Field keys defined in `_list.toml` must not collide with reserved keys.
- `title` is mandatory. `done` appears only when the list kind is `checklist` or the list opts in; absent means not applicable, not false.
- Items carry `created` only; `updated` and author come from git. Context Entries also carry `author` and `updated` in front matter because TTL expiry must survive an index rebuild without walking history.
- Secrecy is declared per field definition (`secret = true` in `_list.toml`), never per item. The encrypted value is a single-line armored `age` string. Flipping a field to secret rewrites every item in one batch and leaves old plaintext in history; the spec and UI say so.
- The index stores only a presence flag for secret fields in M1. Keyed-HMAC equality is a later enhancement.
- Pathspec permission model: a Grant carries an ordered list of `(pathspec, level)` rules, last match wins, gitignore-style globs on repo-relative paths, evaluated in core against the commit's actual tree diff. Defaults: `lists/**` = grant level, `context/**` = write, `_list.toml` = propose, `_space.toml` = none. Reveal is a separate boolean on the Grant, not a pathspec level.
- A Batch is one commit, except cross-space moves (two commits sharing one batch id). Undo-batch reverts every commit with that trailer across granted spaces. A multi-call batch API is deferred to M3 at the earliest.
- Revert and restore never leave conflict markers or a dirty worktree. On conflict the operation aborts and reports the conflicting item ids. Restore-list is a path checkout plus one new commit and cannot conflict; only batch revert can.
- Human commit author defaults to the OS username and `<user>@<hostname>`, editable in profile settings, stored in `mrlstr.toml` and never in a space repo's git config.
- Commit Template overrides the default subject with placeholders (`{op}`, `{count}`, `{kind}`, `{list}`, `{title}`); validated at schema-save time; trailers are never templatable.
- Index schema is a fixed EAV layout (`items`, `item_fields` with typed columns) plus a `fields_json` column for whole-item reads. No DDL on list schema change. Full-text search is out of M1; room is left for FTS5.
- The file watcher re-indexes touched paths and leaves external edits uncommitted, surfacing an "uncommitted external changes" state. It never commits as the app.
- Format reservations: every manifest (`mrlstr.toml`, `_space.toml`, `_list.toml`) carries `format = 1`; `_list.toml` fields accept `secret = true` and the list accepts `[commit] template`; `mrlstr.toml` accepts `[[templates]]` for List Templates; the profile state directory reserves `keys/<space-ulid>.age` for wrapped space keys.

## 2026-12-11 — M1 design interview, round 3

- ADRs 0002 (file format v1), 0003 (field-level encryption), and 0004 (pathspec Grant rules) record the hard-to-reverse M1 decisions; index shape, watcher behaviour, Batch identity, and revert semantics stay here because they are reversible.
- Format policy: a reader that meets a higher `format` than it knows opens the Space read-only with a clear error; a lower format is migrated forward in one commit on first write.
- M1 core public API (every operation takes an Actor): `profile::open`; `space::{create, open, list}`; `list::{create, update_schema, rename, delete}`; `item::{add, update, delete, move_to}`; `history::{log, revert_commit, undo_batch, restore_list}`; `context::{get, set, list, delete}`; `index::{rebuild}` plus an internal raw query. No HTTP or MCP wiring. Permission checks run in core on every write from M1; the human Actor holds an implicit all-paths Write Grant until M3 loads real Grants.
- Perf gates (10k insert+index < 3 s, single-edit commit < 20 ms) are normal tests asserted on Linux and macOS with a 3x CI multiplier; on Windows the same tests run without the time assertion. The real gate is a local `cargo test --release` against the raw numbers, recorded in the spec's done-criteria.
- M1 deliverables outside the core crate: `docs/spec/m1-core.md`, ADRs 0002 to 0004, `skills/mrlstr/SKILL.md` skeleton with the onboarding-prompt draft, and `packages/schema` JSON Schema (MIT) for `_list.toml` and Item front matter, with tests validating serializer output against it.
- M1 is delivered as ten tracer-bullet tickets on GitHub Issues: manifests+slugs+format+schema; Item serializer; commit with trailers+Actor+pathspec check; List/Item CRUD; SQLite index; watcher; history ops; Context Entries; perf gates + Windows CI; docs/ADRs/skill skeleton.
- Item and List identity is scoped by Space in the index (a cloned Space duplicates their ULIDs; a partial cross-Space move can leave one ULID in two Spaces). A cloned Space gets a new Space ULID.

## 2026-12-12 — #10 commits

- `Error::Permission` is a struct variant `{ path, level }`: the first denied path of the actual tree diff and the `RuleLevel` the Grant gives it, so M3/M4 can turn a Propose denial into a Proposal. A Grant for another Space is denied with an empty path and level `none`.
- Default subjects are `{op}: {count} {object} in {list}`, with the Op's object category singular for one and plural otherwise (`add_items: 3 items in Reading`). Commit Template rendering is a public function (`render_subject`) that the Writer never applies by itself; CRUD may opt in later without a format change. `{kind}` is the List Kind for List operations and the object category otherwise; line breaks and control characters in `{list}`/`{title}` become spaces.
- The candidate tree is built in an in-memory SHA-256 index loaded from HEAD, with blobs written from the prepared bytes, so worktree line endings, filters, and the repository index never shape a Commit. The tree diff uses libgit2 rename detection; a rename is checked on both paths.
- After publication the Writer writes the committed blob bytes verbatim to the changed worktree paths, removes deleted/renamed sources and emptied directories, and refreshes only those index entries. A failure there leaves the Commit published and the worktree dirty, which the dirty-worktree rule then blocks until reconciled.
- Dirty-worktree: any tracked or staged difference, an in-progress repository operation, or an untracked or ignored file under `lists/`, `context/`, or at `_space.toml` blocks a write; untracked files elsewhere are left alone. Before the first Commit only, an untracked file whose bytes equal the prepared write is accepted, because `Space::open` requires `_space.toml` on disk.
- Grant patterns are gitignore-style without negation: a pattern without `/` matches basenames, a leading `/` anchors, a trailing `/` matches a directory's contents, `*` stays in one directory, and `**` spans directories. `!` patterns are rejected rather than ignored.
- The previous M0 `domain::Grant` (agent id, Space name, level) is replaced by `permission::Grant` (`space_id`, `level`, `rules`, `reveal`); the agent binding moves to M3 Grant loading.

## M1 ticket 1 — Manifest implementation choices

- Canonical TOML uses a small emitter over serde-produced `toml::Value`: explicitly sort maps regardless of unified Cargo features, emit root scalars before ordered table sections, and force stable double-quoted strings. Nested maps/value arrays are inline, matching the Field options example.
- Opaque List Templates and Views retain complete parsed TOML content and array order, including native TOML datetimes. Canonical formatting intentionally does not retain source whitespace, comments, or quote style; source-byte preservation would conflict with deterministic serialization. Native opaque datetimes remain datetimes rather than being changed into strings.
- ULIDs use the `ulid` parser and must equal its canonical uppercase spelling, matching the public schema. Profile paths reject both platform separators' traversal and absolute paths; a filesystem-aware validation method additionally rejects symlink escapes.
- There is no format before 1. `migrate(1)` is a no-op; unknown lower formats fail. Higher manifests are opaque read-only states. The repository-backed Space handle's format preflight also detects higher List formats and external format changes after open. Actual writes, Actor checks, and attributed migration Commits remain the later write ticket's responsibility; this seam does not claim to authorize or publish writes.

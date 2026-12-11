# Decisions

Design questions settled in conversation. Each entry says what was decided and why; ADRs under docs/adr/ hold the hard-to-reverse ones.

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

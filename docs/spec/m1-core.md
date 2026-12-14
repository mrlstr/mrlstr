# M1 — Core: repository format, Git commits, index

Status: Draft · 2026-12-11

Authority: [ADR 0001](../adr/0001-sha256-git-per-space.md),
[ADR 0002](../adr/0002-file-format-v1.md),
[ADR 0003](../adr/0003-field-level-encryption.md),
[ADR 0004](../adr/0004-pathspec-grant-rules.md), and
[DECISIONS](../DECISIONS.md) (all three M1 rounds).

## Goal

Implement a Rust core that owns authoritative Space files, attributed SHA-256
Commits, permission-checked List and Item changes, history operations, and a
disposable SQLite index. Make the repository format and the Context Entry,
List Template, Commit Template, and Secret Field reservations explicit without
claiming later clients or encryption are implemented.

## Non-goals

- Filter AST and functional Views (M2).
- MCP server handlers, pairing, and real Grant loading (M3).
- Proposals (M4), UI (M5), and encryption implementation and sync (later).
- Full-text search (FTS) and keyed-HMAC Secret Field equality.
- Multi-call Batch API (M3 at the earliest).
- List Template application and context-store MCP tools (M3); M1 ships
  reservations, a skill skeleton, and core Context Entry operations only.

## On-disk format

### Profile and Space trees

```text
~/MrLister/<profile>/
  mrlstr.toml
  <space-slug>/                 # independent Git repository
    .git/
    _space.toml
    lists/
      <list-slug>/
        _list.toml
        items/
          <ULID>.md
    context/
      <key>.md

~/.mrlstr/<profile>/            # private Profile state, never committed
  index.sqlite
  keys/<space-ulid>.age         # reserved wrapped Space key
```

One repository belongs to each Space. The Profile manifest is not a parent
repository, and Spaces are not submodules. Grants, credentials, encryption
keys, and the index stay outside Space repositories.

### `mrlstr.toml`

```toml
format = 1
id = "01ARZ3NDEKTSV4RRFFQ69G5FAV"

[author]
email = "alex@laptop"
name = "Alex"

[[spaces]]
name = "Home"
path = "home"
slug = "home"

[[templates]]
kind = "table"
name = "Reading"
```

`id` is the Profile ULID. `spaces` is an ordered array of `{name, slug, path}`;
`path` is relative to the Profile data directory, names a Space repository,
and cannot escape that directory. `[[templates]]` is a reserved List Template
array, not an M1 application API.

### `_space.toml`

```toml
color = "blue"
confirm_deletes = true
format = 1
icon = "home"
id = "01ARZ3NDEKTSV4RRFFQ69G5FAW"
name = "Home"
```

The ULID is the stable Space identity, independent of its slug, and is immutable: core rejects a write that changes it, and a Space handle whose manifest `id` changed since open must be reopened.
Cloning a Space as a template assigns the clone a new `id`; Lists and Items keep theirs.
`confirm_deletes`
requires human confirmation for Agent deletions, including history operations
that delete content; it does not elevate a Grant or implement Proposals.
An Agent request whose actual diff deletes a path (a removed Context Entry
counts; a rename does not) fails with `ConfirmationRequired { paths }` before
any object is written unless the request carries `deletes_confirmed`.

### `_list.toml`

```toml
format = 1
id = "01ARZ3NDEKTSV4RRFFQ69G5FAX"
kind = "checklist"
name = "Reading"

[commit]
template = "{op}: {count} items in {list}"

[[fields]]
key = "status"
name = "Status"
options = { choices = ["new", "reading", "finished"] }
secret = false
sort = "a0"
type = "select"

[[fields]]
key = "private_note"
name = "Private note"
options = {}
secret = true
sort = "a1"
type = "text"

[[views]]
name = "All"
```

`kind` is `checklist`, `table`, `kanban`, or `cards`. Each Field has `key`,
`name`, `type`, optional `options` (object), optional `sort` (string), and
`secret` (boolean, default false). Field types are `text`, `number`, `date`,
`select`, `multiselect`, `checkbox`, `url`, `rating`, and `relation`.
Keys match `^[a-z][a-z0-9_]*$`, are unique in a List, and cannot be any of
`id`, `title`, `done`, `sort`, `created`, `parent`.
`[[views]]` is reserved and round-tripped; filtering and rendering are M2.
`[commit] template` is the Commit Template reservation, validated on schema save.
Optional `completable = true` permits Item `done` values (default false); Checklist Lists are implicitly completable even when the key is omitted or false.

### Item `items/01ARZ3NDEKTSV4RRFFQ69G5FAY.md`

```markdown
---
created: "2026-12-11T09:00:00Z"
done: false
id: "01ARZ3NDEKTSV4RRFFQ69G5FAY"
sort: "a0"
status: "reading"
title: "Read the next chapter"
---
Notes about the chapter.
```

Front matter is flat: reserved keys and custom Field values share one map.
`id` matches the filename ULID; `title` is mandatory and nonempty; `sort` is a
fractional ordering string; `created` is an RFC 3339 timestamp. `parent`, when
present, is an Item ULID. `done` is allowed only for checklist Lists or explicit
opt-in; absence means not applicable, not false. Items have no stored author
or `updated`: both come from Git. Custom keys must be defined in the List.
The JSON Schema permits custom keys; core additionally validates their declared
Field types and relationships.

Secret Field values reserve a single-line armored `age` ciphertext string in
front matter; the example intentionally contains no such value. M1 does not
encrypt, decrypt, or accept plaintext writes to Secret Fields as if protected.
Changing a Field to secret eventually rewrites every affected Item in one
Batch, but earlier plaintext remains in history; that conversion is blocked
until encryption exists. A list-wide secret setting means every Field is
secret, not whole-Space encryption. Credentials are Keychain References and
never enter a Space.

### Context Entry `context/reading-notes.md`

```markdown
---
author: "human:01ARZ3NDEKTSV4RRFFQ69G5FAV"
expires: "2026-12-18T09:00:00Z"
updated: "2026-12-11T09:00:00Z"
---
Continue with chapter four next session.
```

The filename supplies the key; there is no stored `key` or Item id.
`author` is the last writer's Actor identity, `updated` is the write timestamp,
and optional `expires` is an absolute RFC 3339 timestamp so TTL survives rebuild
without walking history. Context Entries are shared with every Agent with Read
on the Space; they are not a hidden List or an agent-private store.
Values are text up to 64 KiB; the draft Space cap is 2 MiB. A supplied TTL
defaults to seven days and cannot exceed 90 days; omitting expiry in an existing
file means no expiry. Expired entries are excluded from normal reads, retained
in files/history, and never automatically committed or deleted.

### Deterministic serialization and slugs

- UTF-8 without BOM, LF only, exactly one final newline; no CRLF conversion.
- Sort map keys lexicographically by ASCII key at every depth. Preserve
  ordered arrays (`spaces`, `templates`, `fields`, `views`) and value arrays.
  Emit root scalars before tables, then tables/array tables in key order.
- Emit one front-matter Field per physical line. Quote all strings using
  double quotes and stable escaping; emit booleans as `true`/`false`, finite
  numbers in canonical decimal form, dates/timestamps as quoted ISO strings,
  and value arrays/maps inline. Reject duplicate keys and non-finite numbers.
  Use `---` delimiters, no YAML aliases or tags, and no nested `fields:` map.
- Normalize body line endings to LF without otherwise rewriting Markdown.
  Identical parsed values and body yield identical bytes on every platform.
- Derive Space/List slugs from names by lowercasing ASCII letters, keeping
  ASCII letters/digits, replacing each run of other characters with one
  hyphen, and trimming leading/trailing hyphens. Do not transliterate.
  Empty results use `space` or `list`; collisions append `-2`, `-3`, etc.,
  choosing the first unused slug within the parent. Windows device names
  (`con`, `prn`, `aux`, `nul`, `com1`–`com9`, `lpt1`–`lpt9`) receive `-space`
  or `-list` before collision handling. Slugs are unique per parent.
- Context keys use `^[a-z0-9]+(?:-[a-z0-9]+)*$`, are not device names,
  and are validated, not silently slugged. Reject traversal, separators,
  and symlink escapes in every resolved path.
- Rename a List by moving its directory in one Commit (`git mv` semantics),
  preserving ULIDs. A Space rename likewise preserves its repository/ULID;
  it is not a new Space and is outside the M1 public mutation API.

All three manifests carry `format = 1`. A higher format opens the Space
read-only with a clear `Format` error; a lower supported format migrates
forward in one `migrate_format` Commit on first write, before the requested
write. Do not silently drop reserved data. The public JSON Schemas are MIT.

## Git

Initialize `main` with SHA-256 using vendored git2 per ADR 0001. OIDs are
64 hexadecimal characters everywhere, including API values, trailers that
refer to history, and index metadata. Set `core.autocrlf=false`; on Windows
set `core.longpaths=true`. Never change the configured Git identity globally.

### Actors and attribution

Human author name/email come from `mrlstr.toml`, defaulting at Profile creation
to the OS username and `<user>@<hostname>` and editable in Profile settings.
Do not put these settings in a Space's Git config. An Agent author uses its
stable id/name and a deterministic non-credential email
`agent+<agent-ulid>@mrlstr.local` (for example
`Name <agent+01JF...@mrlstr.local>`). Core uses the initiating Actor as both
author and committer for M1 direct writes; clients cannot supply an unrelated
committer. Human-approved Agent changes and `Approved-By` are reserved for M4,
not implemented attribution shortcuts.

### Commit messages and Commit Templates

```text
{op}: {count} {object} in {list}

MrLstr-Actor: human:<profile-ulid> | agent:<agent-ulid>
MrLstr-Batch: <batch-ulid>
MrLstr-Op: <op>
```

The Actor trailer has exactly one identity (the `|` above denotes alternatives).
Every core Commit, including initial creation and migration, has all three
trailers. `Approved-By` is reserved for later approval and omitted in M1.
Default subject: `{op}: {count} {object} in {list}` where `{object}` is the
singular/plural object category; in Commit Templates `{kind}` is the List Kind
for List operations and the object category otherwise. For non-List operations
use the Space name as `{list}`; `{count}` counts changed logical objects.

M1 `MrLstr-Op` vocabulary:
`init_space`, `create_list`, `update_list_schema`, `rename_list`, `delete_list`,
`add_items`, `update_items`, `delete_items`, `move_items`, `revert`,
`undo_batch`, `restore_list`, `context_set`, `context_delete`, `migrate_format`.

A List's Commit Template overrides only the subject. Placeholders are `{op}`,
`{count}`, `{kind}`, `{list}`, `{title}`; they mean operation code, changed Item
count, List Kind (object category for non-List operations), List name, and sole
Item title respectively. For more than one
Item `{title}` is empty. On schema save reject unknown placeholders, malformed
braces, empty subjects, and every character a subject may not contain (C0/C1
controls including tab and U+0085, U+2028, U+2029, U+FEFF), so a saved template
never fails at render time; values cannot inject a newline.
Trailers are never templatable. Mixed-List/history operations use the default
subject. M1 validates and preserves the reservation; applying custom subjects
may be enabled without a format change, but is not a milestone gate.

### Batch, revert, undo, and restore

One logical operation by one Actor is one Batch and one Commit. Multiple
Items in one call share that Commit; a multi-call Batch API is deferred.
A cross-Space move is copy-then-delete, two Commits with the same Batch ULID,
not an atomic transaction; preserve Item ULIDs, preflight both Spaces, and
report both Commit OIDs or partial completion explicitly. Never claim atomic
rollback across repositories.

`revert_commit` applies the inverse of one Commit to current HEAD and makes a
new `revert` Commit; it does not reset history. `undo_batch` finds all matching
Batch trailers across the Actor's granted Spaces and reverts matching Commits
newest-first per Space, grouping the inverse in one `undo_batch` Commit per
Space under a new shared Batch id. Preflight all inverses before writing;
cross-Space publication is still non-atomic. Initial Commits can be inverted
against an empty tree; merge Commit reversion is rejected until a mainline
selection API exists.

`restore_list` checks out only the List path from the selected Commit into a
prepared tree, then creates one new `restore_list` Commit, preserving the
historical List/Item identities and leaving unrelated paths untouched. Resolve
renamed Lists by manifest ULID; reject a colliding current path or absent
historical List as Validation/NotFound rather than merging. Preflight every
restored Item ULID against the other current Lists in the Space; if any is
present, reject with `Conflict { items }` before publishing. Restore cannot
produce a merge conflict; identity collisions are detected by preflight, not Git.

Revert and undo simulate merges without touching the worktree. On conflict,
abort with `Conflict { items }` containing conflicting Item ULIDs, leave HEAD,
index, and worktree unchanged, and never write conflict markers. A conflicting
manifest/Context Entry with no Item ULID uses an empty Item list and path detail
in the diagnostic. Unlike path restore, inverses can conflict with later edits.
`revert_commit`, `undo_batch`, and `restore_list` ship after M1; the shipped
`history::log` pages Commits with Grant filtering (see DECISIONS, #15 history).

### Dirty-worktree rule

Every write requires a clean tracked worktree and Git index, with no untracked
files inside managed paths (compared ASCII-case-insensitively, so `Lists/`
counts). Otherwise return `DirtyWorktree` before staging anything. Core stages only the prepared tree diff, checks it, publishes the
Commit, and updates the index; it never sweeps unrelated external edits into
a Commit. Read/rebuild operations remain available while dirty. Reject no-op
writes rather than creating empty Commits.

## Permissions

An Actor is a human Profile identity or named Agent identity, never an auth
token. Every public operation takes an Actor; reads require Read and writes
are checked inside core, not in MCP or desktop.

Per ADR 0004 a Grant is scoped to a Space repository and one Actor and has
ordered `(pathspec, level)` rules. Gitignore-style globs match repository-relative
paths and, as in gitignore, every ancestor directory of a path, so a rule on a
directory governs everything below it; last match wins, and unmatched paths are
denied. Brace, character-class, and negation patterns are rejected. The repository handle
is the first boundary; checking every added, modified, and deleted path in the
actual candidate tree diff is the second. Renames check both old and new paths.
Do not trust caller-declared touched paths or allow traversal/symlink bypasses.
Core also checks the paths a request implies before writing any object, so a
denied request leaves the object database unchanged; the actual-diff check
remains authoritative. One file change carries at most 1 MiB.
One Commit request carries at most 16 MiB in total.

Default rules in order:

1. `lists/**` → Grant level.
2. `context/**` → Grant level.
3. `_list.toml` → Propose (basename matching includes `lists/<slug>/_list.toml`),
   except that an added `lists/<one segment>/_list.toml` whose List ULID is
   not in HEAD gets the Grant level, so a Write Grant can create a List.
4. `_space.toml` → none.

Rules 2 and 3 follow the amended ADR 0004; the original draft gave `context/**`
a flat Write and had no creation exception.

Read and Propose never authorize a direct Commit. Agent schema changes require
Proposals later; M1 returns Permission rather than pretending to submit one.
`confirm_deletes` adds a confirmation requirement, never a Grant elevation.
M1 human Actors have an implicit all-paths Write Grant, explicitly overriding
the defaults; loading paired Agent Grants is M3. Synthetic Agent Grants are
used to test enforcement in M1.

Reveal is a separate boolean, reserved, default false, and never implied by
Read, Propose, or Write. M1 exposes no Secret Field plaintext to Agents and
implements no Reveal decryption path.

## Index

Location: `~/.mrlstr/<profile>/index.sqlite`, one disposable database per Profile.
Files are authoritative. IDs are ULIDs as text; paths are repository-relative;
timestamps are normalized RFC 3339 text; `done` is nullable to preserve absence.
Fixed schema, no DDL on List schema changes:

```sql
CREATE TABLE spaces (
  id TEXT PRIMARY KEY, name TEXT NOT NULL, slug TEXT NOT NULL UNIQUE,
  path TEXT NOT NULL, icon TEXT NOT NULL, color TEXT NOT NULL,
  confirm_deletes INTEGER NOT NULL CHECK (confirm_deletes IN (0, 1))
);
CREATE TABLE lists (
  id TEXT NOT NULL, space_id TEXT NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
  name TEXT NOT NULL, kind TEXT NOT NULL, path TEXT NOT NULL,
  completable INTEGER NOT NULL CHECK (completable IN (0, 1)),
  PRIMARY KEY (space_id, id), UNIQUE (space_id, path)
);
CREATE TABLE fields (
  space_id TEXT NOT NULL, list_id TEXT NOT NULL,
  key TEXT NOT NULL, name TEXT NOT NULL, type TEXT NOT NULL,
  options_json TEXT NOT NULL, sort TEXT,
  secret INTEGER NOT NULL CHECK (secret IN (0, 1)),
  PRIMARY KEY (space_id, list_id, key),
  FOREIGN KEY (space_id, list_id) REFERENCES lists(space_id, id) ON DELETE CASCADE
);
CREATE TABLE items (
  id TEXT NOT NULL, space_id TEXT NOT NULL, list_id TEXT NOT NULL,
  title TEXT NOT NULL, done INTEGER CHECK (done IN (0, 1)), sort TEXT NOT NULL,
  created TEXT NOT NULL, created_instant TEXT NOT NULL, body TEXT NOT NULL, fields_json TEXT NOT NULL,
  path TEXT NOT NULL, blob_oid TEXT NOT NULL,
  PRIMARY KEY (space_id, id),
  FOREIGN KEY (space_id, list_id) REFERENCES lists(space_id, id) ON DELETE CASCADE,
  UNIQUE (space_id, list_id, path)
);
CREATE TABLE item_fields (
  space_id TEXT NOT NULL, item_id TEXT NOT NULL,
  key TEXT NOT NULL, kind TEXT NOT NULL, text_value TEXT, num_value REAL,
  date_value TEXT, bool_value INTEGER CHECK (bool_value IN (0, 1)),
  PRIMARY KEY (space_id, item_id, key),
  FOREIGN KEY (space_id, item_id) REFERENCES items(space_id, id) ON DELETE CASCADE
);
CREATE TABLE context_entries (
  space_id TEXT NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
  key TEXT NOT NULL, author TEXT NOT NULL, updated TEXT NOT NULL, expires TEXT,
  body TEXT NOT NULL, path TEXT NOT NULL, blob_oid TEXT NOT NULL,
  PRIMARY KEY (space_id, key)
);
CREATE TABLE meta (
  space_id TEXT PRIMARY KEY REFERENCES spaces(id) ON DELETE CASCADE,
  format INTEGER NOT NULL, head_oid TEXT,
  state TEXT NOT NULL CHECK (state IN ('committed', 'dirty', 'stale'))
);
```

Item and List ULIDs are unique within a Space, not across a Profile, because a
cloned Space keeps them; a cloned Space receives a new Space ULID.

Enable foreign keys. Index format is 2. `meta` stores the format, Index State, and indexed HEAD OID
per Space in the same transaction. `Committed { head }` means rows reflect a
known Commit; an unborn branch is `Committed { head: None }`. Before the first
Commit, the root manifest supplies identity for an otherwise empty projection;
additional managed files are dirty. `Dirty` means current files include
uncommitted external edits, and `Stale` means a failed update left the previous
complete projection readable. Both non-committed states have NULL `head_oid`
and trigger a rebuild on reconcile or sync, even if HEAD otherwise matches.
A format-1 database is discarded and rebuilt once on open, not migrated as a
Space file format.

`lists.completable` is the effective flag (Checklist or opt-in).
`items.created` holds the document's canonical spelling (variable fractional precision, as M1 parses it); `items.created_instant` normalizes
it through `document::normalize_created` to RFC 3339 UTC with exactly nine
fractional digits, so text comparison is chronological. `fields_json` includes
custom values and optional `parent` for whole-Item reads. Multiselect/relation
arrays use canonical JSON in `text_value`; `kind` identifies the declared type.
No FTS tables are present.

Take `Index::reader_factory` once while the writer is available. The
`Clone + Send + Sync` `ReaderFactory` owns the database path, expected format,
and a process-local 32-byte Cursor secret. `ReaderFactory::open` never acquires
the writer mutex: it opens an independent read-only WAL `IndexReader`, checks
format 2, and returns `Validation` on mismatch without rebuilding.
`IndexReader` is `Send` but not `Sync`; clients choose their pool size.
`items_in_list`, `item`, `lists_in_space`, `spaces`, `context_entries`,
`logical_rows`, and `state(space)` are available on readers and on `Index`.
Each call runs in its own deferred transaction that ends before returning.
Readers see each sync atomically and idle handles cannot block WAL checkpoints.
State is displayable even when rows are dirty or stale; an unindexed Space's
state returns `NotFound`. Indexed reads remain trusted storage, not an Agent
authorization shortcut.

For a Secret Field store only presence: an `item_fields` row with `kind='secret'`,
`bool_value` 0/1, and other value columns NULL; `fields_json` contains
`{"present": true}` or `{"present": false}` instead of its value. Never index
ciphertext, plaintext, or unkeyed hashes. Schema changes reproject affected
Items inside the same transaction.

### Rebuild and incremental updates

1. Acquire the core write/index lock and record HEAD for each open Space.
2. Walk `_space.toml`, `lists/*/_list.toml`, `lists/*/items/*.md`, and
   `context/*.md`, rejecting invalid paths and validating manifests/front matter.
3. Parse files, compute SHA-256 Git blob OIDs for current bytes, and populate
   replacement rows in one SQLite transaction, including per-Space `meta`.
4. Compare HEAD OIDs again before committing the transaction. If any changed,
   roll back and retry; failed parsing leaves the previous index intact.
5. Commit the transaction with its Index State and HEAD metadata.

On open compare recorded `meta.head_oid` to HEAD; a mismatch, missing database,
dirty or stale state, or index-format mismatch rebuilds. A clean worktree uses committed bytes;
a dirty worktree rebuild may index current files and must report that state.
On an unborn branch, a lone `_space.toml` is the Space's bootstrap identity and
is projected as `Committed { head: None }`, not a dirty edit; any other managed
file on an unborn branch is still dirty.
Coordinate with watcher generations so a concurrent file edit causes retry;
matching HEAD alone does not prove an externally edited worktree is unchanged.

After each core Commit, update added/modified/deleted paths and the Space's
HEAD metadata in one SQLite transaction; a changed List schema re-indexes its
Items, and a renamed/deleted directory updates all dependent rows. If SQLite
fails after Git publication, report the Commit as published but index stale,
mark metadata stale, and rebuild on the next synchronization. Readers can
still display the previous complete rows with Stale Index State. Git and SQLite
are not one atomic transaction.

The watcher uses `notify`, debounces bursts (draft 100 ms), and re-indexes
touched paths transactionally. Deduplicate notifications from core writes;
rescan the Space on overflow or unclassifiable events. Watch Git HEAD changes
as well as managed files. Surface `external_changes` ("uncommitted external
changes") while external edits differ from HEAD. The watcher never commits
as the app or any Actor; clearing that state requires clean files, not a timer.

## Core API

Signature sketches only; these are planned M1 seams, not implemented M0 APIs.
`Result<T>` means `std::result::Result<T, Error>`; ids use `Ulid`, OIDs use a
validated SHA-256 `Oid` wrapper, and request/return structs are domain types.
`WriteResult<T>` carries the value, Batch id, and published Commit OIDs;
`MoveResult` also represents partial cross-Space completion.

```rust
// profile
pub fn open(path: &Path, actor: &Actor) -> Result<Profile>;
// space
pub fn create(profile: &mut Profile, input: SpaceInput, actor: &Actor) -> Result<WriteResult<Space>>;
pub fn open(profile: &Profile, id: Ulid, actor: &Actor) -> Result<Space>;
pub fn list(profile: &Profile, actor: &Actor) -> Result<Vec<Space>>;
// list
pub fn create(space: &mut Space, input: ListInput, actor: &Actor) -> Result<WriteResult<List>>;
pub fn update_schema(space: &mut Space, id: Ulid, schema: ListSchema, actor: &Actor) -> Result<WriteResult<List>>;
pub fn rename(space: &mut Space, id: Ulid, name: &str, actor: &Actor) -> Result<WriteResult<List>>;
pub fn delete(space: &mut Space, id: Ulid, actor: &Actor) -> Result<WriteResult<()>>;
// item
pub fn add(space: &mut Space, list: Ulid, items: Vec<ItemInput>, actor: &Actor) -> Result<WriteResult<Vec<Item>>>;
pub fn update(space: &mut Space, list: Ulid, patches: Vec<ItemPatch>, actor: &Actor) -> Result<WriteResult<Vec<Item>>>;
pub fn delete(space: &mut Space, list: Ulid, ids: &[Ulid], actor: &Actor) -> Result<WriteResult<()>>;
pub fn move_to(profile: &mut Profile, from: ListRef, to: ListRef, ids: &[Ulid], actor: &Actor) -> Result<MoveResult>;
// history
pub fn log(space: &Space, query: HistoryQuery, actor: &Actor, grant: &Grant) -> Result<HistoryPage>;
pub fn revert_commit(space: &mut Space, oid: &Oid, actor: &Actor) -> Result<WriteResult<()>>;
pub fn undo_batch(profile: &mut Profile, batch: Ulid, actor: &Actor) -> Result<WriteResult<()>>;
pub fn restore_list(space: &mut Space, list: Ulid, oid: &Oid, actor: &Actor) -> Result<WriteResult<List>>;
// context
pub fn get(space: &Space, key: &str, actor: &Actor, grant: &Grant) -> Result<Option<ContextEntry>>;
pub fn set(space: &Space, key: &str, value: &str, ttl: Option<Duration>, actor: &Actor, grant: &Grant) -> Result<WriteResult<ContextEntry>>;
pub fn all(space: &Space, actor: &Actor, grant: &Grant) -> Result<Vec<ContextEntry>>;
pub fn delete(space: &Space, key: &str, actor: &Actor, grant: &Grant) -> Result<WriteResult<()>>;
// index
pub fn rebuild(profile: &Profile, actor: &Actor) -> Result<()>;
pub(crate) fn query(index: &Index, sql: &str, params: &[SqlValue], actor: &Actor) -> Result<Vec<IndexRow>>;

pub enum Error {
    Permission { path: String, level: RuleLevel },
    Conflict { items: Vec<Ulid>, paths: Vec<String> },
    HeadMoved { expected: Option<Oid>, actual: Option<Oid> },
    Format { found: u32, supported: u32 },
    DirtyWorktree,
    NotFound,
    Validation(String),
    ConfirmationRequired { paths: Vec<String> },
    Published { oid: Oid, batch: Batch, source: Box<Error> },
}
```

`Permission` names the first denied path of the actual tree diff and the
`RuleLevel` (`none`, `read`, `propose`, `write`) the Grant gives it, so a
later Proposal flow can distinguish Propose from None. `Conflict` carries the
conflicting Item ULIDs in `items` and the conflicting paths in `paths`; a
manifest or Context Entry conflict has no Item ULID, so `items` is empty and
`paths` names it. `HeadMoved` reports a lost publish race. `Validation`
carries a core diagnostic that may name a path; it is the MCP boundary, not
this type, that keeps paths out of Agent replies by forwarding only an
allowlist of fixed messages and replacing the rest with a generic one.
Context operations take a `Space` by shared reference because the write lock
lives inside it.
Internal raw query is read-only, parameterized, and never exposed to clients;
the Actor's visible Spaces constrain results. Storage diagnostics accompany
errors; this enum is the requested domain shape, not a decision to hide I/O
failures. `Published` means the Commit `oid` is published and HEAD points at
it but the worktree or index update failed (`source`); the dirty-worktree rule
blocks the next write until the worktree is reconciled with HEAD.

## Tests and gates

Use temporary real SHA-256 repositories and the public core API as the main
test seam; keep serializer/schema tests at their necessary format seam.

| Named test | Gate |
|---|---|
| `repo_init_sha256` | Initialize, Commit, reopen, read the real tree; main branch and format are correct. |
| `serializer_deterministic_lf` | Identical TOML/front matter serialize byte-identically on all OSes; flat keys, stable quotes, LF, reserved data round-trip. |
| `crud_space_list_field_item` | Space creation/open/list, List/Field schema changes, Item add/update/delete/move, stable ULIDs on rename. |
| `commit_actor_trailers` | Correct author/committer, Actor/Batch/Op trailers, validated Commit Template reservation. |
| `pathspec_actual_tree_diff` | Last-match/default rules, manifest override, deletion/rename checks, implicit human Grant, denied writes leave no changes. |
| `insert_10k_and_index` | Insert 10,000 Items plus index in < 3 s locally in release mode. |
| `single_edit_commit` | Single Item edit plus Commit in < 20 ms locally in release mode. |
| `revert_round_trip_empty_diff` | Apply a Batch and undo it; tree diff against pre-Batch tree is empty, history remains. |
| `index_equals_rebuild` | Delete disposable database, rebuild, compare every logical row with original (excluding incidental SQLite layout). |
| `oid_64_chars_end_to_end` | Every real OID remains 64 hex characters through API, history, and index; no 40-char assumptions. |
| `watcher_external_changes` | Debounced touched-path re-index equals rebuild; external edits surface state and never create a Commit. |
| `history_restore_and_conflict` | Restore earlier List only; restore rejects Item ULIDs present in another current List; revert/undo conflict returns ids, leaves no markers/dirty worktree; Batch lookup spans granted Spaces. |
| `context_ttl_and_rebuild` | Set/get/list/delete, author/updated, expiry survives rebuild, shared Read, caps, no automatic expiry Commit. |
| `json_schema_serializer_output` | Parse core serializer output and validate against all three JSON Schema 2020-12 files; also reject reserved Field keys, bad ULIDs/types, and invalid timestamps with format checking enabled. |
| `windows_paths_crlf_longpaths` | Full suite on Windows, paths beyond 260 characters, external CRLF ingestion, core LF output, autocrlf off and longpaths on. |
| `core_end_to_end_readable_history` | Harness described below is the acceptance seam. |

Performance tests are ignored by the normal correctness suite and reject
explicit debug execution. Run
`cargo test --release -p mrlstr-core --test perf -- --ignored --nocapture --test-threads=1`
locally against the raw < 3 s and < 20 ms limits on Linux/macOS.
CI runs the same tests serially with
`cargo nextest run --release -p mrlstr-core --test perf --run-ignored all --no-capture`,
applying a 3x multiplier (< 9 s and < 60 ms) on Linux/macOS. Windows runs
the same scenarios without time assertions. Both include the incremental
index update; the single-edit scenario uses 100 Items and reports the minimum
of five complete samples after one warm-up. Record raw `PERF` measurements
in the implementation review, not just pass/fail. The Windows baseline is
16.6 s / 0.050 s; Linux/macOS CI measurements belong in the PR and must not
be represented as local raw-budget results.

Existing CI runs fmt, clippy with warnings denied, nextest for the entire
workspace, cargo deny, license warnings, frozen pnpm install, recursive frontend
build, desktop cargo check, pnpm audit, secret scanning, and the private-content
guard on the configured Linux/macOS/Windows matrix. The matrix also runs the
release performance step above. `windows_paths_crlf_longpaths` asserts local
autocrlf/longpaths settings, long paths, external CRLF ingestion, and canonical
LF output. `core_end_to_end_readable_history` checks every intermediate file
and index state against HEAD and a fresh rebuild, then invokes system Git to
verify terminal-readable history with human and Agent attribution.

**Done when:** the end-to-end harness creates a Space and List, adds Items,
mutates them, reverts a Batch, restores the List to an earlier Commit, and checks
the authoritative files and index after every step. A normal terminal's
`git log` shows readable subjects with the correct authors and trailers.
All named correctness gates pass on the three CI platforms, serializer output
passes the public schemas, and local release measurements meet the raw limits.

## Deliverables and tickets

Ten tracer bullets from DECISIONS round 3; each includes tests of its seam.
An edge `3 → 2` means ticket 3 is blocked by ticket 2.

1. **Manifests + slugs + format + schema**: format v1 parsing/serialization,
   slug/path validation, migration/read-only policy, public schema fixtures.
2. **Item serializer**: flat front matter, custom types, reserved keys,
   deterministic bytes; builds on ticket 1's format types.
3. **Commit + trailers + Actor + pathspec check**: real Git write seam;
   depends on 2 (`3 → 2`).
4. **List/Item CRUD**: prepared-tree writes and stable identities;
   depends on 3 (`4 → 3`).
5. **SQLite index**: fixed schema, per-path transactions and rebuild;
   depends on 4 (`5 → 4`).
6. **Watcher**: touched paths, debounce, external state, never Commit;
   depends on 5 (`6 → 5`).
7. **History operations**: log, revert, undo Batch, restore List;
   depends on 5 (`7 → 5`).
8. **Context Entries**: core shared text/TTL operations;
   depends on 4 (`8 → 4`).
9. **Performance gates + Windows CI**: raw release measurements and
   end-to-end harness; depends on 5 and 7 (`9 → 5`, `9 → 7`).
10. **Docs/ADRs/skill skeleton**: this spec, ADRs 0002–0004, MIT schema
    package, onboarding prompt draft; independent.

No HTTP/MCP wiring is included. The skill skeleton is not a working server.
Cargo workspace membership needs no change for the schema-only pnpm package.

## Open items

- Resolved at M1 wrap-up (see `docs/DECISIONS.md`, "M1 wrap-up"): slug and
  device-name rules, Context key grammar, the 2 MiB cap, the 100 ms debounce,
  the index SQL, cross-Space partial publication reporting
  (`MoveResult`/`UndoResult`), and storage-error payloads (`Error::Published`)
  are settled by the merged tickets. Commit Templates remain a validated
  reservation in M1; rendering is deferred to the desktop milestone.
- Checklist opt-in: `completable = true` in `_list.toml` is the agreed key
  (issue #29); until it lands, non-checklist `done` stays rejected. Secret
  writes and secrecy conversion stay blocked until encryption exists.

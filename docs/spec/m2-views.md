# M2: Views, Filter AST, queries, release pipeline

Status: Draft · 2026-12-12

Authority: [ADR 0002](../adr/0002-file-format-v1.md),
[ADR 0004](../adr/0004-pathspec-grant-rules.md),
[M1 spec](m1-core.md) (Index, Core API), and
[DECISIONS](../DECISIONS.md) ("M2 design interview"). Where the M3 spec
defines the `query_items` tool, this spec defines the core call it wraps.

## Goal

Let people and Agents ask a List for the Items that match a Filter, in a
chosen order, grouped, one Page at a time, without waiting on the index
writer; let a List carry saved Views of those queries in its own files; and
stand up the tagged-release pipeline (unsigned, maintainer only) so a `v*`
tag produces installers and an updater manifest.

## Non-goals

- Desktop UI for Views, filter building, or kanban rendering (M5); M2 adds no
  Tauri commands.
- MCP wiring. M3 owns the `query_items` tool and switches it from file reads
  to `query::items` once this lands; `create_view` is M4.
- Full-text search (FTS5), relative dates (`today`, `+7d`), cross-List joins
  on Relation Fields, Multiselect or Relation `group_by`, per-group nested
  pages, offset pagination, Secret Field equality.
- Loading the Tauri updater plugin, signed or notarised builds, auto-publish
  (M7). Intel macOS builds (M7 if asked).
- Commit Template rendering, List Template application, Proposals.

## Problem statement

A List is only useful once it holds more Items than fit on a screen. Today
the core can list every Item of a List from files or from the index, in
manual order, and nothing else: no "open bugs by priority", no kanban
columns, no page two. Agents have the same gap: `query_items` in M3 returns
whole Lists. The index exists but has one connection behind one mutex, and
the watcher holds that mutex for whole rebuilds, so the first UI that reads
while a 10k-Item Space re-indexes will stall. And the index cannot say what
it is showing: `meta.head_oid` is NULL both after a failed sync (older rows)
and after a dirty-worktree projection (current files), which a reader must
present as a state, never as an error.

Separately, no tag has ever produced a build. The planning repo
(`10-hosting-and-distribution`) names M2 as the readiness gate for
`tauri-action` releases and the R2 updater manifest.

## Solution

One JSON Filter AST, compiled strictly against the List's Field schema into
SQL over the M1 index, with a Rust oracle that computes the same answer and
property tests that keep the two equal. Sort, Group, and keyset Cursors on
top of it, with Read filtering by Item path so Agents see only granted Items.
Views are typed `[[views]]` entries in `_list.toml`, written through the
Writer with their own Ops. Index format 2 records a three-valued Index State,
and lock-free read-only `IndexReader` handles on the WAL file serve queries
while the single writer keeps syncing. A `release.yml` on `v*` tags builds
unsigned installers on three runners into a draft GitHub Release, and a
second workflow publishes `latest.json` to R2 at `releases.mrlstr.com` when
the maintainer publishes that Release.

## User stories

1. As a person, I want to see only the Items that match a Filter, so that a long List stays usable.
2. As a person, I want Items ordered by a Field of my choice, with ties broken predictably, so that the same query always shows the same order.
3. As a person, I want a kanban or grouped table with per-column counts, so that I can see the shape of a List before scrolling.
4. As a person, I want to page through a large result without duplicates or gaps while others edit, so that scrolling is trustworthy.
5. As a person, I want a saved View per List, kept in the List's own files, so that it survives, diffs, and reverts like everything else.
6. As a person, I want a typo in a View (unknown Field, wrong operator) refused when I save it, not silently matching nothing.
7. As a person, I want an existing View that no longer fits the schema shown as invalid with a reason, not a List that will not open.
8. As a person, I want the UI to keep responding while a Space re-indexes, so that a big import does not freeze reading.
9. As a person, I want to know when what I see is from uncommitted external edits or is stale after a failed index update, so that I can decide to wait, rebuild, or commit.
10. As an Agent, I want `query_items` to take the same Filter, Sort, and Cursor as the UI, so that one mental model covers both.
11. As an Agent, I want precise Validation errors naming the key and operator, so that I can retry once without asking the user.
12. As an Agent with a Read Grant, I want pages filled only with Items I may read, with no short pages or counts that reveal denied Items.
13. As an Agent, I want Secret Fields to be filterable by presence only, so that I can find "has a private note" without seeing it.
14. As a Select Field owner, I want declared choices honoured in filters, Views, and Item writes, and used as the column order, so that kanban columns are stable.
15. As a maintainer, I want pushing `v1.2.3` to build installers for Windows, macOS, and Linux into a draft Release, so that I can inspect before publishing.
16. As a maintainer, I want the tag refused when it disagrees with the versions in the repo, so that a Release never lies about its version.
17. As a maintainer, I want `latest.json` on `releases.mrlstr.com` to update only when I publish the Release, so that a draft never reaches updaters.
18. As a client developer (M5), I want a public Rust oracle to re-check whether a row still matches a View after a watcher event, without a round trip.
19. As a reviewer, I want property tests that compare the oracle with SQL, so that a compiler change cannot drift silently.
20. As a future M3 session, I want a core call whose request and page shapes mirror `query_items`, so that the tool is a one-to-one wrapper.

## Filter AST

JSON. Three combinators and one leaf:

```json
{"and": [
  {"field": "status", "op": "ne", "value": "closed"},
  {"or": [
    {"field": "priority", "op": "gte", "value": 3},
    {"field": "tags", "op": "has", "value": "urgent"}
  ]},
  {"not": {"field": "done", "op": "eq", "value": true}}
]}
```

- `and`, `or`: non-empty arrays of nodes. `not`: one node. Leaf:
  `field` (string), `op` (string), `value` (JSON, present only for operators
  that take one). No other keys.
- Limits: depth 8 (a leaf at the root is depth 1), 64 leaves, `in`/`has_any`/
  `has_all` arrays of 1 to 64 elements. An absent or `null` filter matches all.
- Field references are Field keys from `_list.toml` plus the reserved `title`,
  `done`, `created`, `parent`. `id` and `sort` are not filterable.
- Operators by Field type:

| Type | Operators | Value |
|---|---|---|
| any | `is_set`, `is_empty` | none |
| text, url, `title` | `eq`, `ne`, `in`, `contains`, `starts_with` | string, `in` array of strings |
| select | `eq`, `ne`, `in` | string |
| number, rating | `eq`, `ne`, `lt`, `lte`, `gt`, `gte`, `in` | finite JSON number |
| date | same as number | `YYYY-MM-DD` |
| `created` | same as number | RFC 3339 UTC with `Z` |
| checkbox, `done` | `eq` | boolean |
| multiselect | `has`, `has_any`, `has_all` | string, arrays of strings |
| relation | `has`, `has_any`, `has_all` | canonical ULID strings |
| `parent` | `eq`, `ne`, `in` | canonical ULID |
| secret (any type) | `is_set`, `is_empty` only | none |

- Compilation is strict: an unknown Field, an operator the type does not
  allow, a value of the wrong JSON type or format, `done` on a List that is
  not completable, or a select value outside declared `options.choices` (and
  not held by any Item, see group selection below) is
  `Error::Validation` naming the key and operator, before any SQL runs. The
  compiler reads the List's Fields from the same index snapshot it queries.
- `eq`, `ne`, `in` on text compare exact bytes. `contains` and
  `starts_with` are ASCII case-insensitive (SQLite `LIKE` semantics, with
  `%`, `_`, and the escape character escaped). Date values compare as
  text. `created` is normalised to a fixed-width instant before any
  comparison: the index projects `created` as RFC 3339 UTC with exactly nine
  fractional digits (`2026-12-12T00:00:00.000000000Z`; M1 accepts variable
  precision on input and `items.created` keeps the document's canonical
  variable-precision spelling), the
  compiler normalises filter operands the same way, and the oracle and
  Cursor keys use the normalised form, so text order is chronological order.
- Absent values. A Field with no value in the Item (no `item_fields` row,
  `done` NULL, `parent` missing) never matches a comparison operator, `ne`
  included. `is_set` is "a value is present and, for multiselect and relation,
  the array is non-empty"; `is_empty` is its negation. The empty-array rule
  is new in M2: M1 projects an empty array as a row holding `[]`, and the
  compiler treats that row as empty (`has*` cannot match it anyway). An empty
  string is a present value. Every leaf is two-valued (absent makes it false), so `not`
  is plain negation: `{"not": {"field": "status", "op": "eq", "value": "open"}}`
  matches Items with no status, while `{"op": "ne"}` does not. The oracle and
  the compiler enforce the same sentence.
- Secret Fields: presence comes from the `kind='secret'` row's `bool_value`;
  ciphertext is never compared.

The AST is published as `packages/schema/filter.schema.json` (MIT), the same
contract M3 uses for the `query_items` tool input, and `sort`, `group_by`,
and the Page shape are in the same file.

## Sort, Cursor, Page, Group

- `sort` is an array of at most three `{"field": key, "dir": "asc" | "desc"}`.
  Sortable: text, url, select, number, rating, date, checkbox Fields and
  `title`, `done`, `created`, `sort`. Not sortable: multiselect, relation,
  secret, `parent`. The compiler always appends `sort ASC, id ASC`, so order is
  total; with no `sort` that is the whole order (the List's manual order).
- Text sorts by ASCII case-folded bytes of its first 256 bytes, cut at a
  UTF-8 boundary (SQLite `NOCASE`); the Rust comparator
  reproduces it exactly, including SQLite's embedded-NUL behavior (comparison
  stops at NUL, then equal NUL-terminated portions compare prefix byte lengths).
  Absent values sort last in both directions.
  Select Fields with declared `options.choices` sort in declared order, then
  undeclared values `NOCASE`, then absent.
- `limit` defaults to 100, maximum 500 (the agent-API batch cap); 0 or more
  is `Validation`.
- The Cursor is an opaque string and is sealed, because a refill Cursor can
  anchor on an Item the Grant cannot read and a plain encoding would hand
  that Item's sort values and ULID to the Agent. Plaintext: canonical JSON
  array of the last examined row's keys (group key, sort values, `sort`,
  `id`, each `null` or its JSON value, with strings losslessly encoded as
  unpadded URL-safe base64 to avoid control-character escape expansion).
  Every text sort key is compared by its first 256 bytes (cut at a UTF-8
  boundary) in the order, the keyset comparison, and the oracle; values
  identical for 256 bytes are ordered by the remaining keys and `sort, id`;
  the Cursor stores exactly that prefix, so it is self-contained. SQL uses
  deterministic `mrlstr_prefix(text, 256)` with the same Rust boundary helper.
  No anchor lookup is needed after an Item is deleted or edited. Non-text
  components, including manual Sort and identity, remain unchanged.
  The plaintext is then sealed with ChaCha20-Poly1305 (XChaCha
  variant, random 24-byte nonce) under a per-process 32-byte secret created
  at `Index::open` and held by the `ReaderFactory`; the associated data is the SHA-256 of the canonical JSON
  of (Space ULID, List ULID, filter, sort, group_by; `limit` excluded). The
  token is unpadded URL-safe base64 of nonce plus ciphertext, at most 4 KiB
  for bounded components; an exceptionally long hand-edited manual Sort
  that exceeds this bound is rejected, never truncated. A Cursor presented with a different request, from an
  earlier process, or that does not authenticate is
  `Validation("cursor does not match this query; restart the query")`.
  Cursors therefore do not survive an app restart; a per-Profile key file
  was rejected as one more secret to protect for little gain.
- Pages are keyset pages, never offsets, so concurrent edits cause no
  duplicates or gaps for rows that did not move. Every sort column `v`
  becomes the pair `(v IS NULL, v)`: the flag always sorts ascending (absent
  last in both directions) and `v` follows `dir`, so the order is a plain
  lexicographic order over the pairs plus `sort, id`. The keyset `WHERE` is
  the row-value expansion over that sequence with every comparison written
  null-safe: prefix equality uses `IS` (so `NULL IS NULL` is true and a page
  that ends among absent values continues into the tie-breakers), the flag
  compares as an integer, and the value comparison is only evaluated when
  the flag is 0 on both sides, with `>` or `<` chosen per key direction and
  the key's collation (`NOCASE`, the choice `CASE`, or the `created`
  normalisation) applied on both sides. The oracle compares the same pairs
  with the same rule, and the property tests page with `limit` 1 through
  runs of absent values. A select with declared choices contributes a `CASE` that
  maps each choice to its index (at most 256 arms) and undeclared values to
  the choice count, followed by the value under `NOCASE`.
- `group_by` is one `{"field": key, "dir"?: "asc" | "desc"}`. Groupable:
  select, checkbox, date (the date itself), `done`, `created` (UTC day,
  `YYYY-MM-DD`), and `parent`. Not groupable in M2: multiselect and relation
  (one Item would sit in several groups), text, number, rating, url.
  The group key is prepended to the sort; absent sorts last as its own group
  with key `null`; checkbox and `done` order `false`, `true`, `null` ascending.
- A Page carries `rows` (each with the indexed Item and its `group_key`),
  `next_cursor` (absent when exhausted), `groups` (`[{key, count}]` over the
  whole filtered set, not the page, computed in the same snapshot; absent
  when not requested or when it could not be computed, see Permissions), and
  the Space's Index State. Per-group paging is the same request with an added
  leaf that selects the group: `eq` for a select, checkbox, date, `done`, or
  `parent` value; `is_empty` for the `null` group; for `created`, two leaves
  (`gte` the day's `T00:00:00Z` and `lt` the next day's). For that purpose
  `eq` and `in` on a select with declared choices accept a value the index
  holds even when it is not declared (the group list can only name values
  that exist), while Views and Item writes stay strict; the compiler checks
  the undeclared value against Items the Grant can Read in the same snapshot.
  A value held only by denied Items fails exactly like an unknown value.
  Custom Field references use parameterized correlated lookups, not one JOIN
  per Field, so 64 distinct Filter leaves plus Sort and Group remain valid.

## Permissions

Index reads stay trusted storage (M1). `query::items` is the Grant-aware
entry: it requires a Grant bound to the Actor and Space (as every M1 read),
runs the compiled query inside one deferred read transaction per call (so
refill fetches, group counts, and the Index State all come from one
snapshot), and keeps only rows whose Item path the Grant can
Read (ADR 0004 rules, `lists/<slug>/items/<ULID>.md`). Because gitignore-style
rules cannot be compiled to SQL safely, it refills in keyset batches of at
least 100 matches (bounded by the remaining examination allowance once an
Item is readable), stopping consumption at `limit` readable rows or exhaustion.
Unconsumed rows do not advance the anchor or examination count. The examination cap is
`limit * 20` rows clamped to 500..=10 000 (the `history::log` formula), counted
across the whole Page and enforced once the Page holds a readable Item.
While no readable Item has been found, the scan continues through the
filtered set so a rule-denied List is indistinguishable from an empty List:
no rows and no Cursor. If the cap stops a short non-empty Page,
`next_cursor` continues from the last examined Item, so an Agent denied most
of a List gets short Pages with a Cursor, never a silent end. Humans hold
the implicit all-paths Grant and pay nothing.

Group counts: for the human Grant or a Grant whose rules are the ADR 0004
defaults for its level, counts come from SQL `GROUP BY`. For a Grant with
explicit path rules, counts come from a Rust keyset scan in batches of 1 000
matches with the same path check. The 10 000-row cap applies once a readable
Item is found, counting examined Items across the whole scan. While none is
readable it continues to exhaustion and returns empty counts, like an empty
List. Past the cap after a readable Item is found, `groups` is absent
and `groups_omitted` is `ScanCapExceeded` (the other value, `NotRequested`,
means no `group_by`). Counts never include denied Items.

A filter on a Field the Agent can read but on Items it cannot reveals nothing
beyond "zero matches", the same as `item::all` today. Secret values never
enter the result: rows carry the M1 `fields_json`, where a Secret Field the
Item holds appears as `{"present": bool}` and one it lacks is absent.

## Views

`[[views]]` in `_list.toml` becomes typed. Format stays 1: M1 readers already
accept any view table, and M2 readers tolerate what they cannot type.

```toml
[[views]]
filter = { and = [ { field = "status", op = "ne", value = "closed" } ] }
group_by = { field = "status" }
layout = "kanban"
name = "Open by status"

[[views.sort]]
dir = "desc"
field = "priority"
```

- Keys: `name` (required; 1 to 64 characters, no control characters, unique
  per List ASCII-case-insensitively), `layout` (a Kind; default the List's
  Kind), `filter`, `sort`, `group_by`, each the TOML image of the JSON node
  (same keys and values; the canonical emitter chooses the layout, so a diff
  shows the changed leaf, not an escaped JSON string). Unknown keys are
  rejected on write.
- Views are addressed by name; nothing references a View, so no ULID.
  Rename is an update with a new name.
- Validation on write uses the same compiler as queries, against the List's
  Fields in the same manifest. On read, the manifest holds each entry as
  either a typed View or a raw table with its reason (`ViewEntry::Valid` or
  `ViewEntry::Invalid { name, raw, reason }`); an invalid entry is reported as
  such and round-tripped verbatim on the next manifest write, so a hand edit
  or an older client cannot make the List unreadable or lose the entry. View
  Ops may not create or update an invalid entry; delete by name works on both.
- `list::create` seeds one View named `All` (no filter, no sort, no group).
  Existing Lists are not migrated; an empty `views` means no saved Views.
- `list::update_schema` that removes or retypes a Field a valid View
  references is `Validation` naming the Views, matching the completable rule
  (#29): fix the Views first.
- Writes: `view::create`, `view::update`, `view::delete` rewrite `_list.toml`
  through the Writer under the Space write lock (the `list::update_schema`
  path) with the new Ops `create_view`, `update_view`, `delete_view` and
  object category `view` (`create_view: 1 view in Reading`; `{list}` is the
  List name, as for Item Ops). Deleting a View
  edits a manifest, so `confirm_deletes` does not apply. No new Grant rule:
  ADR 0004 already puts `_list.toml` at Propose for default Agent Grants,
  which is why `create_view` over MCP waits for Proposals (M4).

### `options.choices`

For `select` and `multiselect` Fields, `options.choices` is recognised: an
array of 1 to 256 unique non-empty strings. When present, Item writes through
core (the Item document's Field validation, `Validation` naming key and
value), filters, Views, and `group_by` reject values outside it, and groups
follow the declared order. When absent, behaviour is as in M1. Other option
keys stay opaque. Reads and index projection tolerate Items that violate
`choices` (validated on write, tolerated on read), so a hand edit of the
choice list cannot make a Space unindexable; `update_schema` that narrows
`choices` revalidates Items and rejects, as `completable = false` does.

## Index: format 2, Index State, readers

- `INDEX_FORMAT` becomes 2. `meta` gains
  `state TEXT NOT NULL CHECK (state IN ('committed', 'dirty', 'stale'))`,
  written in the same transaction as `head_oid`; `lists` gains
  `completable INTEGER NOT NULL CHECK (completable IN (0, 1))`, the
  effective flag (`kind = checklist` or the opt-in), so the compiler can
  validate `done` from the snapshot; `items` gains `created_instant TEXT NOT
  NULL`, the normalised `created`. The format mismatch rebuilds
  every Profile once on first open, through the existing rule.
- Index State per Space: `Committed { head }` (rows equal the tree at `head`;
  `head` is absent for an unborn branch), `Dirty` (rows come from current
  files of a dirty worktree, `head_oid` NULL), `Stale` (a sync failed and
  rolled back; rows are an earlier complete projection, `head_oid` NULL, a
  rebuild is pending). `Index::reconcile` treats `Dirty` and `Stale` as
  rebuild triggers exactly as NULL is treated today. Readers never rebuild.
- `ReaderFactory`: `Index::reader_factory` returns a cheap `Clone + Send +
  Sync` handle (path, expected format, Cursor key) taken once while the
  writer is free; `ReaderFactory::open` then creates `IndexReader`s without
  touching the writer mutex, so a request arriving mid-rebuild opens its
  reader immediately. The contention test acquires readers through the
  factory while the rebuild is parked.
- `IndexReader`: opened from a `ReaderFactory`, owns its own read-only
  connection on the same WAL file, holds no lock, is `Send` and not `Sync`,
  and is cheap enough to open per window or per request. It verifies the index
  format on open and returns `Validation` on a mismatch; after `Index::open`
  in the same process that cannot happen, the check guards a second process. Every read runs in its own deferred transaction that ends with
  the call, so a long-lived reader cannot block WAL checkpoints. The M1 read
  set (`items_in_list`, `item`, `lists_in_space`, `spaces`, `context_entries`,
  `logical_rows`) is available on readers; `Index` keeps them for callers that
  already hold the writer. New: `state(space)` and the trusted `query`.
- The writer is unchanged: `after_write`, `sync_space`, `rebuild_space`, and
  the watcher keep the single connection behind the mutex. A WAL reader
  observes each sync as one atomic snapshot because every sync is one
  IMMEDIATE transaction.
- Transitions still arrive through `WatcherEvent` (`SyncReport`); readers
  answer "what am I showing now".

```mermaid
flowchart LR
  W[Writer: after_write, sync_space, watcher] -->|IMMEDIATE txn| DB[(index.sqlite WAL)]
  R1[IndexReader: UI window] -->|read-only snapshot| DB
  R2[IndexReader: MCP request] -->|read-only snapshot| DB
  DB -->|meta.state| S{Committed / Dirty / Stale}
```

## Core API

Signature sketches; names follow the glossary.

```rust
// query (mrlstr-core::query)
pub struct QueryRequest { pub list: Ulid, pub filter: Option<Filter>, pub sort: Vec<SortKey>,
                          pub group_by: Option<GroupBy>, pub limit: Option<u32>, pub cursor: Option<Cursor> }
pub struct QueryPage { pub rows: Vec<QueryRow>, pub next_cursor: Option<Cursor>,
                       pub groups: Option<Vec<Group>>, pub groups_omitted: Option<GroupsOmitted>, pub state: IndexState }
pub enum GroupsOmitted { NotRequested, ScanCapExceeded }
pub struct QueryRow { pub item: IndexedItem, pub group_key: Option<serde_json::Value> }
pub struct Group { pub key: Option<serde_json::Value>, pub count: u64 }
pub fn items(reader: &IndexReader, space: &Space, request: QueryRequest, actor: &Actor, grant: &Grant) -> Result<QueryPage>;
// the public oracle
pub fn matches(filter: &Filter, item: &IndexedItem, fields: &[Field], completable: bool) -> Result<bool>;
pub fn compare(sort: &[SortKey], group_by: Option<&GroupBy>, a: &IndexedItem, b: &IndexedItem, fields: &[Field]) -> Ordering;
// index
impl Index { pub fn reader_factory(&self) -> ReaderFactory; }
impl ReaderFactory { pub fn open(&self) -> Result<IndexReader>; }
impl IndexReader { pub fn state(&self, space: Ulid) -> Result<IndexState>; /* M1 read set, plus trusted query */ }
pub enum IndexState { Committed { head: Option<Oid> }, Dirty, Stale }
// view
pub fn all(space: &Space, list: Ulid, actor: &Actor, grant: &Grant) -> Result<Vec<ViewEntry>>; // Valid(View) | Invalid { name: Option<String>, reason }
pub fn create(space: &Space, list: Ulid, input: ViewInput, actor: &Actor, grant: &Grant) -> Result<WriteResult<View>>;
pub fn update(space: &Space, list: Ulid, name: &str, input: ViewInput, actor: &Actor, grant: &Grant) -> Result<WriteResult<View>>;
pub fn delete(space: &Space, list: Ulid, name: &str, actor: &Actor, grant: &Grant) -> Result<WriteResult<()>>;
```

`Filter`, `SortKey`, `GroupBy`, and `Cursor` are serde types whose JSON is the
AST above; `Cursor` is a newtype over the opaque string. Writes take `&Space`
and lock as every M1 write does. Cursor sealing needs `sha2`,
`chacha20poly1305`, and a CSPRNG (`rand` or `getrandom`); record provenance
as M3 does for its new crates. `QueryRequest`
mirrors `query_items(list, filter?, sort?, limit?, cursor?)` plus `group_by`,
so the M3 tool passes its arguments through and returns the Page. Errors reuse
the M1 enum; no new variants.

## Release pipeline

- `release.yml` runs on `v*` tags. First job: the tag (without `v`) must
  equal the version in the workspace `Cargo.toml`, `tauri.conf.json`, and the
  desktop `package.json`, else fail before building. Then `tauri-action`
  (pinned to a commit SHA, per the Actions policy) on `ubuntu-24.04`,
  `windows-2025`, and `macos-15` (`aarch64-apple-darwin` only) builds
  unsigned `.msi` and `.exe`, `.dmg`, `.AppImage` and `.deb`, with updater
  artifacts (`.sig`) and `latest.json`, into a draft GitHub Release; a tag
  with a pre-release suffix marks the Release pre-release. The maintainer
  publishes by hand.
- `release-manifest.yml` runs on `release: published`: downloads
  `latest.json` from the Release, uploads it to the R2 bucket
  `mrlstr-releases` as `latest.json` with `Cache-Control: no-cache` using the
  Wrangler CLI and a bucket-scoped token from the `releases` GitHub
  environment, then fetches `https://releases.mrlstr.com/latest.json` and
  compares. A draft never reaches updaters.
- The Tauri updater keypair is generated offline by the maintainer
  (planning `08-launch-gates`): the public key goes into `tauri.conf.json`
  (`plugins.updater.pubkey`, endpoint `https://releases.mrlstr.com/latest.json`,
  `bundle.createUpdaterArtifacts = true`); the private key and password live
  only in the `releases` environment and a password manager with one sealed
  backup. The app does not load the updater plugin until M7, so the config is
  inert at runtime and only drives signing at build time.
- `scripts/version.py --check` is the CI check; `--set X.Y.Z` edits the three
  files. No automatic bumping. Bucket, custom domain, token, and environment
  secrets are maintainer dashboard work tracked as a `needs-human` ticket; the
  Workers deploy token entry in the planning doc 10 credential register gets a sibling
  row for the R2 token.

## Tests and gates

Good tests here exercise public behaviour: a request in, a Page out, compared
to an independent answer. Prior art: `tests/index.rs` (index equals rebuild,
retry on moved HEAD), `tests/concurrency.rs`, `tests/history.rs` (page caps
and cursors), `tests/permissions.rs`, `tests/json_schema.rs`, `tests/perf.rs`.

- Property tests (`proptest`, new dev-dependency of `mrlstr-core`, light
  tier): generate a List schema with every Field type including a secret one
  and optional `choices`, 0 to 40 Items with random present and absent values,
  filters to depth 4, sorts of up to 3 keys, and an optional group. Assert the
  SQL result set and order equal the oracle's, and that paging with `limit`
  1 to 5 through Cursors yields the single-query sequence. 256 cases in CI;
  `PROPTEST_CASES` raises it locally. Failing cases are committed as
  regression examples.
- Reader contention: a 10k-Item Space; the index mutex is held through a
  rebuild parked mid-walk by the existing hidden hook; concurrent readers
  complete queries within a short bound and see the pre-rebuild snapshot with
  `Committed`; after the rebuild commits a fresh read sees the new rows.
- Cursor: a sealed Cursor decrypts only with the same request hash and
  process key; a tampered or replayed token is `Validation`; a refill Cursor
  anchored on a denied Item at the 500-row examination boundary reveals
  neither its identity, title, nor manual Sort value when decoded as base64
  and continues to the next readable Item; a text Sort key longer than 256
  bytes pages exactly.
- Index State: a failed sync leaves `Stale` with the previous rows readable;
  a dirty projection leaves `Dirty`; a clean sync leaves `Committed { head }`;
  `reconcile` rebuilds both non-committed states; a format-1 file rebuilds
  once and reads as format 2.
- Permissions: an Agent with a rule denying half the Items gets full pages,
  a Cursor, and counts that exclude denied Items; a rule-denied List yields
  the same result as an empty List even beyond the examination cap, because
  the scan continues while the Page has no readable Item; the cap applies
  once a Page holds a readable Item. A Grant for another Space or Actor is
  `Permission` with empty path and level `none`.
- Select tolerance: an undeclared value held only by denied Items returns the
  identical Validation message as an unknown value, for `eq` and `in`;
  readable-held undeclared values are accepted by both and return the Item.
- Field references: 64 distinct `is_set` leaves with additional custom Sort
  and checkbox Group Fields page successfully and equal the oracle.
- Group cap: more than 10 000 wholly denied matches return the same empty
  counts and omission state as an empty List; readable matches past the cap
  still omit all counts with `ScanCapExceeded`.
- Views: round trip, invalid view tolerated on read and preserved on rewrite,
  duplicate names rejected, `update_schema` blocked by a referencing View,
  `git log` shows `create_view: 1 view in <List>` with Actor and Batch
  trailers, `list::create` seeds `All`, `list.schema.json` and the new
  `filter.schema.json` validate serializer output.
- Performance (ignored release gates, M1 pattern): a filtered, sorted,
  grouped query with `limit` 100 over 10,000 Items < 50 ms, and opening an
  `IndexReader` through the factory < 5 ms, asserted on Linux and macOS with the 3x CI
  multiplier, reported on Windows.
- Release: a tag whose version disagrees with the files fails the verify job
  (tested with a throwaway tag on a fork or with `act`-free unit tests of
  `version.py`); the first real tag produces a draft Release with artifacts
  for the three runners and a `latest.json` whose asset URLs resolve.

## Deliverables and tickets

Six tracer bullets. An edge `B → A` means B is blocked by A.

1. **Index format 2 and readers** [M]: `meta.state`, `IndexState`,
   `IndexReader`, reader read set, contention and state tests.
2. **Filter AST, queries, oracle** [M; proptest L]: AST types and JSON
   Schema, strict compiler, Sort, Cursor, Group, `query::items` with Read
   refill and counts, oracle as public API, property tests, perf gate;
   `2 → 1`.
3. **Saved Views and choices** [M]: typed `[[views]]`, invalid-view
   tolerance, `options.choices`, View Ops and `view::*`, `list::create`
   seeding, schema package; `3 → 2`.
4. **Release prerequisites** [needs-human]: updater keypair, `releases`
   environment and secrets, R2 bucket, custom domain, token, register row.
5. **Release pipeline** [L]: `release.yml`, `release-manifest.yml`,
   `version.py`, updater config, first draft Release; `5 → 4`.
6. **Docs** [L]: README status, this spec to Implemented, DECISIONS and
   GLOSSARY touch-ups, skill skeleton note on the query shape, note to M3
   for the `query_items` switch; `6 → 2, 3, 5`.

## Open items

- Relation target List (`options.target_list`) so filters and groups can
  resolve titles and joins: M5.
- Multiselect and relation `group_by` (one Item in several groups): M5 with
  the kanban design.
- Relative dates and local-day bucketing: client-side in M5; revisit if
  Agents ask for them.
- `query_items` over MCP switches from file reads to `query::items` when
  ticket 2 merges; owned by the M3 session.
- Reader pool sizing is the client's concern; if the desktop opens many
  windows, M5 decides whether to share a reader per window or per query.

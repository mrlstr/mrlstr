# File format v1: flat front matter, slugs plus ULIDs

Each Space repository contains `_space.toml`, `context/<key>.md`,
`lists/<slug>/_list.toml`, and `lists/<slug>/items/<ULID>.md`. Manifests
(`mrlstr.toml`, `_space.toml`, `_list.toml`) are TOML with `format = 1`.
Space and List directories use human-readable slugs; their manifests carry
ULIDs so identity survives renames.

Items are Markdown with flat YAML front matter. Reserved keys are `id`,
`title`, `done`, `sort`, `created`, and `parent`; Field keys must not collide.
`title` is mandatory. `done` exists only for checklist Lists or explicit opt-in;
absence means not applicable. Items carry `created` only; `updated` and author
come from Git. Context Entries also carry `author` and `updated` for TTL expiry
without walking history.

Serialization sorts keys, emits one Field per line with stable quoting, and
uses LF only; Space repositories set `core.autocrlf=false`. A reader encountering
a higher `format` opens the Space read-only with a clear error. A lower format
is migrated forward in one commit on first write.

M1 reserves `secret = true` per Field definition, `[commit] template` in
`_list.toml`, `[[templates]]` in `mrlstr.toml`, and
`keys/<space-ulid>.age` in Profile state. These reservations avoid a later
format migration; they do not imply encryption or templates are implemented.

## Considered options

ULID directories preserve identity but make `git log` paths unreadable.
A nested `fields:` map adds indentation and noisy diffs. One file per List
couples independent Item edits and creates conflicts. JSON lacks comments
and produces poorer human-edited diffs than TOML and Markdown.

## Consequences

Renames are `git mv` in one commit, not new identities. Changing a Field to
a Secret Field rewrites affected Items in one Batch; earlier plaintext remains
in history. JSON Schema is the public file-format contract, published under
MIT in `packages/schema` for `_list.toml` and Item front matter, with tests
validating serializer output against it.

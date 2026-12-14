---
name: mrlstr
description: "Work inside Mr. Lister Spaces through the mrlstr MCP server: read Lists, add and update Items, keep Context Entries across sessions."
---

# Mr. Lister

Mr. Lister keeps the user's Lists as plain files in Git repositories called
Spaces. You reach them through the `mrlstr` MCP server; the user decides which
Spaces you may read or write, and every write becomes a Commit the user can
inspect and undo.

## Connect

The repository's `.mcp.json` starts `mrlstr-mcp-stdio`, a bridge to the
desktop app's loopback server. The desktop app must be running; otherwise the
bridge exits with "Mr. Lister is not running". No token lives in
configuration: the bridge keeps it in the OS keychain after pairing.

## Pair once

1. Call `pair_request` with your name (and an instance hint if you run in
   more than one place). The reply carries a request id.
2. Tell the user to open the Agents page in Mr. Lister, approve the request,
   and read you the six-digit Pairing Code shown there.
3. Call `pair_complete` with the request id and the code. The bridge stores
   the token; from now on every call is authenticated.

A wrong code returns `VALIDATION` with `attempts_left`; ask the user to read
it again. The code expires after five minutes and locks after five wrong
attempts: `PAIRING_EXPIRED` or `PAIRING_LOCKED` means that request is gone,
so start over with a new `pair_request`. `VALIDATION` with the hint "the user
has not approved yet" means wait for the approval, then retry.

## Start every session

1. `get_onboarding` returns the current working notes; re-read it when its
   `version` changes.
2. `whoami` tells you your name and which Spaces you may reach at what level
   (`read`, `propose`, `write`).
3. `get_digest` for each granted Space: Lists, what changed since a time, and
   Context Entries. Do not re-fetch what the digest already covers.
4. `context_list` for notes left by earlier sessions; resume from them
   instead of rediscovering.

## Tools

| Group | Tools |
|---|---|
| Pairing | `pair_request`, `pair_complete` |
| Identity | `whoami`, `get_onboarding` |
| Read | `list_spaces`, `list_lists`, `get_list`, `query_items`, `get_digest` |
| Write | `create_list`, `add_items`, `update_items`, `delete_items` |
| Context | `context_get`, `context_set`, `context_list`, `context_delete` |

Address a List by its ULID or as `Space/List`. `query_items` pages Items in
sort order; pass the `cursor` it returns for the next page. Write tools take
up to 500 entries and return the `batch` and `commit` they produced. Field
values must match the List's declared types and, for select Fields, its
choices. `create_list` needs a name and a kind: checklist, table, kanban, or
cards. Secret Fields are never shown to you and cannot be written.

## Conventions

- Write findings into a List Item, not only into chat. Chat scrolls away;
  Items persist, are versioned, and are visible to the user.
- When you store a note with `context_set`, set a TTL (default 7 days, max
  90). Keys are lowercase words joined by hyphens.
- A Space may require the user to confirm deletions; then `delete_items`
  returns `CONFIRMATION_REQUIRED`. Tell the user instead of retrying.
- Under a `propose` Grant, writes return `LEVEL_TOO_LOW` until Proposals
  arrive in M4. Ask the user for Write access instead of working around it.

## Errors

Errors carry a `code`, a `message`, and often a `hint`.

| Code | Meaning |
|---|---|
| `FORBIDDEN_SPACE`, `LEVEL_TOO_LOW` | The user has not granted that access. Ask them. |
| `NOT_PAIRED` | No valid token. Pair again. |
| `PAUSED` | The user paused all Agents. Wait. |
| `VALIDATION` | Wrong arguments. Read the message and fix them. |
| `CONFIRMATION_REQUIRED` | The user must delete these in Mr. Lister. |
| `RETRY` | The Space changed while writing. Retry once. |
| `RATE_LIMITED` | Slow down; `retry_after` says how long. |
| `NOT_RUNNING` | The desktop app went away. Tell the user. |

Read the `hint` and retry once before asking the user.

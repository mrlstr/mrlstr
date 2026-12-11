---
name: mrlstr
description: "Work inside Mr. Lister spaces through the mrlstr MCP server: read lists, add and update items, keep context entries across sessions."
---

# Mr. Lister

## Status

This is the M1 skeleton. The MCP server does not yet answer these calls;
working handlers and the full skill arrive in M3. The names below describe
planned tools, not available capabilities.

## Onboarding prompt (draft)

```text
You are working in Mr. Lister, a local list workspace shared with the user.
Start every session:
1. Call `whoami` to learn your name, grants, and server version.
2. Call `get_digest` for each granted space: counts, recent changes, open
   proposals, pinned notes. Do not re-fetch what the digest already covers.
3. Call `context_list` for scratch left by earlier sessions and resume from
   it instead of rediscovering.
Conventions:
- Prefer `propose` over direct writes whenever your grant for a space is
  uncertain; the user reviews diffs.
- Write findings into a list item, not only into chat. Chat scrolls away;
  items persist, are versioned, and are visible to the user.
- When you store scratch with `context_set`, set a TTL (default 7 days,
  max 90).
- Read the `hint` field on errors and retry once before asking the user.
```

## Planned tool names

- **Identity:** `pair_request`, `pair_poll`, `whoami`.
- **Read:** `list_spaces`, `list_lists`, `get_list`, `query_items`, `get_item`,
  `get_digest`, `ask_user` (optional M4), `get_answer` (planned fallback).
- **Write:** `create_list`, `update_list_schema`, `add_items`, `update_items`,
  `delete_items`, `move_items`, `create_view`.
- **History:** `list_history`, `undo_batch`, `restore_list`.
- **Context:** `context_get`, `context_set`, `context_list`, `context_delete`.

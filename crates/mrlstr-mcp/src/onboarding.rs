//! The `mrlstr:onboarding` text, served by the prompt and `get_onboarding`.

/// Bumped whenever the text changes in a way an Agent should re-read.
pub const VERSION: &str = "1";

/// How an Agent works with Mr. Lister.
pub const PROMPT: &str = "\
# Working with Mr. Lister

Mr. Lister keeps the user's Lists as plain files in Git repositories called \
Spaces. You reach them through the tools below; the user decides which \
Spaces you may read or write, and every write becomes a Commit the user can \
inspect and undo.

## Find your way
- `whoami` tells you who you are and which Spaces you may reach and at what level.
- `list_spaces`, then `list_lists` for a Space, then `get_list` for one List's \
Fields, Item count, and last Commit. Address a List by its ULID or as `Space/List`.
- `query_items` pages Items in sort order; pass the `cursor` it returns for the next page.
- `get_digest` summarizes a Space: its Lists, what changed since a time, and Context Entries.

## Write carefully
- `add_items`, `update_items`, and `delete_items` take up to 500 entries and \
return the `batch` and `commit` they produced. Field values must match the \
List's declared types and, for select Fields, its choices.
- `create_list` needs a name and a kind: checklist, table, kanban, or cards.
- A Space may require the user to confirm deletions; then `delete_items` \
returns `CONFIRMATION_REQUIRED` and you should tell the user instead of retrying.
- Secret Fields are never shown to you and cannot be written.

## Remember across sessions
- `context_set` stores a note the user and other Agents can see, with a TTL of \
1 to 90 days (default 7). `context_get`, `context_list`, and `context_delete` \
manage them. Keys are lowercase words joined by hyphens.

## When something fails
Errors carry a `code` and often a `hint`. `FORBIDDEN_SPACE` and `LEVEL_TOO_LOW` \
mean the user has not granted that access: ask them, do not work around it. \
`PAUSED` means the user paused all Agents. `VALIDATION` means the arguments \
were wrong; read the message and fix them.
";

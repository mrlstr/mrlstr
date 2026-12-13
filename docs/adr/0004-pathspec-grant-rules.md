# Grants are ordered pathspec rules checked against the tree diff

Amended 2026-12-12 (M3): `context/**` follows the Grant level, and a Write
Grant may add a new List manifest.

A Grant carries an ordered list of `(gitignore-style glob, level)` rules
matched against repository-relative paths; last match wins. Core evaluates
the commit's actual tree diff before committing, not the caller's claimed
paths. Reveal is a separate boolean on the Grant, never a pathspec level.

Default rules give `lists/**` the Grant level, `context/**` the Grant level,
`_list.toml` Propose, and `_space.toml` none. The `_list.toml` rule applies
to List manifests under `lists/<slug>/`; gitignore-style basename matching
and rule order make it override the broader `lists/**` rule. One exception:
a `lists/<slug>/_list.toml` whose tree-diff `ChangeKind` is Added gets the
Grant level, and only if no List with the same ULID exists in HEAD. Core computes that kind from the actual diff, so no client can
claim it.

The Agent's handle is only opened on granted repositories: the repository
boundary in ADR 0001 and the architecture is the first lock. Core may read
ungranted repositories internally when an operation's correctness needs it,
such as finding every Space a Batch touched before undoing it, as long as
nothing read there reaches the Agent; the operation then fails with a
Permission error that names no Space. The tree-diff
pathspec check is the second lock. From M1 every write passes through core's
check with an Actor; the human Actor holds an implicit all-paths Write Grant
until M3 loads real Grants.

## Considered options

A Space-level boolean cannot express later per-List Grants. Checking
caller-declared paths is trivially bypassed by changing other files.
Enforcing permissions in MCP would make clients privileged shortcuts;
`AGENTS.md` requires core to own writes and permission checks.

## Consequences

Per-List Grants later require more rules, not a new permission model.
Creating a List is a Write: the Task Board pattern has Agents open new Lists,
and a new manifest changes no existing schema. Changing or deleting an
existing List manifest requires Propose, even when Item paths allow Write,
because it rewrites what every Item in the List means. A Read Grant cannot
set or delete Context Entries, because Read is observation, never mutation.
A bug in MCP cannot widen access beyond
the granted repository handles and core's tree-diff check.

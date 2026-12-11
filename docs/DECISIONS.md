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

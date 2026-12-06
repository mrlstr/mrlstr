# Agent instructions

- Read `GLOSSARY.md` before naming anything. Use its terms in code, API paths, UI copy, and commits. If you need a word it does not have, add it there first.
- Check `docs/adr/` before changing architecture, storage, auth, sources, or outputs. If you must deviate, write a new ADR and delete the superseded one.
- Keep `docs/DECISIONS.md` current when a design question is settled in conversation.
- Mr. Lister stores authoritative files in one SHA-256 Git repository per space; SQLite is disposable.
- The Rust core owns writes and permission checks. Desktop and MCP are clients, never privileged shortcuts.
- Profiles isolate agent grants and private state. No token or credential belongs in a space repository.
- Core, MCP, stdio, and file-format specifications are MIT. Applications and sync are FSL-1.1-MIT.
- M0 is a scaffold. Never represent unavailable handlers, pairing, or sync as implemented.
- Commit messages: conventional commit subjects with an imperative description, body explains why. Include `Co-authored-by: factory-droid[bot] <138933559+factory-droid[bot]@users.noreply.github.com>` when an agent authored the change.

## Agent skills

Skills install from `skills-lock.json` into the ignored `.agents/skills/` directory.
They are shared via [mrlstr/agent-kit](https://github.com/mrlstr/agent-kit),
using `scripts/sync-into.ps1` there; see agent-kit README for installation.
Keep installed upstream content unchanged so lock hashes remain valid.
Use them at these points:

| When | Skill |
|---|---|
| A new design question or milestone opens | `grill-with-docs` (calls `grilling` + `domain-modeling`); for a milestone too big for one session, `wayfinder` |
| Terms or ADRs change | `domain-modeling` |
| A grilled conversation is ready to become a spec | `to-spec`, then `to-tickets` |
| Building a ticket | `implement` (test-first); `rust-skills` for any `.rs`; `tauri` family for the desktop shell |
| A fact is needed from outside the repo | `research` |
| "How should it look / behave?" | `prototype` |
| Before a PR | `code-review` |
| Diagrams in docs | `mermaid-diagrams` (in Markdown); `diagram-design` for standalone branded visuals |

Issue tracker: GitHub Issues on this repo. Triage labels: `ready-for-agent`, `needs-human`, `blocked`, `in-progress`, `done`. Wayfinder labels: `wayfinder:map`, `wayfinder:research|prototype|grilling|task`.

## Delegation and model tiers

The main session orchestrates; it does not read files, run searches, or do research itself. Every exploration, research pass, or bounded edit goes to a subagent with an explicit `complexity` tier, and only the summary comes back. The tier is the cost control.

| Tier | Use for | Default droid |
|---|---|---|
| `light` | file reads, searches, fact-finding, boilerplate, tests, CSS, docs edits, spec/standards review | `explorer` (read-only) or `worker` |
| `medium` | features, refactors, `implement` runs, code review fixes | `worker` |
| `heavy` | architecture decisions, permission and auth boundaries, encryption, tricky Rust ownership | `worker`, and only when the ticket says so |

Rules:
- Never pass more context to a subagent than the ticket, the relevant ADRs, and the file list. Point it at `GLOSSARY.md` and `AGENTS.md`; do not paste them.
- Return bounded findings directly unless the ticket asks for a tracker comment or persistent document.
- Research goes to `research` on `light`; it must cite primary sources and write to `docs/research/`.
- Model routing per tier is set in Settings > Subagents (Light / Medium / Heavy task models). Custom droids in `.factory/droids/` use `model: inherit` so that routing applies.

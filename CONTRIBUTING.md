# Contributing

Read AGENTS.md, GLOSSARY.md, and relevant ADRs before changing code.
Use conventional commit subjects, for example `feat(core): initialize a space`.

## Developer Certificate of Origin

Every commit in a pull request must carry a `Signed-off-by: Name <email>`
trailer (`git commit -s`) whose email matches the commit author. The trailer
certifies the Developer Certificate of Origin 1.1
(https://developercertificate.org/). It is a sign-off, not a CLA.

Commits made before this policy was adopted (anything already on main before
the DCO check landed) are exempt and will not be rewritten; the check inspects
only the commits of each pull request. Commits authored by bots such as
Dependabot are exempt. Merge commits inside a pull request are ignored because
main uses squash merges, and the squash commit keeps the trailers.
The check runs on `pull_request`, so the workflow and the script come from
the pull request itself; a change to either shows in the diff and reviewers
must treat it as part of the change under review.

## Fixing a missing sign-off

For the last commit:

```text
git commit --amend -s --no-edit
```

For several commits:

```text
git rebase --signoff origin/main
```

Then force-push your own branch. To run the check locally, run
`python scripts/dco-check.py` from a branch; it checks the commits of the current branch since its merge base with `origin/main`.

## Agent-authored changes

Agents commit with `-s` under the maintainer's configured identity and add
the trailer `Co-authored-by: factory-droid[bot] <138933559+factory-droid[bot]@users.noreply.github.com>`.

## Pull requests

Work on a branch, open a pull request, and merge by squash. The required checks
on main are the CI jobs, the secrets scan, the private content guard, and DCO.
Never push to main.

Skills install from `skills-lock.json` into the ignored `.agents/skills/` directory.
They are shared via [mrlstr/agent-kit](https://github.com/mrlstr/agent-kit),
using `scripts/sync-into.ps1` there; see agent-kit README for installation.
Do not vendor or rewrite installed skills.

Before opening a PR, run from the repository root:

```text
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo nextest run --workspace
cargo deny check
pnpm install --frozen-lockfile
pnpm -r build
cargo check -p mrlstr-desktop
```

Install cargo-nextest and cargo-deny with `cargo install --locked`.
Review dependency lockfile changes and keep GitHub Actions pinned to commit SHAs.
Node follows the Active LTS line (`lts/*`); when a new line becomes Active LTS each
October, raise `engines.node` in package.json in the same PR that adopts it.
Follow CODE_OF_CONDUCT.md. Report vulnerabilities as described in SECURITY.md.

# Contributing

Read AGENTS.md, GLOSSARY.md, and relevant ADRs before changing code.
Use conventional commit subjects, for example `feat(core): initialize a space`.
Every contributor must certify the Developer Certificate of Origin 1.1
(https://developercertificate.org/) by adding a `Signed-off-by: Name <email>`
trailer to every commit (`git commit -s`). This is a sign-off, not a CLA.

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

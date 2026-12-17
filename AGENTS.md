# AGENTS.md

O-Machine is a cloud-authoritative, headless Rust microkernel for a continuous personal AI agent, modeled on Alan Turing's 1939 Oracle Machine (`o-machine`).

## Repository governance

This repository's governance layer is managed by repo-seed; product code remains repository-owned. [`.repo-seed/manifest.json`](.repo-seed/manifest.json) is authoritative for managed files, capability state, governance paths, external sources of truth, and the installed repo-seed version.

Route governance work explicitly:

- Change or pull-request review must use `repo-review`.
- Authoring or changing prompts, context injections, tool schemas, tool outputs, or model-facing errors must use `agent-native-surface`.
- A durable choice with meaningful alternatives must use `repo-decisions`.
- New complexity, delivery, ownership, security, release, or incident signals must use `repo-governance`.
- Seeding, adoption, governance-layer upgrades, or upstream repair must use the global `repo-seed` skill. If it is unavailable, stop and ask rather than hand-copying upstream governance.
- Ordinary implementation follows this file and the linked project documents without invoking repo-seed again.

If automatic skill activation is unavailable, read the linked resident `SKILL.md` directly and follow it.

## Repository layout

See [docs/architecture.md](docs/architecture.md) for the module map and seams. Directories named there are the canonical layout; anything else is user code.

## Code readability

Write code for human readers. Keep the primary logic path visible; introduce an abstraction only when it hides more complexity than its indirection adds; choose names that reveal domain meaning, effects, and cost; use one repository term per concept; and keep behavior within its owning boundary.

Follow [docs/development.md](docs/development.md#naming-and-contract-alignment) for workspace-wide naming and contract alignment:

- **Canonical ubiquitous language, abbreviation boundary & minimal public surface**: Public modules, types, constants, traits, struct fields, and method parameter orders must match the architecture baseline 1:1 with full domain words (100% `OMACHINE_*` for every env var — never `OM_*`; short forms reserved for binaries, compact protocol/key prefixes, and high-frequency model tools), shared pure validators/metadata helpers hoisted once into `crates/proto`, and internal mechanisms (`run_turn`, `execute_batch`, lock tables, guards, compactor workers, built-in capability structs) kept private or `pub(crate)`.
- **Backward-compatible public contracts (`v0.1.0+`) & clean internal mainline**: Starting from formal `v0.1.0`, preserve backward compatibility across `0.1.x` releases for persisted storage schemas (forward-only SQLite migrations with pre-migration auto-backup), wire protocols (`om-ext/1` `api_level` / `features`, HTTP/WS frames, Homie IPC), `config.toml` / `extension.toml` / `OMACHINE_*` keys, CLI flags, and versioned extension contracts (`<interface>@<major>.<minor>`). Keep internal crate boundaries clean and single-track without dead branches or unowned code; whenever an internal or versioned contract evolves, update every in-repository caller, test, spec (`docs/specs/`), repository doc (`docs/`), and architecture baseline in the same atomic change so zero drift accumulates.

## Commands

- Test: `cargo test --workspace --all-features`
- Lint: `cargo fmt --all -- --check && cargo clippy --workspace --all-targets --all-features -- -D warnings`
- Gates: `node scripts/run-gates.mjs`

Run relevant tests while working and both the Rust lint/test commands and the shared gate runner before every commit. CI or an installed pre-commit hook may repeat the exhaustive matrix.

## Governance loop (hard rules)

1. Run `node scripts/run-gates.mjs` and the Rust lint/test suite before every commit; install the optional pre-commit capability only with user authorization.
2. Commit verified changes promptly in small, atomic commits (and push verified milestones to `origin` when requested or appropriate) so in-progress work is never lost; never commit broken states or force-push.
3. Maintain backward compatibility from `v0.1.0` onward for persisted schemas, wire protocols, config/env keys, CLI flags, and versioned extension contracts via explicit versioned migrations or additive negotiation; keep internal code clean and single-track, updating all in-repository callers, tests, specs, and docs atomically whenever any identifier or contract changes.
4. Record a decision in [docs/decisions/](docs/decisions/) when a change chooses among meaningful alternatives whose rationale may be revisited; decisions are not a change log.
5. Risk-boundary changes start from an Approved spec in [docs/specs/](docs/specs/); routine changes are exempt.
6. A subtle, systemic, or costly escaped failure earns a postmortem in [docs/postmortems/](docs/postmortems/) linked to a permanent guardrail.
7. Implementation materially derived from an external source retains provenance at the closest stable repository location; follow [docs/development.md](docs/development.md#source-attribution).
8. The only upgrade channel for the seeded governance layer is re-running the repo-seed skill. Never hand-edit seeded files to "match upstream"; re-run the skill instead.

## Security rules

- Commit verified increments promptly so work is preserved, and push when authorized or requested; never force-push, commit failing states, or push unverified changes.
- Never modify files outside the requested task scope without asking.
- Never read `.env` files or other secrets.

## Documentation

Follow [docs/AGENTS.md](docs/AGENTS.md): one home per fact, tutorials vs references, hygiene checklist.

## Decisions

Durable architecture and process decisions use MADR in `docs/decisions/`. Status flows Proposed → Accepted → Superseded by NNNN. A superseded record is never rewritten into its opposite.

## Governance evolution

Use the `repo-governance` skill when complexity, delivery, ownership, security, release, or incident signals change. Read-only audits and dry-runs are autonomous. Ask before enabling a capability, installing a hook, changing policy/source-of-truth, or connecting an external system. Raise blocking recommendations before implementation and advisory recommendations in the handoff; do not repeat a declined recommendation until its assessment hash changes.

## Testing

Follow [docs/testing.md](docs/testing.md). Keep `src/` 100% pure production code (never place inline `#[cfg(test)]` modules inside `src/`; every crate sets `[lib] test = false` and houses modular suites under `tests/unit/` and `tests/integration/`). Name the regression risk, then choose the smallest test set at the lowest sufficiently real boundary; verify observable outcomes rather than implementation details.

## Skills

- [`.agents/skills/agent-native-surface`](.agents/skills/agent-native-surface/SKILL.md) — design laws and pre-commit checklist for prompts, tool schemas, tool outputs, and model-facing errors.
- [`.agents/skills/repo-review`](.agents/skills/repo-review/SKILL.md) — semantic review policy (instantiated per project) before merging.
- [`.agents/skills/repo-decisions`](.agents/skills/repo-decisions/SKILL.md) — how to write and update decision records.
- [`.agents/skills/repo-governance`](.agents/skills/repo-governance/SKILL.md) — progressive capability assessment, authorization, and upgrades.

## Enabled optional capabilities

- CI runs the gates on every push/PR: [.github/workflows/ci.yml](.github/workflows/ci.yml).
- Security vulnerabilities are reported per [SECURITY.md](SECURITY.md).
- Path-level review ownership is declared in [CODEOWNERS](CODEOWNERS).

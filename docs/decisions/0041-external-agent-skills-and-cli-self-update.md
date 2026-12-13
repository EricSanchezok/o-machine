# 0041 — External AI Coding-Agent Skills Distribution, CLI Self-Update, and Drift Detection

## Status

Accepted
Class: architecture

## Context and Problem Statement

O-Machine already exposes a rich operator console (`om`) and server daemon (`oms`) across model routing, extensions, MCP, Embodied devices, and diagnostics. Increasingly, users rely on external AI coding agents (Claude Code, Codex, Cursor, Antigravity, Gemini CLI) to install, deploy, pair, configure, and operate O-Machine on their behalf. Without structured operational skills, a one-prompt installation entry point, and version/drift awareness, external agents guess outdated CLI flags, miss pre-release install paths, accidentally leak credentials in argv, or keep operating against stale local skill files after `om` upgrades.

Meanwhile, O-Machine already uses `om skill` for **server-side cloud skills** (`SkillRegistry`) consumed by O-Machine's own Foreground and specialist Bots, and uses `.agents/skills/` strictly for repository-internal governance skills (`repo-review`, `repo-decisions`, `repo-governance`, `agent-native-surface`). We need a clean, zero-drift architecture for shipping external user-facing skills, self-updating `om`, and surfacing version drift without breaking `stdout` JSON contracts or inflating maintenance overhead.

## Decision Drivers

- Keep external user-facing agent skills strictly isolated from repository-internal governance skills (`.agents/skills/`) and from server-side Bot `SkillRegistry` (`om skill`).
- Prevent skill-to-CLI drift mechanically in CI rather than relying on manual memory during refactors.
- Preserve 100% pure `stdout` JSON on every `om ... --json` command while keeping update/skill-drift/server-skew notices visible to external agents.
- Support zero-toolchain single-binary distribution (no Node.js/npm required) alongside standard Claude Code plugin marketplace discovery.
- Ensure pre-1.0 alpha users (`v0.1.0-alpha.*`) automatically track pre-releases cleanly instead of stalling on stale GitHub `/releases/latest` pointers.

## Considered Options

1. **Compile-time embedded `skills/` in `om` (`om agent-skills` + `om update` + `stderr` `_notice` + Clap parser CI gate)** — store external skills under top-level `skills/` (`omachine-shared`, `omachine-setup`, `omachine-ops`), embed them into `om` via `include_str!`, export the same three directories via `.claude-plugin/{plugin,marketplace}.json` and `INSTALL_PROMPT.md`, add SHA-256-verified `om update` with 24h cached release checks and `<cli-dir>/agent-skills.stamp`, emit notices exclusively on `stderr`, expose `StatusSnapshot.version` from `oms`, and enforce zero-drift via `Cli::try_parse_from` unit tests and `scripts/release-version.mjs` lockstep checks.
2. **External npm / standalone skills repository** — publish skills in a separate repo or npm wrapper CLI decoupled from `apps/cli`.
3. **Reuse `om skill` and emit `_notice` inside `stdout` JSON** — overload `om skill` with a `--local` flag and inject `_notice` keys directly into command `stdout` JSON envelopes.

## Decision Outcome

Chosen option: **Option 1 — Compile-time embedded `skills/` in `om` with `om agent-skills`, `om update`, `stderr` `_notice`, and Clap parser CI gate**.

Key contracts shipped:
- **Namespace separation**: External coding-agent skills live in top-level `skills/omachine-{shared,setup,ops}/`, completely disjoint from `.agents/skills/` (repo governance) and `om skill` (remote `SkillRegistry`). Local skill lifecycle uses `om agent-skills {list, read, status, sync, remove}`; binary upgrades use `om update`.
- **Single source of truth & lockstep release**: `apps/cli/src/cli/agent_skills.rs` embeds every file under `skills/` at compile time (`BUNDLED_SKILLS`), `.claude-plugin/{plugin,marketplace}.json` exports the exact same three paths and is lockstep-checked/bumped by `scripts/release-version.mjs`, and `apps/cli/tests/unit/agent_skills_and_update.rs` verifies 1:1 disk/embedded parity, relative links, frontmatter, and `Cli::try_parse_from` parsing across every `om` command example in `skills/` and `INSTALL_PROMPT.md`.
- **Non-intrusive `stderr` drift detection**: `StatusSnapshot.version` exposes the connected `oms` version; `om` caches GitHub Releases checks for 24 hours in `<cli-dir>/update-check.json` and local skill sync versions in `<cli-dir>/agent-skills.stamp`. Drift notices (`update_available`, `skills_outdated`, `server_version_skew`) print exclusively to `stderr` (one-line text or `{"_notice": ...}` in `--json` mode; opt-out via `OMACHINE_NO_UPDATE_CHECK=1`), keeping `stdout` 100% pure for scripts and pipelines.
- **Pre-release channel alignment**: `om update` automatically tracks pre-releases when `CARGO_PKG_VERSION` carries a pre-release suffix (or `--prerelease` is passed), verifies downloaded `.tar.gz` archives fail-closed against `SHA256SUMS`, atomically replaces the executable, and re-syncs stamped local skills via the newly installed binary. `deploy/install.sh` adds matching `--prerelease` and `--sync-skills` flags.

## Pros and Cons of the Options

### Option 1: Compile-time embedded `skills/` + `om agent-skills` + `om update` + `stderr` `_notice`

- Good, because `om` stays a single zero-toolchain Rust binary whose embedded skills always match its exact CLI flags and release version.
- Good, because `Cli::try_parse_from` in `cargo test` fails fast whenever a CLI refactor breaks any documented command in `skills/` or `INSTALL_PROMPT.md`.
- Good, because `stderr` notices preserve 100% `stdout` JSON compatibility while remaining visible to coding agents.
- Bad, because adding a new file under `skills/` requires adding its `include_str!` entry in `BUNDLED_SKILLS` (caught immediately by the 1:1 disk-parity unit test).

### Option 2: External npm / standalone skills repository

- Good, because skills could iterate independently of Rust binary releases.
- Bad, because skills inevitably drift from `om` CLI flags without compile-time coupling and require users to maintain an extra Node.js toolchain or separate repo clone.

### Option 3: Reuse `om skill` and inject `_notice` into `stdout` JSON

- Good, because it avoids adding a new top-level subcommand.
- Bad, because conflating remote Bot `SkillRegistry` (`om skill`) with local workstation coding-agent skills creates high-risk ambiguity for both humans and LLMs, and mutating `stdout` JSON schemas breaks existing typed consumers and tests.

## Links

- Release pipeline & pre-release channel policy: [0029 — Multi-contributor release automation](0029-multi-contributor-release-and-supply-chain-pipeline.md)
- CLI client specification: [0007 — CLI client](../specs/0007-cli-client.md)
- Agent Skills open specification: [Agent Skills (`agentskills.io`)](https://agentskills.io/)
- Agent-first CLI reference designs: [Feishu `lark-cli`](https://github.com/larksuite/cli), [Google Workspace `gws`](https://github.com/googleworkspace/cli)

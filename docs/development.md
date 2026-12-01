# Development

English is the working language of this repository. This document covers contributor setup, daily workflow, and provenance discipline. Commands live in the root [AGENTS.md](../AGENTS.md); durable decision rationale lives in [docs/decisions/](../docs/decisions/).

## Prerequisites

- Git
- Node.js >= 18 (deterministic governance gates in `scripts/`)
- Rust >= 1.98 (`edition = "2024"`, `cargo fmt`, `cargo clippy`)
- PostgreSQL 16+ (optional; required only when running `crates/storage` `postgres` backend integration suites)

## Daily workflow

1. Work directly on a clean mainline or short-lived branch per [CONTRIBUTING.md](../CONTRIBUTING.md), keeping a single canonical implementation path with zero legacy compatibility shims.
2. Make a focused change; update any affected spec, durable decision, documentation, and behavior evidence in the same change.
3. Run the repository governance gates:
   ```sh
   node scripts/run-gates.mjs
   ```
4. Run the Rust formatting, lint, and test suites:
   ```sh
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets --all-features -- -D warnings
   cargo test --workspace --all-features
   ```
5. Commit verified progress promptly in small, atomic commits with a message that states the *why* (including a decision record reference when applicable) so work is never lost in uncommitted local state.

## Source attribution

When an implementation is materially derived from a paper, article, community post, benchmark, research report, or copied/adapted code, preserve that provenance at the closest stable repository location:

- For a local algorithm, formula, constant, workaround, or behavior, add a nearby `Source:` comment with a descriptive title, a stable URL or DOI, and what the implementation derived from it.
- For a cross-cutting design, link the implementation entry point to the owning decision record and list the external sources in that record's `## Links` section.
- For generated, vendored, copied, or adapted material, retain the source header or metadata and satisfy the applicable copyright, license, and NOTICE requirements; a citation does not replace license compliance.
- For mutable community pages, include the relevant version or section and an access date when it helps future readers recover the cited evidence.

Routine language idioms and standard-library usage do not need citations. A pull request, issue, prompt, or chat transcript may supplement repository provenance but is never its only home because it can become detached from the implementation.

Example:

```text
// Source: "Exponential Backoff and Jitter" — https://aws.amazon.com/blogs/architecture/exponential-backoff-and-jitter/
// Derived: full jitter prevents synchronized retries.
```

## Working tree

Seeded governance files (`AGENTS.md`, `CLAUDE.md`, `docs/`, `scripts/`, `.agents/skills/`, `.github/`, `CONTRIBUTING.md`, `LICENSE`, `SECURITY.md`, `CODE_OF_CONDUCT.md`, `CODEOWNERS`, `.editorconfig`, `.gitattributes`, `.repo-seed/`) are tracked by `.repo-seed/manifest.json`. Hand-edit them only with intent; the manifest records their hash and update mode preserves intentional edits.

## Editing docs

Follow [docs/AGENTS.md](AGENTS.md): one home per fact, tutorials vs references, hygiene checklist.

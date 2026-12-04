# Testing policy

Tests are executable evidence that a meaningful regression becomes visible before delivery. Optimize for risk-adjusted signal over the test's lifetime, not test count, line coverage, or assertion volume. Repository-wide entry commands live in the root [AGENTS.md](../AGENTS.md); this document owns test selection and topology.

## Test selection

Name the behavior or invariant at risk before writing a test. Choose the lowest boundary that can observe it with production-like composition: pure decisions belong in unit tests, module contracts and stateful boundaries in integration tests, and public entry points or cross-system flows in end-to-end tests. One behavior has one primary evidence home; add defense in depth only when a public contract, security boundary, migration, escaped incident, or similarly costly risk justifies the duplication.

| Risk shape | Primary evidence |
|---|---|
| Pure wire/event serialization, `<group>__<tool>` encoding, domain IDs, clocks, error codes, lock sorting, cut-point alignment, and `PriorityInbox` ordering | Focused unit and golden round-trip tests under `crates/<crate>/tests/unit/` |
| Persistence (`EventStore`, `BotStore`, `StateStore`, `BlobStore`, `Telemetry`), `run_turn` preemption, `BotPool` lifecycles, and 4-zone compaction | Integration tests under `crates/<crate>/tests/integration/` against real backends and deterministic harnesses |
| `Gateway` three-plane protocol, `Timeline::Channel` `Sync` isolation, cancellation, and full-duplex execution flows | Integration and end-to-end tests exercising the real gateway and kernel composition |
| Security boundaries, schema migrations, and escaped incidents | The lowest sufficient primary test plus narrowly justified defense in depth |

## Test topology

- **Strict separation of `src/` and `tests/` (zero inline `#[cfg(test)]` in `src/`)**:
  - Production source files under `crates/*/src/` and `apps/*/src/` must never contain inline `#[cfg(test)]` modules or `#[cfg(test)]` backdoor methods; every Rust crate sets `[lib] test = false` (and `[[bin]] test = false` when applicable) in its `Cargo.toml` and [scripts/verify-rust-hygiene.mjs](../scripts/verify-rust-hygiene.mjs) deterministically enforces MPL-2.0 headers and zero inline test attributes in `src/` on every `node scripts/run-gates.mjs` and CI run.
  - All tests for a crate live under `crates/<crate>/tests/` or `apps/<app>/tests/`, organized into modular multi-file targets:
    - `tests/unit/main.rs` — fast, isolated unit and golden contract submodules (`100–300` lines each, mirroring `src/` modules).
    - `tests/integration/main.rs` — multi-component, concurrent, or I/O-backed integration submodules (`100–300` lines each) with shared doubles/fixtures isolated under `tests/integration/harness/`.
  - Never pile unrelated domain scenarios or shared mock stores into one monolithic `tests/*.rs` file, and avoid scattering dozens of separate top-level `tests/*.rs` binaries unless process-level isolation requires separate executables (keeping link time minimal and domain filtering clean via `cargo test -p <crate> --test unit <domain>::` or `--test integration <domain>::`).
- **Current repository state**: `crates/proto` owns 1:1 mirrored unit and golden contract suites (`crates/proto/tests/unit/{id,identity,capability,event,wire}.rs`); `crates/kernel` owns modular unit suites (`crates/kernel/tests/unit/{align,cancel,clock,error,guard,hook,identity,inbox,lease,oracle,telemetry}.rs`) and concurrent runtime integration suites (`crates/kernel/tests/integration/{bot_lifecycle,capability,compaction,gateway,observability,turn_loop}.rs`); `crates/storage` owns unit suites (`crates/storage/tests/unit/{bundle,digest,sqlite_codec}.rs`) and backend-agnostic conformance suites (`crates/storage/tests/integration/conformance/{event_store,bot_store,state_store,blob_store,telemetry}.rs` driven by `in_memory.rs` and `sqlite_fs.rs`); `crates/oracle` owns offline unit suites (`crates/oracle/tests/unit/{catalog,error,media,sse}.rs`) and loopback HTTP/SSE mock-server integration suites (`crates/oracle/tests/integration/{openai_chat,openai_responses,anthropic,gemini,router}.rs`); `crates/gateway` owns unit suites (`crates/gateway/tests/unit/{codec,protocol,reconnect}.rs`) and real loopback TCP/HTTP/WS end-to-end integration suites (`crates/gateway/tests/integration/{data_plane,control_and_blobs,capability_plane,resilience,identity_and_pairing}.rs`); `extensions/mcp` (`om-ext-mcp`) owns unit, integration, and stdio E2E suites (`extensions/mcp/tests/{unit/main.rs,integration/main.rs,stdio_e2e.rs}`); `extensions/workspace` (`om-ext-workspace`) owns pure unit suites (`extensions/workspace/tests/unit/main.rs`) covering `cap-std` path confinement, `OutputSpool` CR/ANSI folding and disk spilling, child env sanitization, and Landlock/platform probing alongside real-subprocess and loopback `GatewayServer` integration suites (`extensions/workspace/tests/integration/main.rs`); `apps/server` (`o-machine-server`) owns modular unit suites (`apps/server/tests/unit/{config,layout,keystore_and_ui,logging_and_cli}.rs`) and end-to-end lifecycle integration suites (`apps/server/tests/integration/server_lifecycle.rs`), alongside deterministic governance gates in `scripts/` (`node scripts/run-gates.mjs`). Do not create empty test directories for unimplemented crates before their owning crate lands.
- **Target repository conventions** (adopted bottom-up as each zone in [docs/architecture.md](architecture.md) lands):
  - `crates/*`: Modular unit suites in `crates/<crate>/tests/unit/` and stateful/backend integration suites in `crates/<crate>/tests/integration/` (with `[lib] test = false` enforced in `Cargo.toml`).
  - `extensions/*`: Focused unit and integration suites under `extensions/<ext>/tests/` against `kernel` traits and deterministic harnesses.
  - `apps/*`: End-to-end tests exercising real shipped entry points (`apps/server`, `apps/cli`, `apps/node`, and client surfaces) in each target ecosystem's native test runner.
  - Fixtures stay beside the test suite that owns them and move to shared `harness/` helpers only when multiple suites depend on the exact same fixture.

Keep every crate's `src/` tree free of test scaffolding and organize all crate tests cleanly under `tests/unit/` and `tests/integration/`. Keep a fixture beside the test that owns it and promote it to shared infrastructure only when multiple contracts genuinely share it.

## Evidence rules

- Assert observable outcomes: return values, errors, persisted state, files, process exit status, rendered output, or externally visible side effects. Internal call counts and private ordering are evidence only when they are themselves a contract.
- Test the real entry path where packaging, process setup, configuration, or wiring can fail. A hand-wired harness cannot prove the shipped entry point works.
- Mock only expensive or non-deterministic boundaries such as external LLM HTTP endpoints, clocks, or remote network peers; keep owned PostgreSQL schemas, queries, and kernel composition downstream of that boundary real.
- Select representative equivalence classes, boundaries, invalid inputs, state transitions, and recovery points instead of enumerating incidental examples.
- A regression test fails for the escaped behavior before the fix and passes afterward. It proves the cause, not merely that some nearby output changed.
- When a change should preserve a file or state, assert it remains byte-identical or semantically identical as the contract requires.

## Maintenance budget

- Coverage reports locate unobserved code; they are not a target and do not establish test quality.
- Remove or merge tests when their behavior disappears, another test becomes the primary evidence, or they constrain implementation without protecting a contract.
- A flaky test is a broken signal. Fix its uncontrolled boundary or quarantine it with an owner and repair condition; never normalize blind retries.
- Keep the fast path focused enough for local use. Expensive techniques such as fuzzing, mutation, load testing, and large environment matrices require a repository risk that pays for their continuing cost.

## When a test is required

Every behavior change adds or updates the smallest test set that proves its affected contract. Every bug fix carries a regression test unless the failure is already deterministically reproduced by an existing test; document that existing evidence when no new test is needed. Documentation-only and mechanical changes use the relevant semantic review and gates rather than manufacturing behavior tests.

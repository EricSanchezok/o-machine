# Testing policy

Tests are executable evidence that a meaningful regression becomes visible before delivery. Optimize for risk-adjusted signal over the test's lifetime, not test count, line coverage, or assertion volume. Repository-wide entry commands live in the root [AGENTS.md](../AGENTS.md); this document owns test selection and topology.

## Test selection

Name the behavior or invariant at risk before writing a test. Choose the lowest boundary that can observe it with production-like composition: pure decisions belong in unit tests, module contracts and stateful boundaries in integration tests, and public entry points or cross-system flows in end-to-end tests. One behavior has one primary evidence home; add defense in depth only when a public contract, security boundary, migration, escaped incident, or similarly costly risk justifies the duplication.

| Risk shape | Primary evidence |
|---|---|
| Pure wire/event serialization, `<group>__<tool>` encoding, domain IDs, clocks, error codes, lock sorting, cut-point alignment, and `PriorityInbox` ordering | Focused unit and golden round-trip tests under `crates/<crate>/tests/unit/` |
| Persistence (`EventStore`, `BotStore`, `StateStore`, `BlobStore`, `Telemetry`), `run_turn` preemption, `BotPool` lifecycles, and 4-zone compaction | Integration tests under `crates/<crate>/tests/integration/` against real backends and deterministic harnesses |
| `Gateway` three-plane protocol, non-exclusive `WS /v1/signal`, `Timeline::Channel` `Sync` isolation, cancellation, and full-duplex execution flows | Integration and end-to-end tests exercising the real gateway and kernel composition |
| Security boundaries, schema migrations, and escaped incidents | The lowest sufficient primary test plus narrowly justified defense in depth |

## Test topology

- **Strict separation of `src/` and `tests/` (zero inline `#[cfg(test)]` in `src/`)**:
  - Production source files under `crates/*/src/`, `extensions/*/src/`, and `apps/*/src/` must never contain inline `#[cfg(test)]` modules or `#[cfg(test)]` backdoor methods; every Rust crate sets `[lib] test = false` (and `[[bin]] test = false` when applicable) in its `Cargo.toml` and [scripts/verify-rust-hygiene.mjs](../scripts/verify-rust-hygiene.mjs) deterministically enforces MPL-2.0 headers and zero inline test attributes in `src/` on every `node scripts/run-gates.mjs` and CI run.
  - All tests for a package live under `{crates,extensions,apps}/<pkg>/tests/`, organized into modular multi-file targets:
    - `tests/unit/main.rs` — fast, isolated unit and golden contract submodules (`100–300` lines each, mirroring `src/` modules).
    - `tests/integration/main.rs` — multi-component, concurrent, or I/O-backed integration submodules (`100–300` lines each) with shared doubles/fixtures isolated under `tests/integration/harness/`.
  - Never pile unrelated domain scenarios or shared mock stores into one monolithic `tests/*.rs` file, and avoid scattering dozens of separate top-level `tests/*.rs` binaries unless process-level isolation requires separate executables (keeping link time minimal, CI `cargo-nextest` binary parallelism high, and domain filtering clean via `cargo test -p <crate> --test unit <domain>::` or `--test integration <domain>::`).
- **Current repository state**: Every implemented workspace package (`crates/{proto,kernel,storage,oracle,gateway,host,sdk}`, `extensions/{browser,embodied,mcp,memory,realtime,scheduler,todo,workspace}`, `apps/{server,cli}`) follows the `tests/unit/main.rs` + `tests/integration/main.rs` layout with `[lib] test = false`: `proto` and `host` own pure unit/golden suites; `kernel` owns unit suites plus concurrent runtime integration suites (`bot_lifecycle`, `capability`, `compaction`, `extension_primitives`, `gateway`, `inference_guardrails`, `observability`, `passive_tape_and_auth`, `semantic_errors`, `skills`, `turn_loop`); `storage` owns `digest`/`sqlite_codec` unit suites plus five-store backend-agnostic conformance (`in_memory`, `sqlite_fs`) and `fs_secret` vault integration suites; `oracle` owns offline unit suites plus loopback HTTP/SSE protocol, router, and `probe` integration suites; `gateway` owns unit suites plus loopback HTTP/WS `data_plane`, `control_and_blobs`, `signal_plane`, `extension_plane`, `resilience`, and `identity_and_pairing` integration suites; `sdk` owns unit plus `extension_client` integration suites; `extensions/browser` owns unit suites (`cli`, `security`, `session`, `vault`) plus loopback `GatewayServer` and opt-in live `PinchTab` integration suites (`e2e_mock`, `e2e_pinchtab`); `extensions/mcp` owns unit, integration, and `stdio_e2e` suites; `extensions/memory` owns unit suites (`bank_and_config`, `sqlite_backend`, `acl_resolver`, `recall_engine`, `model_hub`, `backfill`, `warm_observer`, `dreamer`, `cli_ui`) plus live loopback `GatewayServer` integration suites (`main`, `warm_path`, `cold_path`, and opt-in real local CPU ONNX smoke); `extensions/realtime` owns unit suites (`config_and_manifest`, `session_and_grants`, `floor_control`, `revocation_and_reconcile`, `cli_ui`) plus live loopback `GatewayServer` (`TokenRevoked`, 18 RPCs, 4 signals) and opt-in real Docker `livekit-server` (`live_livekit`) integration suites; `extensions/scheduler` owns unit suites (`cli_ui`, `contract_and_config`, `sqlite_store`, `time_and_cron`) plus live loopback `GatewayServer` integration suites; `extensions/todo` owns unit suites (`cli_ui`, `contract_and_config`, `render`, `service`, `sqlite_store`) plus live loopback `GatewayServer` integration suites (zero-syscall token enforcement, zero Foreground exposure, mid-turn compaction `<todo_list>` re-projection, `Paused`/completion/`Closed` lifecycle, `last_archive` fallback, bidirectional Control Plane writes with CAS & batch queries, and typed `todo.list.{changed,archived}` signals); `extensions/workspace` owns unit plus real-subprocess/loopback integration suites; `apps/server` owns unit suites plus `server_lifecycle`, `extension_host`, and `oracle_host` integration suites; and `apps/cli` owns unit suites plus `cli_end_to_end` and `ext_cli` integration suites, alongside deterministic governance gates in `scripts/` (`node scripts/run-gates.mjs`). Do not create empty test directories for unimplemented crates before their owning crate lands.
- **Target repository conventions** (adopted bottom-up as each zone in [docs/architecture.md](architecture.md) lands):
  - `crates/*`: Modular unit suites in `crates/<crate>/tests/unit/` and stateful/backend integration suites in `crates/<crate>/tests/integration/` (with `[lib] test = false` enforced in `Cargo.toml`).
  - `extensions/*`: Focused unit suites and real-subprocess / loopback `GatewayServer` integration suites under `extensions/<ext>/tests/` exercising the zero-`kernel` `crates/sdk` contract.
  - `apps/*`: End-to-end tests exercising real shipped entry points (`apps/server`, `apps/cli`, `apps/node`, and client surfaces) in each target ecosystem's native test runner.
  - `evals/`: Manual, opt-in live-LLM end-to-end verification and visual telemetry suite ([evals/README.md](../evals/README.md)) decoupled from `Cargo.toml` and PR CI. Drives real compiled `oms` + `om` binaries over `POST /v1/control`, `WS /v1/data`, and `WS /v1/signal` using [evals/default.toml](../evals/default.toml), separating binary hard kernel invariants from stress-load latency/token/KV-cache telemetry and emitting immutable run snapshots, diagnostic PNG charts, and an interactive HTML dashboard.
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

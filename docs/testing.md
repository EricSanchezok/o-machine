# Testing policy

Tests are executable evidence that a meaningful regression becomes visible before delivery. Optimize for risk-adjusted signal over the test's lifetime, not test count, line coverage, or assertion volume. Repository-wide entry commands live in the root [AGENTS.md](../AGENTS.md); this document owns test selection and topology.

## Test selection

Name the behavior or invariant at risk before writing a test. Choose the lowest boundary that can observe it with production-like composition: pure decisions belong in unit tests, module contracts and stateful boundaries in integration tests, and public entry points or cross-system flows in end-to-end tests. One behavior has one primary evidence home; add defense in depth only when a public contract, security boundary, migration, escaped incident, or similarly costly risk justifies the duplication.

| Risk shape | Primary evidence |
|---|---|
| Pure wire/event serialization, lock sorting, and state transitions | Focused unit and golden round-trip tests colocated with the owning Rust module |
| Persistence (`EventStore`, `StateStore`, `BlobStore`, `Telemetry`), SSE streaming, and `WorkerPool` leases | Integration tests against real PostgreSQL instances and deterministic SSE/capability harnesses |
| `Gateway` three-plane protocol, cancellation, and full-duplex execution flows | End-to-end tests exercising the real gateway and kernel composition |
| Security boundaries, schema migrations, and escaped incidents | The lowest sufficient primary test plus narrowly justified defense in depth |

## Test topology

- **Current repository state**: `crates/proto` owns ID invariant unit tests (`crates/proto/src/id.rs`) and modular golden contract suites (`crates/proto/tests/integration/{id,event,wire}.rs`); `crates/kernel` owns colocated subdomain unit tests and modular concurrency/preemption/lease/observability integration suites (`crates/kernel/tests/integration/`), alongside deterministic governance gates in `scripts/` (`node scripts/run-gates.mjs`). Do not create empty test directories for unimplemented crates before their owning crate lands.
- **Modular `tests/integration/` layout rule (no monolithic test files)**:
  - Every Rust crate with integration tests uses a single binary root `crates/<crate>/tests/integration/main.rs` split into domain-focused submodules (`100–300` lines each, mirroring the crate's subdomains) with shared doubles/fixtures isolated under `crates/<crate>/tests/integration/harness/`.
  - Never pile unrelated domain scenarios or shared mock stores into one monolithic `tests/*.rs` file, and avoid scattering multiple top-level `tests/*.rs` binaries unless process-level isolation requires separate executables (keeping link time minimal and domain filtering clean via `cargo test -p <crate> <domain>::`).
- **Target repository conventions** (adopted bottom-up as each zone in [docs/architecture.md](architecture.md) lands):
  - `crates/*`: Colocated unit tests (`#[cfg(test)] mod tests`) inside `src/` own pure domain invariants, serde wire stability, and deterministic lock-ordering logic; crate-level `tests/integration/` suites own public contract golden suites (`crates/proto/tests/integration/`), concurrent microkernel flow & observability suites (`crates/kernel/tests/integration/`), real database/storage persistence suites (`crates/storage/tests/integration/`), and SSE cancellation accounting (`crates/oracle/tests/integration/`).
  - `extensions/*`: Focused integration tests per extension against `kernel` traits and deterministic harnesses.
  - `apps/*`: End-to-end tests exercising real shipped entry points (`apps/server`, `apps/cli`, `apps/node`, and client surfaces) in each target ecosystem's native test runner.
  - Fixtures stay beside the test suite that owns them and move to shared test helpers only when multiple suites depend on the exact same fixture.

Follow the ecosystem's discoverable convention rather than forcing a universal tree. Colocated unit tests are valid where idiomatic; cross-module and system tests belong in clearly named repository-level roots. Keep a fixture beside the test that owns it and promote it to shared infrastructure only when multiple contracts genuinely share it.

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

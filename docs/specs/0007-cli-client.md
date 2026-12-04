# Shared host primitives, typed Control Plane SDK, and cross-platform CLI (`crates/host`, `crates/gateway`, `apps/cli`)

Artifact-Version: 1
Status: Implemented

## Intent

Ship O-Machine's first official cross-platform terminal client (`apps/cli`, package `o-machine-cli`, binary **`o-machine`**) under a clean Unix primary/daemon split (`o-machine` <-> `o-machine-server`), while consolidating shared host executable primitives into a zero-core-dependency leaf crate (`crates/host`) and promoting strongly typed Control Plane RPC methods onto `OMachineClient` in `crates/gateway`.

Non-goals: alternate-screen TUI frameworks (native terminal scrollback and mouse text selection must be preserved), remote Capability Plane device-node daemons (`apps/node`), or local SQLite storage backends (`crates/storage`).

## Contract

1. **Zero-core-dependency leaf host crate (`crates/host`)**:
   - Exposes crash-safe atomic filesystem writes (`ensure_secure_dir`, `write_bytes_atomic`, `write_secret_0600_atomic`, `write_json_atomic`, `verify_secret_file_permissions`, `normalize_lexical`), pure environment descriptors and graphics detection (`EnvVarSpec`, `EnvVarStatus`, `EnvSource`, `TerminalGraphics`, `env_status_snapshot_from`, `detect_terminal_graphics_from`, `resolve_home_subdir_from` with zero direct `std::env` calls), unified O-Machine terminal styling and rounded UTF-8 tables (`ColorMode`, `render_header`, `render_kv_table`, `render_table`, `render_env_table`, badges), and adaptive 1:1 inline PNG / half-block QR rendering (`render_adaptive_terminal_qr`, `render_terminal_qr`, `render_pairing_qr_block`).
   - Eliminates cross-app duplication across `apps/server`, `apps/cli`, and future `apps/node` without adding any dependency from core engine crates (`proto`, `kernel`, `storage`, `oracle`, `gateway`).
2. **Typed Control Plane SDK (`crates/kernel`, `crates/gateway`)**:
   - `crates/kernel/src/gateway/auth.rs` defines canonical `TokenSummary` (`{ id, persisted, policy }`, symmetrical with `BotSummary` and `PairingTicketSummary`) returned by `TokenStore::list_summaries`.
   - `crates/gateway/src/client/control.rs` adds typed Control Plane response structs (`StatusSnapshot`, `CapabilitySnapshot`, `BlobSweepReport`) and typed `OMachineClient` methods covering `status`, `config.{get,patch}`, `slot.{list,put,delete}`, `model.list`, `capability.list`, `bot.{roster,get,query,stop,close}`, `event.list`, `token.{list,revoke}`, `usage.{summary,list}`, and `blob.sweep`, strictly gated under `gateway` `features = ["client"]`.
3. **Cross-platform CLI (`apps/cli` / `o-machine`)**:
   - **1:1 Home Directory & Env Isolation**: `o-machine` defaults to `~/.o-machine/` (`--cli-dir` / `OMACHINE_CLI_DIR`, strictly disjoint from `o-machine-server`'s `~/.o-machine-server/` / `OMACHINE_DATA_DIR`), partitioning non-secret `machines.toml` (`MachineStore`, `MachinesConfig`, `MachineProfile`, `#[serde(deny_unknown_fields)]`) from per-machine `0600 tokens/<name>.token` (`StoredToken`, `ZeroizeOnDrop`, fail-fast on `mode & 0o077 != 0`) and `0600 history.txt`. Supports stateless ad-hoc overrides via `--endpoint` + `--token` (`OMACHINE_ENDPOINT` + `OMACHINE_TOKEN`) and keeps `apps/cli/src/env.rs` as its sole `std::env` owner.
   - **Full-Duplex Streaming REPL (`o-machine chat`)**: Built on `ResilientDataConnection` + `rustyline 19` (`ExternalPrinter` + persistent `0600` file history) preserving native scrollback and CJK editing. Pure `StreamRenderer` renders dimmed `│ ` live reasoning/monologue and compact tool badges (`⚙` / `✓` / `✕`, suppressing noisy raw `send` wrapper calls) distinctly from authoritative explicit `send(...)` replies (`◆ O-Machine`), deduplicates own `Ack` user echoes, supports `/urgent`, `/attach <path> [caption]`, `/bots`, `/status`, `/usage`, `/think [on|off]`, `/cancel`, `/help`, `/exit`, turn-scoped `Ctrl+C` cancellation, and clean non-TTY stdin fallback.
   - **Scriptable One-Shot Queries (`o-machine ask`)**: Accepts positional prompt, piped `stdin`, and repeatable zero-Base64 `--attach <file>`, routes optional `--show-thinking` to `stderr`, and prints clean reply text (or `--json` `AskOutcome`) to `stdout`.
   - **Verb-Symmetrical Operator Console**: `status`, `pair { join | create | list | revoke }`, `machine { list | use | remove }` (alias `machines`), `bot { list | inspect | stop | close }`, `slot { list | set | delete }`, `model list`, `config { show | patch | env }`, `identity { show | update }`, `token { list | revoke }`, `usage`, `events` (expanding shorthand `channel` -> `channel:<source_id>`), and `blob { head | download | sweep }`, all supporting `--json` and `NO_COLOR`/pipe degradation, with zero global/local clap flag collisions (`--endpoint` vs `--advertise-endpoint`, verified via `Cli::command().debug_assert()`).

## Plan

1. Extract `crates/host` and refactor `apps/server` to consume it, align its default home to `~/.o-machine-server/`, and narrow its runtime `gateway` dependency to `features = ["server"]`.
2. Add `TokenSummary` in `crates/kernel` and typed Control Plane methods on `OMachineClient` in `crates/gateway/src/client/control.rs`.
3. Implement `apps/cli` (`o-machine`) in a strictly acyclic 5-layer module DAG depending only on `host`, `proto`, `kernel`, and `gateway[client]`.
4. Verify unit suites, closed-loop `ServerDaemon` <-> `o-machine` integration suite, feature-permutation clippy, and all repository governance gates, then synchronize specs and docs.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo clippy -p gateway --all-targets --no-default-features -- -D warnings`
- `cargo clippy -p gateway --all-targets --no-default-features --features server -- -D warnings`
- `cargo clippy -p gateway --all-targets --no-default-features --features client -- -D warnings`
- `cargo test --workspace --all-features`
- `node scripts/run-gates.mjs`
- `cargo build --bin o-machine-server --bin o-machine`

## Evidence

- Shared host executable primitives (`crates/host`): [crates/host/Cargo.toml](../../crates/host/Cargo.toml), [crates/host/src/lib.rs](../../crates/host/src/lib.rs), [crates/host/src/error.rs](../../crates/host/src/error.rs), [crates/host/src/fs.rs](../../crates/host/src/fs.rs), [crates/host/src/env.rs](../../crates/host/src/env.rs), [crates/host/src/theme.rs](../../crates/host/src/theme.rs), [crates/host/src/qr.rs](../../crates/host/src/qr.rs), [crates/host/tests/unit/main.rs](../../crates/host/tests/unit/main.rs), [crates/host/tests/unit/fs.rs](../../crates/host/tests/unit/fs.rs), [crates/host/tests/unit/env_and_ui.rs](../../crates/host/tests/unit/env_and_ui.rs)
- Typed `TokenSummary` & `OMachineClient` Control Plane SDK: [crates/kernel/src/gateway/auth.rs](../../crates/kernel/src/gateway/auth.rs), [crates/kernel/src/gateway/control.rs](../../crates/kernel/src/gateway/control.rs), [crates/gateway/src/client/control.rs](../../crates/gateway/src/client/control.rs), [crates/gateway/tests/integration/control_and_blobs.rs](../../crates/gateway/tests/integration/control_and_blobs.rs)
- Terminal client (`apps/cli` / `o-machine`): [apps/cli/Cargo.toml](../../apps/cli/Cargo.toml), [apps/cli/src/lib.rs](../../apps/cli/src/lib.rs), [apps/cli/src/main.rs](../../apps/cli/src/main.rs), [apps/cli/src/error.rs](../../apps/cli/src/error.rs), [apps/cli/src/env.rs](../../apps/cli/src/env.rs), [apps/cli/src/layout.rs](../../apps/cli/src/layout.rs), [apps/cli/src/store.rs](../../apps/cli/src/store.rs), [apps/cli/src/target.rs](../../apps/cli/src/target.rs), [apps/cli/src/cli/mod.rs](../../apps/cli/src/cli/mod.rs), [apps/cli/src/cli/attach.rs](../../apps/cli/src/cli/attach.rs), [apps/cli/src/cli/ui.rs](../../apps/cli/src/cli/ui.rs), [apps/cli/src/cli/chat/mod.rs](../../apps/cli/src/cli/chat/mod.rs), [apps/cli/src/cli/chat/stream.rs](../../apps/cli/src/cli/chat/stream.rs), [apps/cli/src/cli/chat/commands.rs](../../apps/cli/src/cli/chat/commands.rs), [apps/cli/src/cli/ask.rs](../../apps/cli/src/cli/ask.rs), [apps/cli/src/cli/pair.rs](../../apps/cli/src/cli/pair.rs), [apps/cli/src/cli/machine.rs](../../apps/cli/src/cli/machine.rs), [apps/cli/src/cli/status.rs](../../apps/cli/src/cli/status.rs), [apps/cli/src/cli/bot.rs](../../apps/cli/src/cli/bot.rs), [apps/cli/src/cli/slot.rs](../../apps/cli/src/cli/slot.rs), [apps/cli/src/cli/model.rs](../../apps/cli/src/cli/model.rs), [apps/cli/src/cli/config.rs](../../apps/cli/src/cli/config.rs), [apps/cli/src/cli/identity.rs](../../apps/cli/src/cli/identity.rs), [apps/cli/src/cli/token.rs](../../apps/cli/src/cli/token.rs), [apps/cli/src/cli/usage.rs](../../apps/cli/src/cli/usage.rs), [apps/cli/src/cli/events.rs](../../apps/cli/src/cli/events.rs), [apps/cli/src/cli/blob.rs](../../apps/cli/src/cli/blob.rs)
- CLI unit & closed-loop live server integration suites: [apps/cli/tests/unit/main.rs](../../apps/cli/tests/unit/main.rs), [apps/cli/tests/unit/layout_and_store.rs](../../apps/cli/tests/unit/layout_and_store.rs), [apps/cli/tests/unit/env_and_cli.rs](../../apps/cli/tests/unit/env_and_cli.rs), [apps/cli/tests/unit/stream_and_commands.rs](../../apps/cli/tests/unit/stream_and_commands.rs), [apps/cli/tests/integration/main.rs](../../apps/cli/tests/integration/main.rs), [apps/cli/tests/integration/cli_end_to_end.rs](../../apps/cli/tests/integration/cli_end_to_end.rs)

# Homie (`apps/homie`)

**Homie** is O-Machine's first-party cross-platform desktop companion app — a pure, zero-kernel client surface paired directly against `oms` via `crates/sdk` (see [ADR 0029](../../docs/decisions/0029-homie-desktop-companion-architecture.md) and [Spec 0029](../../docs/specs/0029-homie-desktop-companion-scaffold.md)).

## Architecture

`apps/homie` is a self-contained three-layer nested workspace with zero modifications to `crates/*`, `apps/cli`, or root `Cargo.toml`:

- **`core/` (`o-machine-homie-core`)** — Pure Rust domain core with zero GUI/Tauri dependencies: canonical `OMACHINE_HOMIE_*` env registry, `~/.o-machine-homie/` layout, symmetrical 8-domain `ts-rs 12` DTO contracts (`src/contract/`), durable `0600` credential & preference store (`src/store/`), full async `HomieRuntime` over `crates/sdk` (`src/runtime/` — Data/Signal planes, blobs, Bots, universal extension RPC/signals, optional `oms-ext-workspace` sidecar supervisor, pure `reduce_avatar_intent` reducer), and modular unit + real in-process `GatewayServer` integration tests (`tests/{unit,integration}/`).
- **`desktop/` (`o-machine-homie-desktop`)** — Thin Tauri `2.13` host shell (custom folder replacing `src-tauri/`): native macOS/Windows vibrancy (`window-vibrancy 0.8`), 8 official Tauri v2 plugins, native tray, global wake shortcut (`src/shortcuts.rs`), single `HomieEvent` broadcast bridge (`src/app.rs`), strict two-window (`pet` + `panel`) wiring, and symmetrical 8-domain `src/commands/`.
- **`web/`** — Single-entry (`index.html`) Vite + React 19 + TypeScript + Tailwind CSS v4 SPA managed with `pnpm` and `@biomejs/biome` v2:
  - `src/design/` — Sole visual authority (`tokens.css` semantic variables + `@base-ui/react` / `cva` / `motion` / `cmdk` / `sonner` primitives).
  - `src/bridge/` — Sole IPC boundary (`generated/` exported from `core` via `ts-rs 12` + typed `client.ts` + `zustand` store).
  - `src/avatar/` — Isolated 3D `BoopFace` visual sandbox (`boopface` Web Component + 188-skin picker) consuming `AvatarIntent` only.
  - `src/surfaces/{pet,panel}/` — Strictly two desktop window shells, dynamically code-split in `src/main.tsx`.
  - `src/features/{chat,bots,extensions,machine,settings}/` — Self-contained horizontal domain modules (`chat` wired with Vercel `streamdown`).
- **`scripts/verify-ui.mjs`** — Zero-dependency deterministic anti-drift UI gate blocking hardcoded colors, raw Tailwind palette utilities, arbitrary font escape hatches, extra HTML entry files, and unauthorized `@tauri-apps/*` imports.

## Commands

Run from repository root:

```sh
# Rust core + desktop lint & core tests (including ts-rs contract parity)
cargo fmt --manifest-path apps/homie/Cargo.toml --all -- --check
cargo clippy --manifest-path apps/homie/Cargo.toml --workspace --all-targets -- -D warnings
cargo test --manifest-path apps/homie/Cargo.toml -p o-machine-homie-core

# Regenerate TypeScript contract bindings after changing apps/homie/core/src/contract/
OMACHINE_HOMIE_UPDATE_BINDINGS=1 cargo test --manifest-path apps/homie/Cargo.toml -p o-machine-homie-core --test unit ts_bindings_parity

# Frontend lint, anti-drift UI gate, typecheck, and build
pnpm --dir apps/homie/web install
pnpm --dir apps/homie/web check

# Preview either window in a browser (?window=pet or ?window=panel)
pnpm --dir apps/homie/web dev

# Launch native Tauri v2 desktop app (macOS / Windows / Linux)
pnpm --dir apps/homie/web tauri:dev
```

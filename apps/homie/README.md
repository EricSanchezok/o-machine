# Homie (`apps/homie`)

**Homie** is O-Machine's first-party cross-platform desktop companion app — a pure, zero-kernel client surface paired directly against `oms` via `crates/sdk` (see [ADR 0029](../../docs/decisions/0029-homie-desktop-companion-architecture.md) and [Spec 0029](../../docs/specs/0029-homie-desktop-companion-scaffold.md)).

Homie follows a **Pet-First (95% Pet / 5% Panel)** interaction model: everyday quick chat, Drop-to-Ask file queries, live streaming speech bubbles, tactile pickup dragging with pre-release magnetic edge preview, and `Alt+Space` inline summon stay directly on Box 1 (`pet`), while Box 2 (`panel`) remains quietly tucked away until explicitly opened for configuration, extensions, Bot management, or full history review.

## Architecture

`apps/homie` is a self-contained three-layer nested workspace with zero modifications to `crates/*`, `apps/cli`, or root `Cargo.toml`:

- **`core/` (`o-machine-homie-core`)** — Pure Rust domain core with zero GUI/Tauri dependencies and zero implicit `std::env` reads:
  - Canonical 3-variable `OMACHINE_HOMIE_*` env registry (`OMACHINE_HOMIE_DIR`, `OMACHINE_HOMIE_WORKSPACE_BIN`, `OMACHINE_HOMIE_LOG_LEVEL`) and `~/.o-machine-homie/` partitioned layout (`src/{env,layout}.rs`).
  - Symmetrical 8-domain `ts-rs 12` DTO contracts (`src/contract/` — 38 `homie_*` IPC commands, 11 `homie://<domain>/<fact>` events, `HomiePreferences` with `panelSkin`/`avatarSkin`, `PetDragFeedback`, `PanelWindowState`, multi-line `PetBubble`).
  - Durable `0600` credential & atomic TOML preference store (`src/store/`).
  - Domain-split async `HomieRuntime` over `crates/sdk` (`src/runtime/{mod,machine,chat,bot,extension,workspace,avatar,settings,reducer,session}.rs` — Data/Signal planes, blobs, Bots, universal extension RPC/signals, optional `oms-ext-workspace` sidecar supervisor, pure `reduce_avatar_intent` reducer), backed by modular unit and real in-process `GatewayServer` integration tests (`tests/{unit,integration}/`).
- **`desktop/` (`o-machine-homie-desktop`)** — Thin Tauri `2.13` host shell (custom folder replacing `src-tauri/`):
  - Native macOS/Windows vibrancy (`window-vibrancy 0.8`), native macOS Overlay traffic lights & live visibility sync on `panel`, 8 official Tauri v2 plugins, managed `HomieAppState` (`DesktopDragState` + `panel_open`, zero module-level statics), native tray (`tray.rs`), native pet context menu (`menu.rs`), 120Hz OS-cursor window dragging with live tilt & 32pt magnetic edge preview (`drag.rs`), 20Hz global gaze & edge-dock peek (`gaze.rs`), global `Alt+Space` Pet mini-composer summon (`shortcuts.rs`), Pet-First two-window lifecycle & fixed `312×424` zero-jump Pet stage (`windows.rs`), and 38 symmetrical 8-domain `src/commands/`.
- **`web/`** — Single-entry (`index.html`) Vite 8 + React 19 + TypeScript + Tailwind CSS v4 SPA managed with `pnpm` and `@biomejs/biome` v2:
  - `src/design/` — Sole visual authority (`tokens.css` two-tier tactile material tokens + `ivory`/`glass` panel skins + `pointer.ts` shared primary/chorded pointer session primitive + `@phosphor-icons/react` icons + `@base-ui/react` / `cva` / `motion` / `cmdk` / `sonner` / tactile `Slider` primitives).
  - `src/bridge/` — Sole IPC boundary (`generated/` exported from `core` via `ts-rs 12` + typed `client.ts` + `zustand` store with structural `AvatarIntent` stabilization + `windowDrag.ts`).
  - `src/avatar/boopface/` — Isolated 3D `BoopFace` visual sandbox (`boopface@0.9.2` split into `BoopFaceAvatar` with 60fps lifted tilt & magnetic edge ribbon, `useBoopFaceBridge`, 0-rerender `useBoopFaceGaze`, `useBoopFaceStateMachine`, and lazy-loaded 188-skin `AvatarSkinPicker`) consuming `AvatarIntent` only.
  - `src/surfaces/{pet,panel}/` — Strictly two desktop window shells (`pet` includes sculpted full-lifecycle `PetBubble` + zero-dep `petMarkdown`, standalone arc-floating droplet `PetActionBar`, and sculpted `PetMiniComposer`; `panel` includes macOS Overlay traffic-light clearance, luminous controls, and deliberately flat editorial chat stream) with strict dual-window bundle isolation (`pet` never bundles `cmdk`/`sonner`/`streamdown`/`@base-ui`; `panel`'s initial load never bundles `boopface`).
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

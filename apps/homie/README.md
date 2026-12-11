# Homie (`apps/homie`)

**Homie** is O-Machine's first-party cross-platform desktop companion app — a pure, zero-kernel client surface paired directly against `oms` via `crates/sdk` (see [ADR 0029](../../docs/decisions/0029-homie-desktop-companion-architecture.md) and [Spec 0029](../../docs/specs/0029-homie-desktop-companion-scaffold.md)).

Homie follows a **Pet-First (95% Pet / 5% Panel)** interaction model: everyday quick chat, Drop-to-Ask file queries, live streaming speech bubbles, tactile pickup dragging with pre-release magnetic edge preview, and `Alt+Space` inline summon stay directly on Box 1 (`pet`), while Box 2 (`panel`) remains quietly tucked away until explicitly opened for configuration, extensions, Bot management, or full history review.

## Architecture

`apps/homie` is a self-contained three-layer nested workspace with zero modifications to `crates/*`, `apps/cli`, or root `Cargo.toml`:

- **`core/` (`o-machine-homie-core`)** — Pure Rust domain core with zero GUI/Tauri dependencies and zero implicit `std::env` reads:
  - Canonical 3-variable `OMACHINE_HOMIE_*` env registry (`OMACHINE_HOMIE_DIR`, `OMACHINE_HOMIE_WORKSPACE_BIN`, `OMACHINE_HOMIE_LOG_LEVEL`) and `~/.o-machine-homie/` partitioned layout (`src/{env,layout}.rs`).
  - Symmetrical 10-domain `ts-rs 12` DTO contracts (`src/contract/` — 52 `homie_*` IPC commands including local machine nickname persistence `homie_machine_rename`, 11 `homie://<domain>/<fact>` events, `HomiePreferences` with `panelSkin`/`avatarSkin`/`avatarSize` default `108px`, `PetDragFeedback`, `PanelWindowState`, multi-line `PetBubble`, `TelemetryOverview`, `OracleSnapshot`, and extension lifecycle commands).
  - Durable `0600` credential & atomic TOML preference store (`src/store/`).
  - Domain-split async `HomieRuntime` over `crates/sdk` (`src/runtime/{mod,machine,chat,bot,extension,workspace,avatar,settings,telemetry,oracle,reducer,session}.rs` — Data/Signal planes, blobs, Bots, universal extension lifecycle/config/RPC/signals, live OMS telemetry, Oracle provider/route/catalog/probe management, optional `oms-ext-workspace` sidecar supervisor, pure `reduce_avatar_intent` reducer), backed by modular unit and real in-process `GatewayServer` integration tests (`tests/{unit,integration}/`).
- **`desktop/` (`o-machine-homie-desktop`)** — Thin Tauri `2.13` host shell (custom folder replacing `src-tauri/`):
  - Native macOS/Windows vibrancy (`window-vibrancy 0.8`), native macOS Overlay traffic lights & live visibility sync on `panel` (`880×640` collapsible two-column Control Center), 8 official Tauri v2 plugins (with `pet` skipping persisted `SIZE` restoration), managed `HomieAppState` (`DesktopDragState` + `PetStageState` + `panel_open`, zero module-level statics), native tray (`tray.rs`), native pet context menu (`menu.rs`), 120Hz OS-cursor window dragging with live tilt & 32pt magnetic edge preview (`drag.rs`), 20Hz global gaze dynamically centered on live `PetStageEnvelope` & edge-dock peek (`gaze.rs`), global `Alt+Space` Pet mini-composer summon (`shortcuts.rs`), Pet-First two-window lifecycle & dynamic anchor-locked tight Pet envelope (`140×136pt` idle at `108px`, atomic macOS `NSWindow::setFrame_display`, `windows.rs`), and 55 symmetrical 10-domain `src/commands/`.
- **`web/`** — Single-entry (`index.html`) Vite 8 + React 19 + TypeScript + Tailwind CSS v4 SPA managed with `pnpm` and `@biomejs/biome` v2:
  - `src/design/` — Sole visual authority (`tokens.css` two-tier tactile material, sidebar, and `--chart-1..5` tokens across `ivory`/`glass` Light & Dark palettes + `pointer.ts` shared primary/chorded pointer session primitive + `@phosphor-icons/react` icons + `@base-ui/react` / `coss ui`-styled primitives + lazy `Recharts` `ChartCard` & `@tanstack/react-table` v9 `DataTable` + `react-hook-form`).
  - `src/bridge/` — Sole IPC boundary (`generated/` exported from `core` via `ts-rs 12` + typed `client.ts` + `zustand` store with structural `AvatarIntent` stabilization + `windowDrag.ts`).
  - `src/avatar/boopface/` — Isolated 3D `BoopFace` visual sandbox (`boopface@0.9.2` with `wake-on="manual"` honest DND sleep, live `72..160px` proportional sizing defaulting to `108px`, 0-rerender `useBoopFaceGaze`, 60fps lifted tilt & magnetic edge ribbon, `useBoopFaceStateMachine`, and lazy-loaded 188-skin + size + roundness `AvatarSkinPicker`) consuming `AvatarIntent` only.
  - `src/surfaces/{pet,panel}/` — Strictly two desktop window shells (`pet` includes bottom-anchored sculpted full-lifecycle `PetBubble` + zero-dep `petMarkdown`, standalone arc-floating droplet `PetActionBar`, and sculpted `PetMiniComposer`; `panel` is a collapsible two-column macOS Control Center with `PanelSidebar` + `PanelTopBar`, translucent sidebar, dynamic L1 extension entries, and flat editorial chat stream) with strict dual-window bundle isolation (`pet` never loads `recharts`/`@tanstack/react-table`/`react-hook-form`/`cmdk`/`sonner`/`streamdown`/`@base-ui`; `panel`'s initial load never loads `boopface` or `recharts`).
  - `src/features/{chat,bots,overview,extensions,models,machine,settings}/` — Self-contained horizontal domain modules (`overview` with `Recharts` + `DataTable`; `models` with live Oracle providers, failover routes, `models.dev` catalog & probing; `extensions` L0 hub + `react-hook-form` declarative `ExtensionConfigForm` + opt-in `ExtensionDevConsoleDialog` + L1 `InterfaceContract` view registry for `workspace@1`, `todo@1`, and ready slots for `mcp@1`/`memory@1`/`scheduler@1`).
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

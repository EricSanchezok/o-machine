# Homie (`apps/homie`)

**Homie** is O-Machine's first-party cross-platform desktop companion app — a pure, zero-kernel client surface paired directly against `oms` via `crates/sdk` (see [ADR 0040](../../docs/decisions/0040-homie-desktop-companion-architecture.md) and [Spec 0038](../../docs/specs/0038-homie-desktop-companion-scaffold.md)).

Homie follows a **Pet-First (95% Pet / 5% Panel)** interaction model: everyday quick chat, Drop-to-Ask file queries, live streaming speech bubbles, tactile pickup dragging with pre-release magnetic edge preview, and `Alt+Space` inline summon stay directly on Box 1 (`pet`), while Box 2 (`panel`) remains quietly tucked away until explicitly opened for configuration, extensions, Bot management, or full history review.

## Architecture

`apps/homie` is a self-contained three-layer nested workspace consuming `crates/{proto,sdk,host}` via path dependencies (strictly isolated from root `Cargo.toml`, with `scripts/verify-rust-hygiene.mjs` enforcing full Rust hygiene across `apps/homie/{core,desktop}/src/`):

- **`core/` (`o-machine-homie-core`)** — Pure Rust domain core with zero GUI/Tauri dependencies and zero `std::env` reads:
  - Canonical 3-variable `OMACHINE_HOMIE_*` env registry (`OMACHINE_HOMIE_DIR`, `OMACHINE_HOMIE_WORKSPACE_BIN`, `OMACHINE_HOMIE_LOG_LEVEL`), default OS download directory resolution (`~/Downloads`), and `~/.o-machine-homie/` partitioned layout including `cache/blobs/` (`src/{env,layout}.rs`), with process env collection isolated in `desktop/src/env.rs`.
  - Symmetrical 11-domain `ts-rs 12` DTO contracts (`src/contract/` — 81 `homie_*` IPC commands, 14 `homie://<domain>/<fact>` events, `HomiePreferences` with `panelSkin`/`avatarSkin`/`avatarSize` default `108px` & configurable `downloadDir`, `SettingsSnapshot.resolvedDownloadDir`, Domain 11 `blob` staged upload progress/preview/download/native-open DTOs, `PetDragFeedback`, `PanelWindowState`, `PetOverlayState` with `bubbleVisible`/`bubblePlacement`/`stagedUploadIds`, pure `PetSatellitePlacement` quadrant-aware anchor math, multi-card `PetBubble`, redacted `ExtensionConfigPatchInput` & `OAuthLoopbackCallback`, `TelemetryOverview`, `OracleSnapshot`, specialist `BotThreadSnapshot`/`BotProcessBlock`/`BotProjectRef`, and extension lifecycle commands).
  - Durable `0600` credential & atomic TOML preference store (`src/store/`).
  - Domain-split async `HomieRuntime` over `crates/sdk` (`src/runtime/{mod,blob,image_compress,machine,chat,extension,workspace,avatar,settings,telemetry,oracle,reducer,session}.rs` + `src/runtime/bot/{mod,thread,stream,naming}.rs` — Data/Signal planes, pure-Rust client image compression & eager 4x concurrent streaming blob uploads with real byte progress, instant cancellation/retry, and strict ready-only send gating, authenticated UTF-8 text preview, Chrome-style atomic collision-free downloads, content-addressed native-open cache, and sandboxed reveal-path validation, surgical per-Bot `WS /v1/signal` streaming & cache-safe `ModelSlot::Utility` auto-naming, universal extension lifecycle/config/RPC/signals, live OMS telemetry, Oracle provider/route/catalog/probe management, optional `oms-ext-workspace` sidecar supervisor, pure `reduce_avatar_intent` reducer), backed by modular unit (`contracts`, `bot_thread`, `chat_state`, `image_compress`, `pet_placement`, `runtime_avatar`, `ts_bindings_parity`) and real in-process `GatewayServer` integration tests (`tests/{unit,integration}/`).
- **`desktop/` (`o-machine-homie-desktop`)** — Thin Tauri `2.13` host shell (custom folder replacing `src-tauri/`):
  - Native macOS/Windows vibrancy (`window-vibrancy 0.8`), native macOS Overlay traffic lights & generation-guarded `PanelWindowController` visibility sync on `panel` (`880×640` collapsible two-column Control Center), 7 official Tauri v2 plugins (denylisting satellite windows from `window-state` persistence and skipping `pet` size restore), managed `HomieAppState` (atomic `DesktopDragState` + `PanelWindowController` + `PetOverlayController` + `OAuthLoopbackRegistry`), ephemeral `127.0.0.1` local OAuth 2.1 callback bridge (`oauth.rs`), native tray (`tray.rs`), native pet context menu (`menu.rs`), 120Hz OS-cursor window dragging with live tilt & 32pt magnetic edge preview (`drag.rs`), 20Hz global gaze & multi-window edge-dock peek (`gaze.rs`), global `Alt+Space` Pet mini-composer toggle (`shortcuts.rs`), zero-flicker 4-window Pet-First orchestration (`pet` immutable `140×136pt` body + `pet-tray` `312×124pt` + non-focusable `pet-bubble` `348×308pt` + `panel`, `windows/{mod,overlay}.rs`), and 81 symmetrical 11-domain `src/commands/` (including Domain 11 `blob` staged upload/preview/download/open and allowlisted `homie_window_reveal_path`) backed by desktop unit tests (`tests/unit/{oauth_loopback,window_controllers}.rs`).
- **`web/`** — Single-entry (`index.html`) Vite 8 + React 19 + TypeScript + Tailwind CSS v4 SPA managed with `pnpm` and `@biomejs/biome` v2:
  - `src/design/` — Sole visual authority (`tokens.css` two-tier `@utility` tactile material, sidebar, and `--chart-1..5` tokens across `ivory`/`glass` Light & Dark palettes + `Markdown.tsx` + `MessageAttachments.tsx` + lazy `AttachmentPreviewHost.tsx` in-app Markdown/CSV/JSON/Code reader & Image Lightbox + `clipboard.ts` + `useTypingSignal.ts` + `format.ts` + `pointer.ts` + `@phosphor-icons/react` icons + `@base-ui/react` primitives including `StatusDot`, `Textarea`, `MenuItem`, `ConfirmDialog`, and `InlineConfirm` + lazy `Recharts` `ChartCard` & `@tanstack/react-table` v9 `DataTable` + `react-hook-form`).
  - `src/bridge/` — Sole IPC boundary (`generated/` exported from `core` via `ts-rs 12` + `defaults.ts` + typed `client.ts` + `zustand` store with `useHomieSurfaceSync` and structural `AvatarIntent` stabilization + `windowDrag.ts`).
  - `src/avatar/boopface/` — Isolated 3D `BoopFace` visual sandbox (`boopface@0.9.2` with `wake-on="manual"` honest DND sleep, live `72..160px` proportional sizing defaulting to `108px`, 0-rerender `useBoopFaceGaze`, 60fps lifted tilt & magnetic edge ribbon, `useBoopFaceStateMachine`, and lazy-loaded 188-skin + size + roundness `AvatarSkinPicker`) consuming `AvatarIntent` only.
  - `src/surfaces/{pet,panel}/` — Four desktop window shells dispatched cleanly from `index.html` (`PetSurface` hosts ONLY `BoopFaceAvatar` inside the immutable tight `pet` window; `PetTraySurface` hosts standalone arc-floating droplet `PetActionBar` + `PetMiniComposer` with zero WebGL; `PetBubbleSurface` hosts the non-focusable 5-card `PetBubble` stack + `petMarkdown` with zero WebGL; `PanelSurface` is a collapsible two-column macOS Control Center with `PanelSidebar`, `PanelTopBar`, shared `chrome.ts`, translucent sidebar, dynamic L1 extension entries, and flat editorial chat stream) with strict per-window bundle isolation.
  - `src/features/{chat,bots,workspace,overview,extensions,models,machines,settings}/` — Self-contained horizontal domain modules matching `PanelTabId` 1:1 plus shared `workspace/` project store & `ProjectDialog` (`bots` Plan A single drill-in `BotSidebar` project tree with quiet footer archive drill-in, instant-chat draft, live `BotMessageStream` with chronological `BotProcessBlockView`, multimodal `BotComposer`, and slide-over `BotConfigSheet`; `overview` with `Recharts` + `DataTable`; `models` with live Oracle providers, failover routes, `models.dev` catalog & probing; `machines` for OMS pairing, renaming, switching & reconnection; `extensions` L0 hub + shared `components/{ExtensionPageShell,ExtensionConfigForm,ExtensionConfigDialog,ExtensionExportDialog,ExtensionDevConsoleSheet}.tsx` + dedicated L1 `InterfaceContract` views across 6 first-party families: `workspace@1`, `todo@1`, `mcp@1` with smart-paste & loopback OAuth, `memory@1` with High-DPI Canvas 2D constellation graph, `scheduler@1` with live preview, calendar timeline, run audit & managed Heartbeat, and `embodied@1` with live Body control, presigned visual sensory capture, catalog-driven Cerebellum management, and incremental cursor decision trace).
- **`scripts/verify-ui.mjs`** — Zero-dependency 7-rule deterministic anti-drift UI gate blocking extra HTML entry files, hardcoded colors, raw Tailwind palette utilities, arbitrary font escape hatches, unauthorized `@tauri-apps/*` imports, inline color/font style overrides, mixed icon libraries, and click/focus ring borders.

## Commands

Run from repository root:

```sh
# Rust core + desktop lint & workspace tests (including ts-rs contract parity & loopback OAuth)
cargo fmt --manifest-path apps/homie/Cargo.toml --all -- --check
cargo clippy --manifest-path apps/homie/Cargo.toml --workspace --all-targets -- -D warnings
cargo test --manifest-path apps/homie/Cargo.toml --workspace

# Regenerate TypeScript contract bindings after changing apps/homie/core/src/contract/
OMACHINE_HOMIE_UPDATE_BINDINGS=1 cargo test --manifest-path apps/homie/Cargo.toml -p o-machine-homie-core --test unit ts_bindings_parity

# Frontend lint, anti-drift UI gate, typecheck, and build
pnpm --dir apps/homie/web install
pnpm --dir apps/homie/web check

# Preview any window in a browser (?window=pet, ?window=pet-tray, ?window=pet-bubble, or ?window=panel)
pnpm --dir apps/homie/web dev

# Launch native Tauri v2 desktop app (macOS / Windows / Linux)
pnpm --dir apps/homie/web tauri:dev
```

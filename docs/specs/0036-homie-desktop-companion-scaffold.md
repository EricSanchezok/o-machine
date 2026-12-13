# First-Party Desktop Companion Scaffold (`apps/homie` Phase 0)

Artifact-Version: 1
Status: Implemented

## Intent

Establish the compiling, gate-passing structural foundation for O-Machine's first-party desktop companion app (`apps/homie`) inside an isolated development worktree — strictly without implementing concrete network, pairing, sidecar, or final character artwork logic yet — while enforcing zero modifications to existing core packages (`crates/*`, `apps/cli`, `apps/server`, `extensions/*`, root `Cargo.toml`, or `.repo-seed/*`).

Phase 0 establishes:

1. A self-contained three-layer architecture (`apps/homie/{core,desktop,web}`) wired to latest-generation stable open-source packages (`tauri 2.13`, `window-vibrancy 0.8`, 8 official Tauri v2 plugins, `ts-rs 12`, React 19, Vite, Tailwind v4, `@base-ui/react 1.9`, `motion`, `streamdown`, `cmdk`, `sonner`, `@phosphor-icons/react`, `boopface`, `zustand 5`, `@biomejs/biome` v2).
2. Strictly two desktop windows (`pet` floating companion stage + `panel` companion hub) plus a native OS tray menu, served from a single SPA entry (`apps/homie/web/index.html`) with dynamic per-window code splitting.
3. Deterministic Rust ↔ TypeScript contract parity (`ts-rs 12` in `apps/homie/core`) verified automatically by unit tests.
4. An anti-drift frontend design system (`src/design/tokens.css` + `@base-ui/react` primitives + `apps/homie/scripts/verify-ui.mjs`) mechanically preventing raw colors, raw Tailwind palettes, arbitrary font overrides, extra HTML files, and unauthorized Tauri API imports.

Non-goals for Phase 0:

- Live `WS /v1/data`, `WS /v1/signal`, `OMachineClient`, or pairing runtime loops (Phase 1).
- Hoisting `MachineStore` from `apps/cli` into `crates/sdk` (deferred pending dedicated core review).
- Spawning the optional bundled `oms-ext-workspace` sidecar or minting extension tokens (Phase 2).
- macOS per-pixel click-through, global cursor gaze polling, or `tauri-nspanel` fullscreen Space pinning (Phase 1–2).
- Final Homie character artwork inside `web/src/avatar/` (iterated independently behind `AvatarIntent`).

## Contract

1. **Zero Core Blast Radius**:
   - `apps/homie/Cargo.toml` declares an isolated nested Cargo workspace (`members = ["core", "desktop"]`, `edition = "2024"`, `rust-version = "1.98"`, `license = "MPL-2.0"`) mirroring root `[workspace.lints]` (`unsafe_code = "forbid"`, `clippy::pedantic`, `unwrap_used = "deny"`, `expect_used = "deny"`, `todo = "deny"`, `unimplemented = "deny"`).
   - `apps/homie/core` consumes `../../crates/{proto,sdk,host}` read-only via path dependencies; zero direct production dependencies on `gateway` or `kernel`.
   - Every `.rs` file starts with the canonical MPL-2.0 header, every library crate declares `[lib] test = false` with zero inline `#[cfg(test)]` blocks in `src/`, and `apps/homie/desktop/src/env.rs` exports `pub const ENV_SPECS` using exclusively `OMACHINE_HOMIE_*` environment variable prefixes injected explicitly into `HomieRuntime`.
2. **Typed Contracts & Deterministic TS Parity (`apps/homie/core`)**:
   - `src/contract/{ipc,machine,chat,bot,extension,workspace,avatar,settings,window,telemetry,oracle}.rs` defines canonical 10-domain IPC command/event constants (71 `CMD_*` commands & 13 `EVENT_*` events using `homie://<domain>/<fact>`) and `ts-rs 12` DTOs (`AvatarIntent`, `ChatSnapshot`, `BotsSnapshot`, `BotThreadSnapshot`, `BotExecutionTrace`, `BotProjectRef`, `ExtensionsSnapshot`, `HomiePreferences` with `avatarSize`, `PetOverlayState`, `SettingsSnapshot`, `TelemetryOverview`, `OracleSnapshot`, `OAuthLoopbackStart`/`OAuthLoopbackCallback`, etc.), with redacted `Debug` on secret-bearing inputs (`ExtensionConfigPatchInput`, `OAuthLoopbackCallback`).
   - `tests/unit/ts_bindings_parity.rs` verifies byte-for-byte parity between `core::contract::render_typescript_bindings()` and `apps/homie/web/src/bridge/generated/`.
   - Domain-split `src/runtime/{mod,machine,chat,bot,extension,workspace,avatar,settings,telemetry,oracle,reducer,session}.rs` runs cleanly headless without GUI dependencies or `std::env` usage (zero `todo!()` / `unimplemented!()` macros).
3. **Thin Four-Window Pet-First Tauri v2 Host (`apps/homie/desktop`)**:
   - Lives in `apps/homie/desktop/` (never `src-tauri/`), configured via `desktop/tauri.conf.json` defining the 4 Pet-First windows (`pet` tight `140×136pt`, `pet-tray` `312×124pt`, non-focusable `pet-bubble` `348×308pt`, and `panel` `880×640pt`) targeting `../web/dist`.
   - Registers `window-vibrancy 0.8` native frosted glass helper + native macOS Overlay red/yellow/green traffic lights & generation-guarded `PanelWindowController` visibility sync (`EVENT_WINDOW_PANEL_STATE`) on `panel` (`880×640` collapsible two-column Control Center, hidden by default once paired; shown automatically for unpaired onboarding), tight `pet` + WebGL-free satellite overlays (`windows/{mod,overlay}.rs`), local OAuth 2.1 loopback callback bridge (`oauth.rs`), native system tray (`tray.rs`), native pet context menu (`menu.rs`), 120Hz OS-cursor window drag with atomic `DesktopDragState`, live lift tilt & magnetic edge preview (`drag.rs`), `Alt+Space` Pet mini-composer summon (`shortcuts.rs`), 20Hz global gaze centered dynamically on `avatar_size` & edge-dock peek (`gaze.rs`), managed Tauri app state (`app.rs`), and the 7 official Tauri v2 plugins (denylisting satellite windows and skipping persisted `SIZE` restoration on `pet`) with minimal `capabilities/default.json` grants scoped strictly to `["pet", "pet-tray", "pet-bubble", "panel"]`.
   - Domain-sliced `src/commands/{mod,machine,chat,bot,extension,workspace,avatar,settings,window,telemetry,oracle}.rs` forward thinly to `HomieRuntime`, backed by pure controller unit tests under `desktop/tests/unit/`.
4. **Anti-Drift Single-Entry Frontend (`apps/homie/web`)**:
   - Exactly one HTML entry (`apps/homie/web/index.html`); `src/main.tsx` resolves window identity (`pet` | `pet-tray` | `pet-bubble` | `panel`, with `?window=` browser preview fallback) and dynamically imports only the matching surface with strict per-window bundle isolation.
   - `src/design/tokens.css` is the sole semantic visual token source (Light & Dark themes + extensible panel skins + sidebar & `--chart-1..5` tokens mapped into Tailwind v4 `@theme` and `@utility` tactile classes); `src/design/{clipboard,format,Markdown,pointer,useTypingSignal}.ts(x)` supply shared interaction/copy/markdown utilities; `src/design/primitives/` wraps `@base-ui/react`, `cva`, `tailwind-merge`, `motion`, `cmdk`, `sonner`, tactile `Slider`, `SectionGroup`, `Select`, `Textarea`, `MenuItem`, `StatusDot`, `Dialog`, `ConfirmDialog`, `InlineConfirm`, `Tabs`, lazy `Recharts` `ChartCard`, and lazy `@tanstack/react-table` v9 `DataTable`.
   - `src/avatar/boopface/` consumes only `AvatarIntent` + `avatarSize` (`72..160`, default `108`) with `wake-on="manual"` DND honesty and 0-rerender imperative gaze, and emits `AvatarInteraction`.
   - `apps/homie/scripts/verify-ui.mjs` enforces 7 deterministic rules (single SPA entry, semantic color discipline, zero raw Tailwind palettes/arbitrary typography, strict `@tauri-apps/*` boundary, zero inline color/font overrides, single Phosphor icon library, and zero click/focus ring borders).

## Plan

1. Record [ADR 0037](../decisions/0037-homie-desktop-companion-architecture.md), Spec `0036`, and `docs/architecture.md` layout update.
2. Create `apps/homie/{Cargo.toml,.gitignore,README.md,scripts/verify-ui.mjs}` and scaffold `apps/homie/core/` with typed `ts-rs 12` contracts, placeholder services, pure `reduce_avatar_intent`, and modular `tests/unit/` suite.
3. Scaffold `apps/homie/desktop/` with Tauri `2.13`, `window-vibrancy 0.8`, official Tauri v2 plugins, `capabilities/default.json`, placeholder icons, `src/env.rs`, and domain-sliced `src/commands/`.
4. Scaffold `apps/homie/web/` with `pnpm`, Vite, React 19, Tailwind v4, `@base-ui/react`, `motion`, `streamdown`, `cmdk`, `sonner`, `@phosphor-icons/react`, `boopface`, `zustand`, `@biomejs/biome` v2, semantic tokens, primitives, generated bridge bindings, `Pet` + `Panel` surfaces, and domain feature views.
5. Verify all Rust, frontend, UI anti-drift, and repository governance gates pass cleanly, promote Spec `0036` to `Implemented` and ADR `0037` to `Accepted` with durable evidence links, and commit atomically on `feat/homie`.

## Verification

- `node scripts/run-gates.mjs`
- `node apps/homie/scripts/verify-ui.mjs`
- `cargo fmt --manifest-path apps/homie/Cargo.toml --all -- --check`
- `cargo clippy --manifest-path apps/homie/Cargo.toml --workspace --all-targets -- -D warnings`
- `cargo test --manifest-path apps/homie/Cargo.toml --workspace`
- `pnpm --dir apps/homie/web check` (`biome check . && node ../scripts/verify-ui.mjs && tsc --noEmit && vite build`)

## Evidence

- Decision record: [ADR 0037](../decisions/0037-homie-desktop-companion-architecture.md)
- Self-contained nested workspace, anti-drift UI gate, and documentation: [apps/homie/Cargo.toml](../../apps/homie/Cargo.toml), [apps/homie/.gitignore](../../apps/homie/.gitignore), [apps/homie/README.md](../../apps/homie/README.md), [apps/homie/scripts/verify-ui.mjs](../../apps/homie/scripts/verify-ui.mjs)
- Pure-Rust domain core, `ts-rs 12` contracts, reducer, placeholder services, and unit tests: [apps/homie/core/Cargo.toml](../../apps/homie/core/Cargo.toml), [apps/homie/core/src/lib.rs](../../apps/homie/core/src/lib.rs), [apps/homie/core/src/env.rs](../../apps/homie/core/src/env.rs), [apps/homie/core/src/layout.rs](../../apps/homie/core/src/layout.rs), [apps/homie/core/src/error.rs](../../apps/homie/core/src/error.rs), [apps/homie/core/src/contract/mod.rs](../../apps/homie/core/src/contract/mod.rs), [apps/homie/core/src/runtime/mod.rs](../../apps/homie/core/src/runtime/mod.rs), [apps/homie/core/src/runtime/reducer.rs](../../apps/homie/core/src/runtime/reducer.rs), [apps/homie/core/tests/unit/ts_bindings_parity.rs](../../apps/homie/core/tests/unit/ts_bindings_parity.rs)
- Thin Tauri `2.13` desktop host shell (`window-vibrancy 0.8`, 8 official Tauri v2 plugins, two-window config, native tray/menu/drag/gaze, and domain-sliced commands): [apps/homie/desktop/Cargo.toml](../../apps/homie/desktop/Cargo.toml), [apps/homie/desktop/tauri.conf.json](../../apps/homie/desktop/tauri.conf.json), [apps/homie/desktop/capabilities/default.json](../../apps/homie/desktop/capabilities/default.json), [apps/homie/desktop/src/lib.rs](../../apps/homie/desktop/src/lib.rs), [apps/homie/desktop/src/app.rs](../../apps/homie/desktop/src/app.rs), [apps/homie/desktop/src/windows/mod.rs](../../apps/homie/desktop/src/windows/mod.rs), [apps/homie/desktop/src/windows/overlay.rs](../../apps/homie/desktop/src/windows/overlay.rs), [apps/homie/desktop/src/oauth.rs](../../apps/homie/desktop/src/oauth.rs), [apps/homie/desktop/src/menu.rs](../../apps/homie/desktop/src/menu.rs), [apps/homie/desktop/src/drag.rs](../../apps/homie/desktop/src/drag.rs), [apps/homie/desktop/src/gaze.rs](../../apps/homie/desktop/src/gaze.rs), [apps/homie/desktop/src/commands/mod.rs](../../apps/homie/desktop/src/commands/mod.rs)
- Single-entry anti-drift SPA (`@base-ui/react`, `motion`, `streamdown`, `cmdk`, `sonner`, `zustand`, Tailwind v4, Biome v2): [apps/homie/web/package.json](../../apps/homie/web/package.json), [apps/homie/web/index.html](../../apps/homie/web/index.html), [apps/homie/web/src/main.tsx](../../apps/homie/web/src/main.tsx), [apps/homie/web/src/design/tokens.css](../../apps/homie/web/src/design/tokens.css), [apps/homie/web/src/design/primitives/index.ts](../../apps/homie/web/src/design/primitives/index.ts), [apps/homie/web/src/bridge/generated/index.ts](../../apps/homie/web/src/bridge/generated/index.ts), [apps/homie/web/src/surfaces/pet/PetSurface.tsx](../../apps/homie/web/src/surfaces/pet/PetSurface.tsx), [apps/homie/web/src/surfaces/panel/PanelSurface.tsx](../../apps/homie/web/src/surfaces/panel/PanelSurface.tsx)

# 0029 — First-Party Desktop Companion (`apps/homie`): Self-Contained Nested Workspace, Two-Window Tauri v2 Host, Deterministic `ts-rs` Bridge, and Anti-Drift UI Guardrails

## Status

Accepted
Class: architecture

## Context and Problem Statement

O-Machine ships `apps/cli` (`om`) as its first-party terminal client and operator console, backed by the zero-kernel Rust SDK (`crates/sdk`) and the Client-Ready Core Surface ([0026](0026-client-ready-core-surface-and-stateless-blob-tickets.md)). For everyday personal-assistant companionship — ambient desktop presence, instant hotkey wake for casual conversation, non-intrusive proactive notifications, and glanceable background `Bot` awareness without replacing dedicated coding tools — O-Machine also needs a first-party desktop companion app (`apps/homie`) bundled inside this repository.

Building a multi-language GUI app inside a pure-Rust microkernel repository introduces five structural risks that must be solved upfront before writing feature logic:

1. **Blast-radius leakage into core crates and headless CI**: Coupling GUI/WebView dependencies (`tauri`, `webkit2gtk`, Node toolchains) into root `Cargo.toml` or refactoring shared crates (`crates/sdk`, `apps/cli`) prematurely slows headless Linux CI and forces unrelated core reviews.
2. **CLI-wrapper fragility vs native SDK reuse**: Wrapping `apps/cli` as a subprocess loses typed streaming, `SignalBus` push fidelity, multimodal `BlobStore` transfers, and standalone desktop distribution.
3. **Window sprawl and focus stealing**: Cramming a floating desktop mascot and full chat/settings panels into one giant transparent window breaks click-through and clips bubbles, while spawning 3+ ad-hoc windows creates focus races and split state.
4. **Workspace extension mental-model drift**: Allowing a desktop companion to run local tasks via `extensions/workspace` risks complex dual-mode discovery/attachment state if mixed with arbitrary external nodes.
5. **Frontend visual and contract drift**: Hand-rolled CSS, ad-hoc hex colors/fonts, and hand-maintained TypeScript DTO mirrors rot rapidly as features accumulate across contributors and AI sessions.

## Decision Drivers

- **Zero disturbance to core packages**: Keep `crates/*`, `apps/cli`, `apps/server`, `extensions/*`, and root workspace manifests untouched while consuming `crates/{proto,sdk,host}` strictly as read-only path dependencies.
- **Embrace battle-tested, latest-generation open-source infrastructure**: Avoid hand-rolling accessible primitives, native window vibrancy, global shortcuts, window-state persistence, streaming Markdown rendering, command palettes, or lint/format toolchains.
- **Strict two-window mental model**: Keep the entire desktop UX bounded to `Pet` (ambient floating stage) + `Panel` (conversational & configuration hub) + a native OS tray menu, driven by Rust as the single source of truth.
- **Mechanical anti-drift enforcement**: Guarantee Rust ↔ TypeScript contract parity and semantic Design Token discipline via deterministic automated checks rather than manual vigilance.
- **Clean domain-aligned repository layout**: Avoid boilerplate names (`src-tauri/`) and scattered multi-HTML entry files; organize Rust and frontend modules symmetrically by domain so new features plug in predictably.

## Considered Options

1. **Self-contained nested Cargo workspace (`apps/homie/{core,desktop,web}`) on Tauri v2 + native OSS plugin/UI stack + `ts-rs` contract parity + anti-drift UI gate** (Chosen)
2. **Root Cargo workspace integration with default `src-tauri/` + `tauri-specta` RC macros + custom hand-rolled CSS/components**
3. **Pure platform-native SwiftUI / AppKit desktop app (macOS-only) via FFI bridge or subprocess wrapping `apps/cli`**

## Decision Outcome

Chosen option: **Option 1** — establish `apps/homie/` as a self-contained first-party companion surface inside the repository with four orthogonal architectural boundaries:

- **Self-Contained Three-Layer Layout (`apps/homie/{core,desktop,web}`)**:
  - `apps/homie/Cargo.toml` defines an isolated nested Cargo workspace (`members = ["core", "desktop"]`) matching the root workspace's `edition = "2024"`, `rust-version = "1.98"`, `unsafe_code = "forbid"`, and `clippy::pedantic` / `unwrap_used = "deny"` / `todo = "deny"` strictness, consuming `../../crates/{proto,sdk,host}` read-only without modifying root `Cargo.toml` or `crates/sdk`.
  - `apps/homie/core` (`o-machine-homie-core`) owns zero-GUI domain logic, the canonical 3-variable `OMACHINE_HOMIE_*` env registry (`src/env.rs`, injected explicitly by the desktop host with zero implicit `std::env` reads inside `core`), `~/.o-machine-homie/` layout, symmetrical 10-domain pure DTO contracts (`src/contract/` — 52 IPC commands including `homie_machine_rename` & 11 `homie://<domain>/<fact>` events, `HomiePreferences` with `panelSkin`/`avatarSkin`/`avatarSize` default `108px`, `PetDragFeedback`, `PanelWindowState`, multi-line `PetBubble`, `TelemetryOverview`, `OracleSnapshot`, and extension lifecycle DTOs), domain-split async `HomieRuntime` (`src/runtime/{mod,machine,chat,bot,extension,workspace,avatar,settings,telemetry,oracle,reducer,session}.rs`), and modular unit/integration tests under `tests/{unit,integration}/`.
  - `apps/homie/desktop` (`o-machine-homie-desktop`, replacing `src-tauri/`) is a thin Tauri `2.13` host shell wired via `--config desktop/tauri.conf.json`, adopting `window-vibrancy 0.8` (native macOS frosted glass & Windows Mica/Acrylic) and the 8 official Tauri v2 plugins (`global-shortcut`, `window-state` skipping persisted `SIZE` for `pet`, `single-instance`, `dialog`, `shell`, `opener`, `notification`, `autostart`), managed Tauri state (`HomieAppState` encapsulating `DesktopDragState` + tracked `panel_open` with zero module-level statics), dedicated `windows/{mod,overlay}.rs` (Pet-First startup, four-window `pet` / `pet-tray` / `pet-bubble` / `panel` orchestration with native macOS Overlay traffic lights & live `EVENT_WINDOW_PANEL_STATE` visibility sync), `oauth.rs` (ephemeral `127.0.0.1` local OAuth 2.1 loopback callback bridge), `menu.rs`, `drag.rs` (120Hz OS-cursor drag with live lift tilt & 32pt magnetic edge preview), `gaze.rs` (20Hz global gaze dynamically centered on `avatar_size` + edge-dock peek + OS panel visibility sync), `tray.rs`, `shortcuts.rs` (`Alt+Space` summons Pet mini composer), and domain-sliced `src/commands/` handlers.
  - `apps/homie/web` is a single-entry (`index.html`) Vite + React 19 + TypeScript + Tailwind CSS v4 (`@tailwindcss/vite`) SPA using `pnpm` and Rust-written `@biomejs/biome` v2.
- **Pet-First Two-Window + Native Tray Topology (95% Pet / 5% Panel)**:
  - `pet` (Box 1 — primary 95% daily surface): transparent frameless always-on-top floating stage at a single fixed `312×424` footprint (zero OS window resizing or avatar jumping on interaction) hosting the isolated `src/avatar/boopface/` sandbox (`boopface@0.9.2` with `wake-on="manual"` honest DND sleep, live `72..160px` proportional sizing defaulting to `108px`, 0-rerender `useBoopFaceGaze`, and 60fps lifted pendulum drag feedback), bottom-anchored full-lifecycle sculpted `PetBubble` (thinking/tool capsule, zero-dependency inline `PetMarkdown`, elastic 900-char scrollable viewport, organic pointer beads, and smart retention), instant 0ms tap-blooming 4 standalone sculpted arc orbs (`PetActionBar`), and sculpted inline `PetMiniComposer` (supporting quick text, Drop-to-Ask file attachments, automatic DND wake on submit, and `Alt+Space` direct summon without opening `panel`).
  - `panel` (Box 2 — secondary 5% configuration, analytics & extension control center, hidden on startup once paired): `880×640` collapsible two-column macOS workspace (`PanelSidebar` + `PanelTopBar`, auto-collapsing below `680px`, native macOS Overlay traffic lights), grouped inset `SettingsView`, live OMS `OverviewView` (`Recharts` + `@tanstack/react-table` v9), live `ModelsView` (Oracle providers, failover routes, `models.dev` catalog & probing), L0/L1 `ExtensionsHubView` (`react-hook-form` schema-driven `ExtensionConfigForm`, opt-in developer console sheet, and `InterfaceContract` L1 view registry for `workspace@1`/`todo@1` + ready slots for `mcp@1`/`memory@1`/`scheduler@1`), flat editorial `ChatView`, `BotsView`, `cmdk` (`Cmd+K`) command palette, and `sonner` toast host.
  - `src/main.tsx` resolves the active window label (`pet` vs `panel`, with `?window=` browser preview fallback) and dynamically `import()`s only the required surface bundle; lazy-loading `OverviewView`, `ModelsView`, `ExtensionsHubView`, L1 extension views, and `AvatarSkinPicker` guarantees strict dual-window bundle isolation (`pet` never loads `recharts`/`@tanstack/react-table`/`react-hook-form`/`cmdk`/`sonner`/`streamdown`/`@base-ui`, and `panel`'s initial bundle never loads `boopface` or `recharts`).
- **Single-Track Opt-In Bundled Workspace Sidecar**:
  - `apps/homie` remains a pure client by default. When a user explicitly opts in to local execution, `homie` manages strictly its own bundled `oms-ext-workspace` sidecar under a dedicated least-privilege `ext:ws-homie-<host>` token ([0017](0017-symmetric-extension-authorization-and-external-sidecars.md)) without adding dual-mode auto-attach discovery complexity.
- **Deterministic Contract Sync & Anti-Drift Frontend Guardrails**:
  - `apps/homie/core` derives stable `ts-rs 12` bindings directly on `src/contract/` DTOs and enforces byte-for-byte parity against `apps/homie/web/src/bridge/generated/` via `tests/unit/ts_bindings_parity.rs` (zero fragile pre-release proc-macro dependencies).
  - Visual styling is anchored strictly in `src/design/tokens.css` (semantic surface, ink, border, accent, typography, and radius variables mapped 1:1 into Tailwind v4 `@theme` for extensible panel skins such as `ivory` and `glass`), shared pointer input ergonomics (`src/design/pointer.ts` supporting standard and chorded HID mouse state), and closed accessible primitives in `src/design/primitives/` backed by `@base-ui/react 1.9`, `class-variance-authority`, `tailwind-merge`, `motion` (`motion/react`), `streamdown` (AI streaming Markdown), `cmdk`, `sonner`, `@phosphor-icons/react` (fill weight), and `zustand 5`.
  - `apps/homie/scripts/verify-ui.mjs` deterministically blocks raw color literals, raw Tailwind color utilities, arbitrary font escape hatches, extra HTML entry files, and unauthorized `@tauri-apps/*` imports outside whitelisted boundaries (`src/design/tokens.css`, `src/avatar/`, `src/bridge/`).

### Positive Consequences

- Core microkernel, SDK, CLI, and headless Rust CI remain completely undisturbed while `apps/homie` builds and tests independently.
- Frontend styling, theming (Light/Dark), accessibility, streaming Markdown rendering, and Rust ↔ TypeScript contracts are protected by mature open-source primitives and deterministic checks from Day 1.
- Character art direction (`src/avatar/`) is completely decoupled from O-Machine networking, windowing, and chat modules via the pure `AvatarIntent` contract.
- Adding a new horizontal domain module follows one predictable vertical slice: `core/src/contract/<mod>.rs` → `core/src/runtime/<mod>.rs` → `desktop/src/commands/<mod>.rs` → `web/src/features/<mod>/`.

### Negative Consequences

- `apps/homie` maintains its own `Cargo.lock` and `pnpm-lock.yaml` rather than sharing the root workspace lockfile until/if promoted later.
- Local `HomieStore` lives independently inside `apps/homie/core/src/store/` until any future reviewed decision to share credential storage primitives across clients.
- macOS fullscreen-Space `NSPanel` behavior (`tauri-nspanel`) is deferred to Phase 1 so Phase 0 avoids git-branch crate dependencies.

## Pros and Cons of the Options

### Option 1: Self-Contained Nested Workspace on Tauri v2 + Latest OSS Stack + Anti-Drift Gate

- Good, because it preserves zero-touch isolation for core packages, reuses `crates/sdk` natively in Rust, delivers cross-platform native glass/plugin ergonomics, and enforces both contract and visual consistency mechanically.
- Bad, because developers build `apps/homie` via its own manifest (`--manifest-path apps/homie/Cargo.toml`) and manage a Node/pnpm frontend alongside Rust.

### Option 2: Root Workspace + Default `src-tauri/` + `tauri-specta` RC + Custom Primitives

- Good, because it uses default Tauri scaffolding with a single Cargo lockfile.
- Bad, because it leaks GUI/WebKit requirements into root workspace manifests, depends on pre-release `rc` proc-macros, duplicates accessible UI primitives poorly, and invites CSS/theme drift.

### Option 3: macOS-Only SwiftUI App via FFI or `apps/cli` Subprocess

- Good, because AppKit/SwiftUI gives native macOS ergonomics directly.
- Bad, because wrapping `apps/cli` breaks typed streaming/signals, FFI maintenance duplicates `crates/sdk` contracts, and non-macOS desktops are excluded.

## Links

- Related O-Machine decisions: [0010](0010-remote-oracle-readonly-observe-and-channel-isolation.md), [0017](0017-symmetric-extension-authorization-and-external-sidecars.md), [0026](0026-client-ready-core-surface-and-stateless-blob-tickets.md), [0028](0028-extension-ecosystem-foundation.md)
- Companion Phase 0 scaffold contract: [Spec 0029](../specs/0029-homie-desktop-companion-scaffold.md)
- Tauri v2 framework & official plugins: https://v2.tauri.app/
- `window-vibrancy` native glass crate: https://crates.io/crates/window-vibrancy
- `ts-rs` Rust-to-TypeScript binding generator: https://crates.io/crates/ts-rs
- Base UI headless React primitives: https://base-ui.com/
- Tailwind CSS v4 CSS-first `@theme`: https://tailwindcss.com/docs/theme
- Motion (`motion/react`): https://motion.dev/
- Vercel Streamdown AI streaming Markdown: https://streamdown.ai/
- Biome v2 toolchain: https://biomejs.dev/

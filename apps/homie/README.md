<p align="center">
  <img src="../../docs/assets/o-machine-icon.png" alt="O-Machine Homie" width="84" />
</p>

# Homie (`apps/homie`)

**Homie** is O-Machine's first-party cross-platform desktop companion app — a pure, zero-kernel client surface paired directly against `oms` via `crates/sdk` (see [ADR 0040](../../docs/decisions/0040-homie-desktop-companion-architecture.md) and [Spec 0038](../../docs/specs/0038-homie-desktop-companion-scaffold.md)).

Homie follows a **Pet-First (95% Pet / 5% Panel)** interaction model: everyday quick chat, Drop-to-Ask file queries, live streaming speech bubbles, tactile pickup dragging with pre-release magnetic edge preview, and `Alt+Space` inline summon stay directly on Box 1 (`pet`), while Box 2 (`panel`) remains quietly tucked away until explicitly opened for configuration, extensions, Bot management, or full history review.

## Architecture

`apps/homie` is a self-contained three-layer nested workspace consuming `crates/{proto,sdk,host}` via path dependencies (strictly isolated from root `Cargo.toml`, with `scripts/verify-rust-hygiene.mjs` enforcing full Rust hygiene across `apps/homie/{core,desktop}/src/`):

- **`core/` (`o-machine-homie-core`)** — Pure Rust domain core with zero GUI/Tauri dependencies and zero `std::env` reads:
  - Canonical 3-variable `OMACHINE_HOMIE_*` env registry (`OMACHINE_HOMIE_DIR`, `OMACHINE_HOMIE_WORKSPACE_BIN`, `OMACHINE_HOMIE_LOG_LEVEL`), default OS download directory resolution (`~/Downloads`), and `~/.o-machine-homie/` partitioned layout including bounded `cache/blobs/` (`256 MiB` / `200` buckets) and `0700` `logs/` (`src/{env,layout}.rs`), with process env collection isolated in `desktop/src/env.rs`.
  - Symmetrical 11-domain `ts-rs 12` DTO contracts (`src/contract/` — 93 `homie_*` IPC commands, 15 `homie://<domain>/<fact>` events including lightweight `homie://avatar/gaze`, `HomiePreferences` with `panelSkin`/`avatarSkin`/`avatarSize` default `108px` & configurable `downloadDir`, `SettingsSnapshot.{resolvedDownloadDir,logsDir}`, `AvatarIntent.chatActivity`, Domain 11 `blob` unified `homie_blob_presign` + staged upload progress/preview/download/native-open DTOs, `ClientErrorReportInput`, `PetDragFeedback`, `PanelWindowState`, `PetOverlayState` with `bubbleVisible`/`bubblePlacement`/`stagedUploadIds`, pure `PetSatellitePlacement` quadrant-aware anchor math, multi-card `PetBubble`, redacted `ExtensionConfigPatchInput` & `OAuthLoopbackCallback`, `TelemetryOverview`, `OracleSnapshot`, specialist `BotThreadSnapshot`/`BotProcessBlock`/`BotProjectRef`, and extension lifecycle commands).
  - Durable `0600` credential & atomic TOML preference store (`src/store/`).
  - Domain-split async `HomieRuntime` over `crates/sdk` (`src/runtime/{mod,attachments,blob,image_compress,machine,chat,extension,workspace,avatar,settings,telemetry,oracle,reducer,session}.rs` + `src/runtime/bot/{mod,thread,stream,naming}.rs` — Data/Signal planes, pure-Rust client image compression & eager 4x concurrent streaming blob uploads with real byte progress, instant cancellation/retry, and strict ready-only send gating, unified `blob.presign` with expiry-pruned cache & in-place URL patching, authenticated UTF-8 text preview, Chrome-style atomic collision-free downloads, bounded LRU content-addressed native-open cache, and sandboxed reveal-path validation, surgical per-Bot `WS /v1/signal` streaming with cached timeline projection & 33ms delta coalescing + cache-safe `ModelSlot::Utility` auto-naming, universal extension lifecycle/config/RPC/incremental signals, live OMS telemetry, Oracle provider/route/catalog/probe management, optional `oms-ext-workspace` sidecar supervisor, pure `reduce_avatar_intent` reducer), backed by modular unit (`contracts`, `bot_thread`, `chat_state`, `image_compress`, `pet_placement`, `runtime_avatar`, `ts_bindings_parity`) and real in-process `GatewayServer` integration tests (`tests/{unit,integration}/`).
- **`desktop/` (`o-machine-homie-desktop`)** — Thin Tauri `2.13` host shell (custom folder replacing `src-tauri/`):
  - Native macOS/Windows vibrancy (`window-vibrancy 0.8`), native macOS Overlay traffic lights & generation-guarded `PanelWindowController` visibility sync on `panel` (`880×640` collapsible two-column Control Center), 7 official Tauri v2 plugins (denylisting satellite windows from `window-state` persistence and skipping `pet` size restore), dual-layer `stderr` + 7-day daily rolling redacted file logs under `~/.o-machine-homie/logs/` (`logging.rs` via `tracing-appender` + `RedactingWriter`), managed `HomieAppState` (atomic `DesktopDragState` + `PanelWindowController` + `PetOverlayController` + event-driven `DesktopGeometryCache` + `ClientErrorRateLimiter` + `OAuthLoopbackRegistry`), strict per-window `emit_to` IPC routing (zero cross-surface broadcast amplification), ephemeral `127.0.0.1` local OAuth 2.1 callback bridge (`oauth.rs`), native tray (`tray.rs` with compile-time embedded macOS monochrome `tray-template.png` via `icon_templated` + Windows/Linux `tray-color.png`), release overlay (`tauri.release.conf.json` bundling `oms-ext-workspace` as a sibling `externalBin`), native pet context menu (`menu.rs`), 120Hz OS-cursor window dragging with live tilt & 32pt magnetic edge preview (`drag.rs`), adaptive low-power global gaze & multi-window edge-dock peek (`gaze.rs`, 20Hz active → 3.3Hz idle → 1Hz hidden/DND with batched async main-thread probing), global `Alt+Space` Pet mini-composer toggle (`shortcuts.rs`), zero-flicker 4-window Pet-First orchestration (`pet` immutable `140×136pt` body + `pet-tray` `312×124pt` + non-focusable `pet-bubble` `348×308pt` + `panel`, `windows/{mod,overlay}.rs`), and 90 symmetrical 11-domain `src/commands/` (including Domain 11 `blob` presign/staged upload/preview/download/open, rate-limited `homie_telemetry_report_client_error`, and allowlisted `homie_window_reveal_path`) backed by desktop unit tests (`tests/unit/{logging,oauth_loopback,tray_assets,window_controllers}.rs`).
- **`web/`** — Single-entry (`index.html`) Vite 8 + React 19 + TypeScript + Tailwind CSS v4 SPA managed with `pnpm` and `@biomejs/biome` v2:
  - `src/design/` — Sole visual authority (`tokens.css` two-tier `@utility` tactile material, sidebar, and `--chart-1..5` tokens across `ivory`/`glass` Light & Dark palettes + `Markdown.tsx` + `MessageAttachments.tsx` + lazy `AttachmentPreviewHost.tsx` in-app Markdown/CSV/JSON/Code reader & Image Lightbox + `clipboard.ts` + `useTypingSignal.ts` + `format.ts` + `pointer.ts` + `@phosphor-icons/react` icons + `@base-ui/react` primitives including `StatusDot`, `Textarea`, `MenuItem`, `ConfirmDialog`, and `InlineConfirm` + lazy `Recharts` `ChartCard` & `@tanstack/react-table` v9 `DataTable` + `react-hook-form`).
  - `src/bridge/` — Sole IPC boundary (`generated/` exported from `core` via `ts-rs 12` + `defaults.ts` + typed `client.ts` + `zustand` store with per-surface declarative `useHomieSurfaceSync('panel' | 'pet' | 'pet-tray' | 'pet-bubble')` keeping Pet satellites free of chat/bot/extension/oracle payloads and structural `AvatarIntent` stabilization + `windowDrag.ts`).
  - `src/avatar/boopface/` — Isolated 3D `BoopFace` visual sandbox (`boopface@0.9.2` with `wake-on="manual"` honest DND sleep, seamless zero-CPU static idle via public `motion="reduce"` after stillness, live `72..160px` proportional sizing defaulting to `108px`, 0-rerender `useBoopFaceGaze`, 60fps lifted tilt & magnetic edge ribbon, `useBoopFaceStateMachine`, and lazy-loaded 188-skin + size + roundness `AvatarSkinPicker`) consuming `AvatarIntent` only.
  - `src/surfaces/{pet,panel}/` — Four desktop window shells dispatched cleanly from `index.html` (`PetSurface` hosts ONLY `BoopFaceAvatar` inside the immutable tight `pet` window; `PetTraySurface` hosts standalone arc-floating droplet `PetActionBar` + `PetMiniComposer` with zero WebGL; `PetBubbleSurface` hosts the non-focusable 5-card `PetBubble` stack + `petMarkdown` with zero WebGL; `PanelSurface` is a collapsible two-column macOS Control Center with `PanelSidebar`, `PanelTopBar`, shared `chrome.ts`, translucent sidebar, dynamic L1 extension entries, and flat editorial chat stream) with strict per-window bundle isolation.
  - `src/features/{chat,bots,workspace,overview,extensions,models,machines,settings}/` — Self-contained horizontal domain modules matching `PanelTabId` 1:1 plus shared `workspace/` project store & `ProjectDialog` (`bots` Plan A single drill-in `BotSidebar` project tree with quiet footer archive drill-in, instant-chat draft, live `BotMessageStream` with chronological `BotProcessBlockView`, multimodal `BotComposer`, and slide-over `BotConfigSheet`; `overview` with full-window totals, bounded recent charts and opt-in call details; `models` with live Oracle providers, failover routes, `models.dev` catalog & probing; `machines` for OMS pairing, renaming, switching & reconnection; `extensions` L0 hub + shared `components/{ExtensionPageShell,ExtensionConfigForm,ExtensionConfigDialog,ExtensionExportDialog,ExtensionDevConsoleSheet}.tsx` + dedicated L1 `InterfaceContract` views (one selected service and matching configuration owner per pairing, workspace aggregates nodes, memory links use optional same-bank `peer_previews` from `inspect`) across 6 first-party families: `workspace@1`, `todo@1`, `mcp@1` with smart-paste & loopback OAuth, `memory@1` with High-DPI Canvas 2D constellation graph, `scheduler@1` with live preview, calendar timeline, run audit & managed Heartbeat, and `embodied@1` with live Body control, presigned visual sensory capture, catalog-driven Cerebellum management, and incremental cursor decision trace).
- **`scripts/verify-ui.mjs`** — Zero-dependency 7-rule deterministic anti-drift UI gate blocking extra HTML entry files, hardcoded colors, raw Tailwind palette utilities, arbitrary font escape hatches, unauthorized `@tauri-apps/*` imports, inline color/font style overrides, mixed icon libraries, and click/focus ring borders.

## Download & Install (End Users)

Look for `o-machine-homie-` installers in the assets for your version on [GitHub Releases](https://github.com/EricSanchezok/o-machine/releases). If your platform has no installer, [run Homie from source](#commands).

The installers include the optional `oms-ext-workspace` sidecar for local execution. Each installer is covered by `SHA256SUMS` and a SLSA build provenance attestation.

- **macOS (Apple Silicon)**: `o-machine-homie-<tag>-macos-aarch64.dmg` (drag **Homie** to Applications) or `o-machine-homie-<tag>-macos-aarch64.app.tar.gz`.
  - *First launch (ad-hoc signed builds)*: until Apple Developer ID notarization is enabled, macOS Gatekeeper may flag the downloaded app — either right-click **Homie.app → Open**, or run `xattr -cr /Applications/Homie.app` once before launching.
- **Windows (`x86_64`)**: `o-machine-homie-<tag>-windows-x86_64-setup.exe` (per-user NSIS installer, no admin UAC required).
- **Linux (`x86_64` / `aarch64`)**: `o-machine-homie-<tag>-linux-<arch>.deb` (Debian/Ubuntu) or `o-machine-homie-<tag>-linux-<arch>.AppImage` (`chmod +x` and run).

## Pairing and media

When a ticket contains both Iroh and direct endpoints, the pairing dialog can display a direct-only QR code for older clients. Both codes expire together and redeem the same single-use ticket. The recipient needs network access to a direct endpoint.

The Machines badge reports the live Data connection path. Homie leaves the badge blank while the path is unknown and samples Iroh paths every two seconds, including changes without a reconnect.

Iroh media uses short-lived `om-blob` URLs. Each handle belongs to one session and one blob. After switching machines or replacing a session, reopen the attachment from the current conversation. Media retries carry the previous local handle to prevent delayed requests from reaching another machine. HTTP(S) media continues to use the signed server URL.

### Conversation files

Use the folder button beside the composer or in chat search to open the library. It shows files exchanged in the active conversation. Search by filename or message text, or narrow the list to photos, documents or other files. Choose an attachment to jump to its message, view an older source without loading the intervening history, save a copy or add it to the current draft. Only sending the draft shares the attachment again.

The [library](web/src/features/chat/library/AttachmentLibrary.tsx) reads bounded pages through the [current Homie session](core/src/runtime/attachments.rs). It requests small images through the local `om-blob` scheme on both transports. Chat and Bot history use the [same preview component](web/src/design/BlobPhoto.tsx) as the library. A manual reconnect rotates the session in the machine snapshot and republishes retained history without stale tickets. The desktop UI binds downloads, opens and URL renewals to that session. Losing foreground status preserves the library. Preview handles cannot open originals or evict their grants. The [session preview cache](core/src/runtime/blob/previews.rs) coalesces concurrent inspections and image reads, including when the WebView opens a tile again. Each session holds up to 128 entries and 24 MiB of encoded derivatives for at most two minutes. Open an original explicitly for full resolution or if a server does not provide previews. [Downloads and native opens](core/src/runtime/blob/transfer.rs) verify the file before publishing a temporary copy. A native cache hit requires a fresh access check and digest verification. A known file is available with Data-only pairing while reading channel history requires Control. Asynchronous writes keep incomplete downloads outside the [native cache buckets](core/src/runtime/blob/native_cache.rs). Verification, recency updates, publication and eviction share a filesystem lock. No lock is held while waiting for file bytes.

A ready upload exposes the optional session that verified the blob. A composer uses that session for the same bounded thumbnail as a chat row, including files chosen from history. A prior client can still consume the original URL when one exists. A stale retry cannot replace an item that is already ready.

The [panel session](web/src/bridge/sessionActions.ts) ignores late snapshots from a previous connection. An editor belongs to one [paired profile](web/src/bridge/machineScope.ts), so a reconnect can keep the draft while a host switch closes it. A pending send clears only the submitted text and uploads. [Bot permission edits](web/src/features/bots/capabilities.ts) remain independent of catalog loading. A project change alone leaves capability selection to the host, and unbinding removes the old workspace even when its node is offline.

Extension views subscribe to the same [instances](web/src/features/extensions/instances.ts) they read. A workspace view aggregates its active nodes. A new event starts a bounded refresh window for the selected instances. An emergency in the active device view is shown immediately, including when another signal arrives in the same update.

The [panel draft table](web/src/bridge/draftUploads.ts) keeps chat and Bot selections separate. Pet keeps its own selection in the [native overlay](desktop/src/windows/overlay.rs). All three observe the same complete upload snapshots. Selecting files captures the machine session before opening the picker. A batch exceeding the shared limit of 128 staged attachments is rejected intact. Sending removes only the items included in that send.

### Interactive answers

[Interactive answers](../../extensions/ui/README.md) appear inline in chat and Bot threads on a Control-enabled pairing. Continue in the current composer or review a task in the desktop confirmation dialog. Homie stores local choices under the pairing's private data directory and removes them on unpairing.

### Shared speech

In Extensions, open the settings for a supervised [Speech instance](../../extensions/speech/README.md). The default form asks for one key and offers the running service's voices. Advanced settings expose separate services, optional model overrides and voice choices. A blank key field preserves its stored value. Clear it explicitly to remove it. When an authenticated API base changes, re-enter its key or clear it before saving.

## Commands

Run from repository root:

```sh
# Regenerate all platform icons from docs/assets/o-machine-master.png (or verify with --check)
uv run --with pillow --with numpy python3 scripts/generate-icons.py --check

# Rust core + desktop lint & workspace tests (including ts-rs contract parity, tray assets & loopback OAuth)
cargo fmt --manifest-path apps/homie/Cargo.toml --all -- --check
cargo clippy --manifest-path apps/homie/Cargo.toml --workspace --all-targets -- -D warnings
cargo test --manifest-path apps/homie/Cargo.toml --workspace

# Regenerate TypeScript contract bindings after changing apps/homie/core/src/contract/
OMACHINE_HOMIE_UPDATE_BINDINGS=1 cargo test --manifest-path apps/homie/Cargo.toml -p o-machine-homie-core --test unit ts_bindings_parity

# Frontend lint, anti-drift UI gate, typecheck, tests and build
pnpm --dir apps/homie/web install
pnpm --dir apps/homie/web check

# Preview any window in a browser (?window=pet, ?window=pet-tray, ?window=pet-bubble, or ?window=panel)
pnpm --dir apps/homie/web dev

# Launch native Tauri v2 desktop app (macOS / Windows / Linux)
pnpm --dir apps/homie/web tauri:dev
```

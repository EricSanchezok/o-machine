# Roamie (`apps/roamie`)

**Roamie** is O-Machine's first-party native mobile companion app for **iOS and Android** — designed from first principles around mobile-native interaction primitives, offline-first resilience, zero-plaintext remote wake notifications (`extensions/push`), and realtime companion voice (`extensions/realtime`), built directly atop `crates/proto` and `crates/sdk` with zero coupling to `apps/homie` or `crates/kernel`.

> Status: Directory & module skeleton only — business logic is intentionally deferred until layer-by-layer implementation begins.

## Four-Layer Architecture

1. **Layer 1 — `core/` (`o-machine-roamie-core`)**: Pure-Rust, zero-GUI, zero-`std::env`, `unsafe_code = "forbid"` mobile domain core consuming strictly `crates/{proto,sdk}`. Owns:
   - `src/contract/` — 11 symmetrical domain DTO/command/event contracts (`machine`, `chat`, `bot`, `blob`, `voice`, `push`, `extension`, `oracle`, `telemetry`, `avatar`, `settings`).
   - `src/storage/` — Offline-first local SQLite cache (`migrations/sql/`), offline pending `outbox_repo`, local preferences, and OS-injected `SecretVault` (iOS Keychain / Android Keystore).
   - `src/runtime/` — Stateful `RoamieRuntime` with mobile OS lifecycle hooks (`on_foreground`, `on_background`, `on_network_change`), resilient `WS /v1/data` + `WS /v1/signal` sessions, concurrent Foreground trajectory reducer, Bot thread projection, adaptive image compression & 4x concurrent uploads, `realtime@1.0` voice orchestration, `push@1.0` registration & zero-plaintext decryption, `control.list` reflection, remote Oracle routing, telemetry, and pure `reduce_avatar_intent`.
   - `tests/{unit,integration}/` — External pure unit tests and real in-process `GatewayServer` integration tests.
2. **Layer 2 — `ffi/` (`o-machine-roamie-ffi`)**: Thin UniFFI boundary compiling `core/` into iOS `RoamieCore.xcframework` and Android `libo_machine_roamie_ffi.so`, shared identically by the main app AND lightweight out-of-process OS extensions (iOS Notification Service Extension, Share Extension, Widgets; Android MessagingService & Share Activity).
3. **Layer 3 — `mobile/` (`@o-machine/roamie-mobile`)**: React Native (New Architecture: Fabric + JSI) + Expo CNG host app with:
   - `modules/` — Thin Swift/Kotlin Expo Modules (`roamie-core-bridge`, `roamie-native-audio`) eliminating brittle C++ JSI header coupling.
   - `targets/{ios,android}/` — True out-of-process OS extensions linking Layer 2 UniFFI directly.
   - `src/{app,design,bridge,avatar,navigation,features}/` — Anti-drift single-direction frontend layers with native UIKit/Android views, adaptive iOS Liquid Glass / Android Material 3 materials, 120Hz Reanimated gestures, Skia shaders / Rive / 3D avatar sandbox, LegendList streaming chat, and 1:1 domain features.
   - `tests/{unit,e2e}/` — TypeScript unit tests and Maestro cross-platform mobile E2E flows.
4. **Layer 4 — `scripts/`**: Deterministic FFI cross-compilation (`build-ffi.mjs`), binding parity sync (`sync-bindings.mjs`), and anti-drift mobile UI guardrails (`verify-ui.mjs`).

## Companion Backend Extension

- [`extensions/push`](../../extensions/push/README.md) (`om-ext-push`, `push@1.0` / `signal:push@1.0`) — Optional hot-pluggable OS push notification broker waking offline Roamie devices without modifying `crates/kernel`.

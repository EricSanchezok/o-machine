# Push Notification Broker (`extensions/push`)

First-party hot-pluggable OS push notification broker (`om-ext-push`: `oms-ext-push` daemon + `om-push` companion CLI) exposing `push@1.0` and `signal:push@1.0` with zero LLM tools and zero compile-time coupling to `crates/kernel`.

> Status: Directory & module skeleton only — business logic is intentionally deferred until layer-by-layer implementation begins.

## Responsibility Boundary

- **Online clients stay on WebSocket**: foreground mobile/desktop apps receive real-time traffic directly over `WS /v1/data` and `WS /v1/signal`.
- **Offline clients wake via `om-ext-push`**: observes `SignalBus` (`EventAppended`, `BotStatusChanged`, `TokenRevoked`, custom signals), checks channel presence and quiet-hours policies, encrypts payloads for zero-plaintext delivery, and fans out through pluggable transport providers (`relay`, `apns`, `fcm`, `unified_push`, `web_push`).

## Layout

- `src/contract.rs` — Pure DTOs, Control RPC schemas (`push.*`), `SignalSpec`s, and domain errors.
- `src/config.rs` — Hot-reloadable `PushRuntimeConfig` and validation bounds.
- `src/env.rs` — Sole `std::env` boundary exporting `ENV_SPECS` (`OMACHINE_PUSH_*`).
- `src/state.rs` — `StateStore` CAS device registry, preferences, quiet hours, and delivery cursors.
- `src/crypto.rs` — Zero-plaintext end-to-end payload encryption for stateless Push Relay privacy.
- `src/policy.rs` — Presence suppression, quiet hours, coalescing/debounce, and rate-limiting rules.
- `src/listener.rs` — `SignalBus` observer (`EventAppended`, `BotStatusChanged`, `TokenRevoked`).
- `src/dispatcher.rs` — Delivery pipeline (policy filter, encryption, fan-out, retry, dead-token eviction).
- `src/handler.rs` — `ExtensionHandler` wiring Control RPCs and atomic `on_config_changed` swaps.
- `src/client.rs` — Typed `PushControlClient` and causal `PushControlHandle`.
- `src/provider/` — Pluggable backends (`relay`, `apns`, `fcm`, `unified_push`, `web_push`).
- `src/cli/` — Companion `om-push` subcommands and terminal formatting.
- `src/bin/` — `oms_ext_push.rs` daemon and `om_push.rs` CLI entrypoints.
- `tests/unit/` & `tests/integration/` — Modular external unit and in-process `GatewayServer` tests.

# Roamie

Roamie is O-Machine’s iOS and Android companion. Its [Rust library](core/src/lib.rs) owns the mobile conversation model. Production code uses the shared protocol and client SDK boundary. The [architecture decision](../../docs/decisions/0052-roamie-domain-boundary.md) explains the separation from the desktop host.

## Working with a session

1. Supply a verified machine and channel, a fresh session generation and the host environment. Route observations to one [`ChatSession`](core/src/domain/mod.rs) in order. Keep the original session ID on every asynchronous completion.
2. Allocate a unique local message ID once per submission. Keep it across retries and process restarts. Resolve staged attachments before calling `prepare_delivery`. A [prepared delivery](core/src/contract/delivery.rs) contains the SDK frame and a handle for reporting the outcome of that attempt.
3. Feed live frames and replay pages through `apply_data_frame`. Call `apply_committed_page` only after storage commits an ordered catch-up page with its cursor. Use `recovery_state` to capture pending work and the synchronized cursor. Reload cached history separately after `ChatSession::recover`.
4. Compare scoped revisions with `change_since` and read `snapshot` when the view needs refreshing. Render channel messages plus `pending_messages()` to avoid duplicating a local echo. Call `trim_synchronized_history` under memory pressure.
5. Execute each [voice effect](core/src/contract/voice.rs) once. Return native completions with their operation ID. Hands-free playback requires a live reply tied to the submitted message. When attribution is unavailable, expire the wait for that message and leave manual playback available.

The [domain contract](../../docs/specs/0042-roamie-domain-contracts.md) defines the observable guarantees. An enqueue receipt describes the in-memory transition. The storage owner must commit the intent and any staged media before reporting durable acceptance or transmitting it.

## Boundaries

- [`core/src/contract`](core/src/contract/mod.rs) defines mobile values. [`core/src/domain`](core/src/domain/mod.rs) implements synchronous transitions. The host supplies [separate directories](core/src/layout.rs) and device facts.
- [`storage`](core/src/storage/mod.rs) and [`runtime`](core/src/runtime/mod.rs) reserve the adapter boundaries for SQLite, secure credentials, SDK connections, uploads and platform work. The domain runs without those adapters.
- [`ffi`](ffi/) reserves the UniFFI bridge for the app and OS extensions. [`mobile`](mobile/) contains the React Native and Expo host scaffold, including native audio and platform targets. [`scripts`](scripts/) holds the build and binding scaffolding.
- [Push delivery](../../extensions/push/README.md) is an optional service. The conversation model can run with neither notification permission nor a Signal connection.

## Local verification

Run these checks from `apps/roamie`. This Cargo workspace is independent of the repository root.

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
cargo test --locked --workspace --all-features
```

The [unit suite](core/tests/unit/main.rs) exercises the model without I/O. The [delivery integration test](core/tests/integration/chat_and_outbox.rs) uses the real SDK, a loopback gateway and an isolated in-memory store. It requires no mobile device, provider credential or inference service.

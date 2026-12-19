# 0062 — Native handles and typed bindings for Roamie

## Status

Accepted
Class: architecture

## Context and Problem Statement

Swift and Kotlin need to drive the same mobile worker. An audio completion can arrive after reactivation, a Bot view can change during an upload and the native host can discard a task while Rust waits for an update. A visible machine or Bot ID alone cannot identify the original operation. Native code also needs to release resources without waiting for a garbage collector.

## Decision Drivers

- Preserve [session ownership](0056-roamie-session-runtime.md), [media lifetimes](0058-roamie-conversation-and-media.md) and [Bot focus](0059-roamie-bot-threads.md) across languages.
- Let each consumer stop waiting without blocking unrelated commands.
- Keep native callbacks, credentials and renderer URLs out of presentation state.
- Catch incompatible type changes when building the app.

## Considered Options

1. Expose one serialized command and event stream with a native routing table.
2. Let each platform manage its own session, networking and subscriptions over low-level Rust operations.
3. Generate typed values and opaque Rust handles with independent observers for native consumers.

## Decision Outcome

Choose option 3. The [bridge](../../apps/roamie/ffi/README.md) owns a process executor and exposes the existing mobile worker through UniFFI. A pairing belongs to one runtime, a session names one generation and a Bot timeline belongs to one opening. Prepared instructions preserve the runtime's retry identity. The native host supplies device facts, private directories and short synchronous callbacks. It owns explicit shutdown.

Each observer pulls coalesced state and has its own cancellation path. Commands remain usable during a pending read. Irreversible work already admitted by the worker follows its domain recovery rules. One-shot audio requests use a separate dispatch queue. Native bindings and their library ship together from the same lockfile.

## Pros and Cons of the Options

- A serialized stream simplifies the entry point but requires a second schema, routing logic and runtime checks for stale identities and integer precision.
- Platform-owned sessions expose native scheduling directly but duplicate retry, scope and invalidation rules across hosts.
- Typed handles reuse the worker's checks and let compilers verify accepted values. They require coordinated generation, explicit cancellation and tests across language runtimes. Owned records copy data, so observers fetch conversation bodies and historical rows separately.

## Links

- [Mobile domain boundary](0052-roamie-domain-boundary.md) and [runtime contract](../specs/0046-roamie-runtime.md).
- [Native tests](../../apps/roamie/ffi/tests/integration/native.rs) and [binding generator](../../apps/roamie/scripts/bindgen/Cargo.toml).

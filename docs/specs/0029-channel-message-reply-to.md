# Channel Message Visibility (`#<id>`) and Bidirectional Same-Channel `reply_to`

Artifact-Version: 1
Status: Implemented

## Intent

Give Foreground and external clients/IM bridges a single-track, fail-closed causal reply mechanism over `Timeline::Channel(source_id)` without introducing cross-channel pointer leaks, dangling references, or duplicated metadata:

1. **Foreground Channel Message Visibility**: Surface every channel event's authoritative `Event::id` (and optional inbound `reply_to`) in Foreground's attribution header (`[source: <id> (<kind>) #<event_id>]` / `[source: <id> (<kind>) #<event_id> reply_to=#<ref_id>]`).
2. **Outbound Explicit Reply (`send`)**: Extend Foreground's built-in `send` tool with optional `reply_to` (`integer`, `>= 1`) while keeping `target` mandatory as a two-factor routing guard.
3. **Symmetric Inbound Reply**: Support optional `reply_to: Option<u64>` across `DataClientFrame::Send`, `timeline.submit`, `event.append` (channel timelines only), and read-only `BeforeInputPayload`.
4. **Fail-Closed Same-Channel Isolation**: Enforce one shared validator (`validate_channel_reply_to`) across every write path so `reply_to` must point to an existing event strictly on the same `Timeline::Channel(source_id)`.
5. **Fast Pre-Ack Rejection in CLI**: Exit/reset immediately in `om ask` and `om chat` when the server rejects an unacknowledged `DataClientFrame::Send` (`DataServerFrame::Stream { turn_id: 0, frame: StreamFrame::Error { .. } }`).

Non-goals:
- Allowing `reply_to` pointers across different `SourceId` channels (cross-channel references belong in message content `text`/`blobs` or wire `parts`, and multi-device sync of one personal conversation shares a `SourceId`).
- Inferring `target` automatically from `reply_to` alone (omitting `target` would allow a 1-digit ID typo to misroute private replies into another channel).
- Exposing `reply_to` on `Timeline::Foreground` or `Timeline::Bot` events.

## Contract

1. **Pure Protocol Contracts (`crates/proto`)**:
   - `Event.reply_to: Option<u64>`, `DataClientFrame::Send.reply_to: Option<u64>`, `TimelineSubmitRequest.reply_to: Option<u64>`, `EventAppendRequest.reply_to: Option<u64>`, and `BeforeInputPayload.reply_to: Option<u64>` all serialize with `#[serde(default, skip_serializing_if = "Option::is_none")]`.
2. **Fail-Closed Validation & Storage (`crates/kernel`, `crates/storage`)**:
   - `validate_channel_reply_to` validates `ref_id >= 1` and performs an `O(log N)` point lookup via `EventStore::range(Timeline::Channel(channel_id), ref_id, ref_id, 1)` — rejecting `0`, missing IDs, and foreign-channel/internal-stream IDs with `KernelError::InvalidArgument` without leaking the existence or names of other streams.
   - `event.append` rejects any non-`None` `reply_to` on `EventStream::Foreground`.
   - `PendingChannelInput` persists `reply_to` so crash recovery reconstructs identical Foreground attribution headers.
   - SQLite schema (`events.reply_to INTEGER`, originally `0003_event_reply_to.sql`, squashed pre-1.0 into canonical `0001_initial.sql`) persists optional `reply_to` while preserving rows without a reply target as `reply_to = None`.
3. **Model-Facing Surface & Control Reflection (`crates/kernel`)**:
   - `SendCapability` exposes optional `reply_to` (`integer`, `minimum: 1`), echoes `"reply_to"` in the flat JSON receipt when set, and returns actionable `[invalid_argument]` guidance on mismatch with zero persistence or push.
   - `foreground/prompt.rs` documents `#<event_id>`, `reply_to=#<id>`, and `send(..., reply_to?)` gated on `TurnSurface::has_capability(KERNEL_CAPABILITY_SEND)`.
   - `control.list` reflection schemas for `timeline.submit` and `event.append` include `"reply_to": { "type": "integer", "minimum": 1 }`.
4. **SDK & CLI (`crates/gateway`, `apps/cli`)**:
   - `DataConnection::send_reply` and `ResilientDataConnection::send_reply` complement `send` and `send_frame`.
   - `om ask --reply-to <id>` and `om chat` `/reply <id> <msg>` submit channel replies and fail fast on pre-Ack server rejections; `StreamRenderer` and `om events` render `#<id>` and `↩ #<reply_to>`.

## Plan

1. Add optional `reply_to: Option<u64>` across `crates/proto` event, wire, control, and hook types.
2. Add `NewEvent.reply_to`, shared `validate_channel_reply_to`, `format_channel_source_header`, `PendingChannelInput.reply_to`, `SendCapability` / prompt / `control.list` schema updates in `crates/kernel`.
3. Add `events.reply_to` SQLite schema support (squashed pre-1.0 into `0001_initial.sql`) and `reply_to` read/write support in `crates/storage`.
4. Wire `send_reply` in `crates/gateway`, add CLI `--reply-to` / `/reply` / rendering / pre-Ack error handling in `apps/cli`, sync all downstream callers, and add unit/integration regression tests.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo test --workspace --all-features`
- `node scripts/run-gates.mjs`

## Evidence

- Protocol contracts & unit tests: [crates/proto/src/event.rs](../../crates/proto/src/event.rs), [crates/proto/src/wire.rs](../../crates/proto/src/wire.rs), [crates/proto/src/control.rs](../../crates/proto/src/control.rs), [crates/proto/src/hook.rs](../../crates/proto/src/hook.rs), [crates/proto/tests/unit/event.rs](../../crates/proto/tests/unit/event.rs), [crates/proto/tests/unit/wire.rs](../../crates/proto/tests/unit/wire.rs), [crates/proto/tests/unit/extension.rs](../../crates/proto/tests/unit/extension.rs)
- Kernel validation, attribution, `send`, prompt & integration regression tests: [crates/kernel/src/store.rs](../../crates/kernel/src/store.rs), [crates/kernel/src/runtime/turn.rs](../../crates/kernel/src/runtime/turn.rs), [crates/kernel/src/gateway/data.rs](../../crates/kernel/src/gateway/data.rs), [crates/kernel/src/gateway/control/timeline.rs](../../crates/kernel/src/gateway/control/timeline.rs), [crates/kernel/src/gateway/control/catalog.rs](../../crates/kernel/src/gateway/control/catalog.rs), [crates/kernel/src/builtins.rs](../../crates/kernel/src/builtins.rs), [crates/kernel/src/foreground/prompt.rs](../../crates/kernel/src/foreground/prompt.rs), [crates/kernel/tests/integration/gateway.rs](../../crates/kernel/tests/integration/gateway.rs)
- SQLite schema (squashed into canonical pre-1.0 `0001_initial.sql`), backends & conformance tests: [crates/storage/src/sqlite/migrations/sql/0001_initial.sql](../../crates/storage/src/sqlite/migrations/sql/0001_initial.sql), [crates/storage/src/sqlite/migrations/mod.rs](../../crates/storage/src/sqlite/migrations/mod.rs), [crates/storage/src/sqlite/event.rs](../../crates/storage/src/sqlite/event.rs), [crates/storage/src/in_memory/event.rs](../../crates/storage/src/in_memory/event.rs), [crates/storage/tests/integration/conformance/event_store.rs](../../crates/storage/tests/integration/conformance/event_store.rs), [crates/storage/tests/integration/sqlite_fs.rs](../../crates/storage/tests/integration/sqlite_fs.rs)
- Gateway client SDK & CLI reply support: [crates/gateway/src/client/data.rs](../../crates/gateway/src/client/data.rs), [apps/cli/src/cli/ask.rs](../../apps/cli/src/cli/ask.rs), [apps/cli/src/cli/chat/commands.rs](../../apps/cli/src/cli/chat/commands.rs), [apps/cli/src/cli/chat/mod.rs](../../apps/cli/src/cli/chat/mod.rs), [apps/cli/src/cli/chat/stream.rs](../../apps/cli/src/cli/chat/stream.rs), [apps/cli/src/cli/ui/runtime.rs](../../apps/cli/src/cli/ui/runtime.rs), [apps/cli/tests/unit/stream_and_commands.rs](../../apps/cli/tests/unit/stream_and_commands.rs), [apps/cli/tests/integration/cli_end_to_end.rs](../../apps/cli/tests/integration/cli_end_to_end.rs)

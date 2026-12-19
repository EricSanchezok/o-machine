# Roamie conversation and media

Artifact-Version: 1
Status: Implemented

## Intent

Give both mobile hosts a shared way to present parallel conversations, follow replies, inspect another authorized channel and send and view media. Preserve the [domain](0042-roamie-domain-contracts.md), [session](0046-roamie-runtime.md) and [recovery](0047-roamie-runtime-recovery.md) contracts. Keep the shared SDK, protocol, server and desktop unchanged.

## Contract

- Present channel messages and pending sends once, in order. Connect a reply to its exact channel event even outside the loaded window. Associate concurrent Foreground activity with its local triggers. Preserve targeted cancellation and exclude private tool content, reasoning and speculative replies from the transcript.
- Other channels require an explicit read through authorized Control operations. Keep their history, cursors and delivery identifiers separate from the paired Data stream. A view grants no send, voice or cancellation rights.
- Adapt photo size for mobile delivery. Preserve animations, transparency and original file sends. Use a nonempty base name when renaming an encoded photo. Keep work bounded and avoid changing the durable bytes on retry.
- Share the configured upload count and byte limits across staged sends and direct Bot uploads. Stream up to four bodies with per-attachment progress for staged sends. A permitted body larger than the budget can run alone. Reserve capacity before reading staged or deferred input. Preserve order, retry isolation and the distinction between byte progress, upload receipt and message delivery. Read media in bounded ranges and cache only complete downloads.
- Keep downloads separate from ordinary Control requests and reserve cancellation capacity even when queries and transfers saturate. Renew short-lived media links for active consumers using the verified server clock and elapsed time. Respect the server expiry even when it shortens the requested lifetime. Keep tickets out of snapshots, logs and durable storage. Fence reads and transfers by session and permission.

## Plan

Extend the mobile domain and runtime in [Roamie](../../apps/roamie/README.md) over existing SDK clients and local transactions. Native rendering, file selection, audio and background notification work have separate owners.

## Verification

Exercise reply and activity attribution, channel isolation, photo transformation and preservation, progress, interrupted transfers and link renewal. Use deterministic domain tests, real codecs, local databases and loopback gateway tests. Run both Rust workspaces and shared gates.

## Evidence

- [Conversation rows and steps](../../apps/roamie/core/tests/unit/conversation_rows.rs) cover concurrent triggers, local echoes, reordering, truncation and shared turns.
- [Channel queries](../../apps/roamie/core/tests/integration/runtime/channels.rs) exercise offline quotes, read-only paging, Data-only credentials and session changes.
- [Photo fixtures](../../apps/roamie/core/tests/unit/blob_and_compress.rs) cover container-aware preservation, resizing, transparency, naming and orientation.
- [Upload scheduling](../../apps/roamie/core/tests/integration/runtime/uploads.rs) exercises independent progress, replacement attempts, four occupied slots and memory pressure.
- [Media integration](../../apps/roamie/core/tests/integration/runtime/media.rs) exercises offline photo and file delivery across restart, same-length corruption and cancellation.
- [Capacity tests](../../apps/roamie/core/tests/integration/runtime/capacity.rs) cover concurrent downloads, cancellation at saturation, direct and staged upload budgets, deferred reads and manual and automatic retries.
- [Media link tests](../../apps/roamie/core/tests/integration/runtime/media_links.rs) exercise both directions of clock skew, shortened bearer lifetime, renewal, renderer access without a bearer and permission failure.
- [Native media tests](../../apps/roamie/ffi/tests/integration/media.rs) cover staged echo replacement, range delivery, metadata during renewal and terminal link cancellation. [Blocking callbacks](../../apps/roamie/ffi/tests/integration/media/cancellation.rs) cover focus loss, explicit exit, writer failure, cancellation and abandoned downloads.

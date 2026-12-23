# Conversation attachments and media delivery

Artifact-Version: 1
Status: Implemented

## Intent

Find files already exchanged with the current machine, preview them over a slow link and reuse them in a draft. Keep storage ownership with the existing channel and BlobStore. A library installation, an additional cloud collection and mutable file metadata are out of scope.

## Contract

- Show attachments from confirmed user and assistant messages of the current paired channel only. Exclude unsent drafts, other channels, Bot work, tools and private history. Preserve message order, names and the exact source even for identical content. Keep authorization, selection and results scoped to a live session. Replacing a pairing invalidates its private state.
- Derive a searchable, paginated attachment list from history. Cover old and new messages, categories, filenames and text of the containing message. Preserve the filter and scroll position on return from preview. Provide source navigation, native file actions and deliberate draft insertion using existing uploaded references. Selecting never sends a message. Rebuilding the view cannot create, remove or pin a blob.
- Roamie and Homie use their existing history and credential boundaries. Keep mobile indexing local, recoverable and transactional. Preserve historical schemas with forward migrations and the existing backup policy. Keep one-way dependencies from features to shared media.
- Keep the mobile viewer and its controls mounted across page changes. Retain nearby pictures within a bounded window. Do not clear a recognizable image while a better rendition loads. Keep gesture state independent of late image loads. Preserve explicit original access, accessibility, reduced motion, system appearance and English and Simplified Chinese.
- Offer authenticated, bounded 384 px thumbnails and 1280 px previews separately from originals. Derivatives are disposable, never event attachments. Distinguish old servers from successful preview responses and never interpret an original as a derivative. Only settled visible tiles may automatically request missing previews in a foreground mobile view, extending [the conversation rule](0059-roamie-conversation-previews.md) to the library. Quotes and neighboring pages remain cache-only. Preserve explicit opens and downloads on old servers.
- Deliver file bytes incrementally with bounded resources, progress deadlines and validated recovery after interruption. Reject non-canonical blob addresses, incorrect lengths, ranges and digests. An interrupted body can restart before delivery. After delivery, continue only at the exact missing suffix. A response without a length is staged under the caller's byte ceiling and verified before delivery. Never publish partial content as a verified download. Separate explicit work from speculative reads. Retire obsolete work on cancellation and session replacement. Preserve existing URLs, protocol messages and callers.
- Keep ordinary connection and header deadlines. Apply a separate progress deadline to each file body, including range reads, images and bounded reads of a reframed response. Validate machine identity before reading a credentialed response body. Discard a non-success response without a machine identifier as an unverified upstream interruption. This includes redirects and access challenges. Reject ambiguous identities. Recheck endpoint identity before reuse. Keep identity failures terminal for unverified successes and explicit mismatches. Never repeat a potentially delivered Control write.

## Plan

Separate viewer lifetime from selection. Add transport and preview support at the gateway boundary. Connect the mobile cache, history projection, native bindings and two entry points. Use the desktop session, current-channel history and existing composer for the desktop flow. Validate against the real gateway and an isolated Android emulator.

## Verification

Exercise cold, warm and interrupted transfers, denial, stale results and legacy responses. Exercise history upgrades, repeated content, empty and filtered pages, offline reads, draft reuse and source navigation. Measure network requests and visible frames during repeated Android swipes and taps, including under throttling.

## Evidence

- [Transfer tests](../../crates/gateway/tests/integration/blob_download.rs) cover slow bodies, a stalled open socket, a lost first byte, endpoint changes, reframed bodies, exact suffix recovery, invalid ranges and final digests. [Iroh](../../crates/gateway/tests/integration/iroh_transport.rs) exercises the same blob client. [Preview tests](../../crates/gateway/tests/integration/blob_previews.rs) cover grants, size limits, legacy negotiation and invalid responses.
- The [local index tests](../../apps/roamie/core/tests/integration/local_storage/attachments.rs) and [desktop session tests](../../apps/homie/core/tests/integration/attachments.rs) check history traversal, scope and repeated occurrences. WebKit and Chromium exercised the desktop chat and preview views against a local Rust runtime through a test bridge, including a failed continuation and retry, keyboard navigation, source lookup and unsent reuse.
- The [Android library scenarios](../../apps/roamie/mobile/tests/e2e/android_library.py) ran on an isolated Android 16 emulator against a temporary gateway with 42 photos and 48 other files. They located a filtered document in the chat viewport, turned past a 36-item page, selected the last photo and removed both drafts without sending.
- With 120 ms of added delay per file request and 194,196 bytes/s per response stream, the 15 visible photos requested thumbnails and no originals. For a previously unseen photo beyond the grid, a 30,281-byte thumbnail was visible while the 1,344,985-byte viewer image was still arriving. The phone and gateway started with empty caches. Over five weak-link swipes, five offline swipes and five offline button changes, the synthetic color sequence stayed visible in all 343 recorded frames. The offline series issued no new blob requests. These observations are specific to this emulator and fixture.
- The Android file picker saved byte-identical originals after a cut connection and a stalled connection. The server saw suffix reads starting at 507,904 and 32,768 bytes respectively. A [temporary 503](../postmortems/0012-transient-media-errors.md) kept the preview and pairing in place. One explicit retry restored the larger image without fetching the original.
- Generated Kotlin and Swift bindings passed their live gateway probes. Swift host media tests and Mac Catalyst API checks ran without an iOS device.

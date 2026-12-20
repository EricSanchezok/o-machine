# Roamie mobile host and interaction contract

Artifact-Version: 1
Status: Approved

## Intent

Give a phone user a dependable conversation with a paired machine, clear control over work in progress and explicit shared settings. Cover the approved mobile host, interaction and local data boundaries. Keep the shared protocol, SDK and kernel intact. See [speech](0051-shared-speech.md) and [notifications](0052-mobile-notifications.md) for the two optional services.

## Contract

- Both mobile platforms use the [session runtime](0046-roamie-runtime.md), [recovery rules](0047-roamie-runtime-recovery.md), [conversation and media](0048-roamie-conversation-media.md) and [Bot execution](0049-roamie-bot-threads.md). A native host owns one runtime, the vault and all handles. Views receive immutable data scoped to the current session. Only compare revisions within a session. A stale result cannot change a replacement session.
- Scan or paste a ticket in native code. Show a preview before redemption. Never treat a preview as proof of trust. Keep raw tickets, secrets, file paths, signed URLs and native references outside JavaScript, navigation state, backups and diagnostics. Do not elevate a Data-only pairing.
- A launcher cold start opens the last valid pairing's main conversation. Restore that pairing by identity. Missing or revoked pairings lead to selection or connection. A short background interruption preserves the current view. Revalidate every external entry. A share opens a preview with an explicit destination, then requires an affirmative send.
- Store editable drafts by pairing instance and recipient. Keep navigation and the editor across transport recovery on that same pairing. Local draft reads, compare-and-save edits and clearing or measuring the local media cache can follow a replacement connection. Check the active pairing, authentication and recipient access inside the worker. Submission and other session operations still require the original generation. A durable submission cannot become an editable duplicate after a crash. Removing a pairing retires its drafts and invalidates any links. Preserve the storage backup and forward migration rules in [local storage](0044-roamie-local-storage.md).
- Expose history, streaming text, quotes, original and optimized attachments, retries, offline status, targeted cancellation and read-only access to other permitted channels. Distinguish opening, leaving, stopping and permanently closing a Bot. Show progress only from available evidence. No implicit submission or destructive action on navigation.
- Render bounded photo thumbnails in native views. Use only the user's selected file or verified bytes already in the current pairing's disposable media cache. Scrolling past a message cannot start a network download. Keep image bytes and local paths outside JavaScript. Preview an explicitly opened file through a provisional native writer. Cache only bounded, complete, verified results. Android imports require a read grant from an external provider and a bounded private copy. Report the logical size of this cache separately from drafts, the outbox and temporary viewer files. Clearing it cannot remove pending sends.
- Keep the two-eyed Luce sphere compact in conversation. Use black on a light canvas and invert it on a dark canvas. Reading, composing, following a Bot and speaking share one session. Support English and Simplified Chinese, light and dark appearance, keyboard access, larger text and reduced motion. Use a visible focus treatment without a highlighted border. Reserve separate touch areas at least 48 logical units across for primary actions.
- Discover services by interface, action and instance. Expose authorized daily operations and a limited set of machine settings. Show the target and shared impact before changing the default or Bot model or the [shared voice](0051-shared-speech.md). Submit only the changed field to its original machine. Recheck the current value before saving and read back after an uncertain outcome. The service does not guarantee compare-and-set for concurrent edits.
- Keep OS-specific lifecycle and media handling in native modules. Navigation composes features. Features depend on presentation primitives and a typed bridge. Neither the bridge nor shared presentation depends on a feature. Reject circular imports, bypassed bridge boundaries, untranslated UI text and theme drift.

- A local progress entry follows an explicitly selected conversation and expires independently of server work. Store the original pairing and recipient in the private Roamie database. Expose only a disposable reference, neutral state and observation time to system surfaces. Check the binding both before and after authentication. The widget and lock screen can function without enrolling with a provider. See [device-local progress](../decisions/0068-roamie-progress.md).

## Plan

Define journeys and state ownership, build a reusable visual system and interactive prototype, then connect the Swift and Kotlin hosts to the same features. Exercise user entry points in installed mobile builds.

## Verification

Check old stores, restart, revocation, stale callbacks, weak networks, two simultaneous machines and two views of the same Bot. Verify both languages, appearances, font scaling, keyboard and permission denial on compact screens. Check negative fixtures for UI boundaries. Run the nested Rust workspace, bindings, mobile tests and repository gates. Keep Android emulator evidence separate from hardware and Apple platform results.

## Evidence

- [Local progress tests](../../apps/roamie/core/tests/integration/runtime/progress.rs) exercise the private reference around restart, expiry, explicit replacement, authentication in flight, withdrawal and selection changes against isolated gateways. [Version 5 upgrade](../../apps/roamie/core/tests/integration/local_storage/migrations.rs) preserves the launch pairing, both drafts, pending receipt and an independently readable backup. The native bridge returns only the verified destination. A running Bot could still be stopped after local withdrawal.

- AOSP reproduced an invalid pairing link blocking the next link. Retested invalid, valid and queued links with separate one-shot preview identities. The macOS media probe rejected incomplete, repeated, expired, oversized and symlinked transfers, and exercised actual item providers. The iOS extension API check is separate from device acceptance.

- The [Swift host probes](../../apps/roamie/mobile/README.md#swift-host-checks) exercised the production runtime, Bot focus and voice coordinator on macOS with an isolated OMS, real Speech and synthetic input. The second turn ended before the recorder adopted its new operation. One follow-up reply played. Manual playback after interruption kept input closed. These checks cover neither iOS signing nor a physical audio route.

- Two API 36 installations on the same disposable machine displayed independent local languages and themes. Verified an inherited Bot model, a racing change to the same slot, explicit reconfirmation and restoration of inheritance. A second Control client checked the saved values.
- The same installations edited one to-do concurrently. The first save advanced revision 3 to 4. The rejected editor retained its input until explicit reload, which displayed the other installation's result. Verified search and inspection of a synthetic memory, read-only display of a managed job, and empty MCP and device directories.

- The [mobile app](../../apps/roamie/mobile/README.md) has an executable React Native interface, dependency and theme checks, per-recipient editor tests and an Android host. Rust workspace and host binding tests cover the persisted selection, drafts, stale operations and audio callbacks.
- Installed debug builds on API 36 arm64 Google APIs and AOSP emulators against a disposable OMS. Checked launch, permission interruption, cold reopening, English light and Simplified Chinese dark themes. Exercised a real reply and quote, typed draft preservation across cancelled and confirmed text shares, foreground listening, mute, minimizing, stopping on Home, and hold cancellation.
- An isolated Android instrumentation APK on each image used the real Speech service. It synthesized and recognized English, obtained a committed reply, stopped AudioTrack during playout, rejected late completion after a second capture began, and recognized the Mandarin interruption. The inputs were synthetic. Hardware echo, acoustic latency and physical headset changes remain unverified.
- An AOSP keyboard at 320 dp and 150% text scaling reproduced a system fullscreen editor and clipped controls in landscape. Verified in-place typing, sending, receiving, reviewing a reply with a file, and removing both selections. On the Google APIs installation, queued a camera original while the OMS was offline, cleared the downloaded cache and killed the app. After relaunch and reconnection the channel contained one matching user event and the phone showed its thumbnail. A separate interrupted confirmation cleared the selected cache during recovery.

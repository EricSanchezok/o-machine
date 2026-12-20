# Roamie mobile host and interaction contract

Artifact-Version: 1
Status: Approved

## Intent

Give a phone user a dependable conversation with a paired machine, clear control over work in progress and explicit shared settings. Cover the approved mobile host, interaction and local data boundaries. Keep the shared protocol, SDK and kernel intact. See [speech](0051-shared-speech.md) and [notifications](0052-mobile-notifications.md) for the two optional services.

## Contract

- Both mobile platforms use the [session runtime](0046-roamie-runtime.md), [recovery rules](0047-roamie-runtime-recovery.md), [conversation and media](0048-roamie-conversation-media.md) and [Bot execution](0049-roamie-bot-threads.md). A native host owns one runtime, the vault and all handles. Views receive immutable data scoped to the current session. Only compare revisions within a session. A stale result cannot change a replacement session.
- Scan or paste a ticket in native code. Show a preview before redemption. Never treat a preview as proof of trust. Keep raw tickets, secrets, file paths, signed URLs and native references outside JavaScript, navigation state, backups and diagnostics. Do not elevate a Data-only pairing.
- A launcher cold start opens the last valid pairing's main conversation. Restore that pairing by identity. Missing or revoked pairings lead to selection or connection. A short background interruption preserves the current view. Revalidate every external entry. A share opens a preview with an explicit destination, then requires an affirmative send.
- Store editable drafts by pairing instance and recipient. A durable submission cannot become an editable duplicate after a crash. Removing a pairing retires its drafts and invalidates any links. Preserve the storage backup and forward migration rules in [local storage](0044-roamie-local-storage.md).
- Expose history, streaming text, quotes, original and optimized attachments, retries, offline status, targeted cancellation and read-only access to other permitted channels. Distinguish opening, leaving, stopping and permanently closing a Bot. Show progress only from available evidence. No implicit submission or destructive action on navigation.
- Keep the black, two-eyed Luce presence compact in conversation. Reading, composing, following a Bot and speaking share one session. Support English and Simplified Chinese, light and dark appearance, keyboard access, larger text and reduced motion. Use a visible focus treatment without a highlighted border. Reserve separate touch areas at least 48 logical units across for primary actions.
- Discover services by interface, action and instance. Expose authorized daily operations and a limited set of machine settings. Show the target and shared impact before changing the default or Bot model or the [shared voice](0051-shared-speech.md). Submit only the changed field to its original machine. Recheck the current value before saving and read back after an uncertain outcome. The service does not guarantee compare-and-set for concurrent edits.
- Keep OS-specific lifecycle and media handling in native modules. Navigation composes features. Features depend on presentation primitives and a typed bridge. Neither the bridge nor shared presentation depends on a feature. Reject circular imports, bypassed bridge boundaries, untranslated UI text and theme drift.

## Plan

Define journeys and state ownership, build a reusable visual system and interactive prototype, then connect the Swift and Kotlin hosts to the same features. Exercise user entry points in installed mobile builds.

## Verification

Check old stores, restart, revocation, stale callbacks, weak networks, two simultaneous machines and two views of the same Bot. Verify both languages, appearances, font scaling, keyboard and permission denial on compact screens. Check negative fixtures for UI boundaries. Run the nested Rust workspace, bindings, mobile tests and repository gates. Keep Android emulator evidence separate from hardware and Apple platform results.

## Evidence

Implementation and device validation pending.

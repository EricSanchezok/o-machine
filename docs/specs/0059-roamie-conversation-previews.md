# Roamie conversation feedback and photo previews

Artifact-Version: 1
Status: Implemented

## Intent

Keep the latest activity below split replies, recognize an incoming picture without opening it or scrolling, and send a selected photo without a quality decision. Preserve the existing [mobile host](0050-roamie-mobile-host.md) and [attachment](0048-roamie-conversation-media.md) boundaries except for the limited automatic read below.

## Contract

- Show one working indicator at the live end of the connected main conversation while an unfinished foreground reply has an input in the loaded window. Further replies, local pending rows and receipts cannot move it above a message. Preserve input-specific failure feedback and the Activity action. Never infer reply status from unrelated work.
- Only an image in a settled, visible conversation row may request a missing preview. Offscreen mounting, passing a row during a quick scroll, quotes, menus, background pages and adjacent gallery pages cannot authorize a download. Use the existing authenticated session, Control access and generation. Cancel obsolete work and ignore late results.
- Read verified cache entries first, including offline. For automatic reads, check the server's size before any range transfer, bound concurrent work, verify the complete body and reuse the existing disposable cache and bounded native decoder. Never expose bytes, credentials, paths or private URLs to JavaScript. Preserve explicit opening for unsupported or oversized pictures and give a visible fallback for unavailable previews.
- Camera and photo selections in both conversation editors use automatic preparation. File selections and already staged sends retain their bytes. Do not change external sharing or persist an editor quality preference.

## Plan

Project pending activity separately from delivery rows. Use the shared conversation viewport to report visible row keys immediately and retire them when the list detaches. Measure dwell time on the mounted photo so replacing stream data cannot restart its timer. Bind native results to the current request ID. Keep a decoded thumbnail across permission changes only for the same generation, kind and photo ID while attached. Keep download admission and byte verification in Roamie, image display and cancellation in each native view, and labels and gestures in the phone UI.

## Verification

Exercise a split answer, overlapping operations, failures, pending deliveries and a quiet conversation. Test a cold and warm cache through the real gateway, denied or interrupted reads, bounds and corruption. Compare old and new Android screens on a fresh pairing without scrolling. Inspect a photo draft, open the viewer, and check the final reply state and native bridge signatures.

## Evidence

- [Conversation projection tests](../../apps/roamie/mobile/tests/unit/conversation.test.ts) separate working state, failure placement and arrival identity.
- [Preview tests](../../apps/roamie/mobile/tests/unit/photoPreview.test.ts) exercise visible time during streaming, early departure, late cache misses, retries and changes of session or photo.
- [Gateway tests](../../apps/roamie/core/tests/integration/runtime/photo_previews.rs) exercise an empty cache, a shared download, offline replay, denied, corrupt or out-of-scope content, a stalled request and replacement of the session.
- The [Android gesture test](../../apps/roamie/mobile/tests/e2e/android_chat_gestures.py) checks the rendered preview before opening the viewer. On Android 16, a scripted foreground reply sent text, a picture and more text before ending. The indicator stayed below the delivered rows and disappeared on completion. A synthetic QR code decoded directly from the dark-mode conversation screenshot.
- A picture outside the Android viewport generated no blob requests. Bringing it into view generated one metadata request and one range for the small file. Revisiting it required neither. A separate run denied the initial metadata request and verified the preview after a successful explicit open.
- The [Bot attachment test](../../apps/roamie/mobile/tests/e2e/android_bot_attachments.py) checks the draft controls, preservation across navigation and delivery with the selected photo.
- The [native signature test](../../apps/roamie/mobile/tests/unit/bridge.test.mjs) checks both application bridges. The [Swift](../../apps/roamie/ffi/tests/native/Smoke.swift) and [Kotlin](../../apps/roamie/ffi/tests/native/Smoke.kt) probes exercise the generated photo API.

# A visible conversation disappeared and push enrollment stalled

Artifact-Version: 1

## Executive summary

Opening a system panel covered a live conversation. Notification setup could strand someone waiting for an alert without a working retry. Build checks and a healthy relay did not exercise these transitions. Window tests and delivery tests now distinguish interacting, being visible, submitting a request and receiving proof.

## Summary

A person using the Android release reported a full-screen privacy cover when opening a side panel and no visible verification after choosing Huawei Push Kit. The failed phone delivery has no provider trace linking it to one particular cause.

## Timeline

The release verified packaged providers and relay health. Device use exposed the focus transition and the verification wait. Inspection identified a missing foreground delivery directive, a pending request that suppressed retries for its entire lifetime and a window observer that hid every unfocused pane.

## Root cause

A privacy rule designed for Overview also applied to visible windows. A test of provider payload shape covered the destination and tap intent but omitted foreground receipt. The client treated an ambiguous submission as success and waited for a later event without refreshing the view at timeout. An installation whose challenge expired could be left without an actionable screen.

A second issue emerged during installed-device checks. On Home, the foreground lease could outlive the visible conversation long enough to suppress an alert. Conversely, a notification tap could arrive before foreground restoration and consume its one-use ID too early. Restoring a second historical task could also resume two React activities and crash the host on pause. All three cases require testing transitions between states.

A rapid return from Overview also revealed that the launcher can pause and resume the conversation while retaining window focus. The cover then stayed in front of the chat. Tests could still locate the composer through the accessibility tree. The installed [recording gesture test](../../apps/roamie/mobile/modules/roamie-core-bridge/android/tests/instrumentation/dev/omachine/roamie/bridge/RecordingGesturesTest.kt) now checks for the absence of the cover on return. Activity tests exercise accessibility hiding and restoration.

## Guardrails

- [Activity restoration tests](../../apps/roamie/mobile/modules/roamie-core-bridge/android/tests/instrumentation/dev/omachine/roamie/bridge/ConversationTaskTest.kt) verify a single host and prompt cancellation. [System entry tests](../../apps/roamie/mobile/modules/roamie-core-bridge/android/src/test/java/dev/omachine/roamie/bridge/IncomingTest.kt) verify delayed claims.

- [Window access tests](../../apps/roamie/mobile/modules/roamie-core-bridge/android/src/test/java/dev/omachine/roamie/bridge/WindowPresenceTest.kt) check focus, visibility and lock independently.
- [Provider messages](../../apps/push-relay/tests/unit/messages.rs) check Huawei foreground routing and the system channel.
- [Enrollment integration](../../apps/roamie/core/tests/integration/notifications/mod.rs) exercises a lost response followed by a real proof through the test gateway. [Mobile consent tests](../../apps/roamie/mobile/tests/unit/notifications.test.ts) check the retry boundary and the precedence of explicit disable.

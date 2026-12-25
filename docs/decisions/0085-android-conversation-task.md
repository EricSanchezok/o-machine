# Keep one live Android conversation across restored tasks

## Status

Accepted
Class: architecture

## Context and Problem Statement

An Android launcher can restore two historical tasks for the same app. The second task can resume a second React Activity in the same process. React Native tracks a single current Activity and can fail when the other pauses. Each Activity would also compete for the microphone, navigation and privacy cover. Separately, an incoming notification tap can arrive before the visible window has returned.

## Decision Drivers

- Keep a conversation visible next to other apps without requiring exclusive focus.
- Preserve one owner of native session and permission callbacks.
- Let a tap survive a window transition and retain all authorization checks.

## Considered Options

1. Rely on a more restrictive Android launch mode.
2. Allow parallel instances with independent runtime, credential and audio ownership.
3. Keep one live React Activity per process and admit queued system entries when it becomes visible.

## Decision Outcome

Choose option 3. Register a process lifecycle callback before creating the host. Let a replacement take over after a configuration change or a finishing owner. Prevent a duplicate from resuming, protect its preview and remove only its own task. If the original task is hidden, request its return. Keep system entry payloads native until a visible consumer can claim the matching ID. Recheck authorization on use. Companion activities for sharing, scanning and notification intents remain independent.

## Pros and Cons of the Options

- Both singleTask and singleInstance allowed a historical task to be restored during split-screen testing. A restrictive launch mode also changes activity result and task behavior.
- Independent instances would support two active Roamie conversations. They need separate React hosts and coordinated access to the same durable pairing, delivery and device resources.
- A single host preserves the existing session model. It limits parallel use to Roamie alongside other apps. A launcher can decline a request to bring the original task forward.

## Links

- [Mobile presence](0082-mobile-presence-and-notification-consent.md) and [continuity contract](../specs/0057-roamie-conversation-continuity.md).
- [Android launch modes](https://developer.android.com/guide/topics/manifest/activity-element) and [React Native host lifecycle](https://github.com/facebook/react-native/blob/v0.86.3/packages/react-native/ReactAndroid/src/main/java/com/facebook/react/runtime/ReactHostImpl.kt#L269).
- [Task and permission tests](../../apps/roamie/mobile/modules/roamie-core-bridge/android/tests/instrumentation/dev/omachine/roamie/bridge/ConversationTaskTest.kt) and [entry tests](../../apps/roamie/mobile/modules/roamie-core-bridge/android/src/test/java/dev/omachine/roamie/bridge/IncomingTest.kt).

# Separate visible presence, interactive permission and verified delivery

## Status

Accepted
Class: architecture

## Context and Problem Statement

A visible conversation can lose input focus to a system panel or another application. A phone may authorize notifications while no push address exists. Proof can arrive after the request that created it has lost its response.

## Decision Drivers

- Preserve an existing conversation in a visible pane without admitting unrelated permission gestures.
- Keep relay authorization bound to the trusted service, installation and pairing.
- Provide a recovery action for an unconfirmed registration without sacrificing a working route during rotation.

## Considered Options

1. Use window focus as a single lifetime for presentation, capture, presence and permission requests.
2. Tie active presence to unlocked visibility and use focus specifically for new gestures.
3. Treat provider acceptance as a usable subscription.
4. Retain the delivery proof and bound the wait before a deliberate retry.

## Decision Outcome

Use options 2 and 4. Native lifecycle owns privacy protection and reports visible presence to the existing runtime. The device requests notification permission once when eligible. A fresh grant can start enrollment on one unambiguous signed route. Offers to resume setup are local to a pairing. Explicit disable takes precedence. Android and iOS can complete a foreground proof without navigation. The Rust installation owns challenge expiry, resend eligibility and verification. A new challenge replaces only the pending route.

## Pros and Cons of the Options

- Focus is simple to observe but covers live panes and interrupts audio when the user interacts with a different window.
- Visibility keeps ongoing work alive across focus transfers. It requires explicit protection for screen locking, snapshots and permission results.
- Trusting a platform acceptance would shorten setup but grant delivery rights without proof of device possession.
- Preserving proof allows late delivery and explicit retry. It costs a round trip and requires lifecycle-aware progress and failure states.

## Links

- [Conversation continuity](../specs/0057-roamie-conversation-continuity.md) and [delivery authority](0066-mobile-notifications.md).
- [Android multi-window lifecycle](https://developer.android.com/develop/ui/views/layout/support-multi-window-mode), [window focus](https://developer.android.com/reference/android/app/Activity#onWindowFocusChanged(boolean)) and [recents screenshots](https://developer.android.com/reference/android/app/Activity#setRecentsScreenshotEnabled(boolean)).
- [Huawei foreground notification delivery](https://developer.huawei.com/consumer/cn/doc/HMSCore-Guides-V5/android-fgrd-show-0000001050040126-V5/).

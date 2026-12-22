# 0076 — Use the Homie capybara for Roamie and Luce for conversation

## Status

Accepted
Class: feature

## Context and Problem Statement

People find Roamie on a device before choosing an O-Machine. Once connected, they see a face that reacts to listening, waiting and playback. The launcher and welcome screen should make the connection to Homie visible. The conversation should make it clear when the agent is responding.

## Decision Drivers

- Keep the same recognizable subject across the O-Machine apps.
- Communicate live activity only where the user can interact with the agent.
- Retain contrast in small system icons, platform masks and both appearances.
- Let each app build independently from checked-in resources.

## Considered Options

1. Use Luce everywhere.
2. Use the capybara everywhere.
3. Give the application and the conversation separate visual roles.

## Decision Outcome

Choose option 3. The capybara identifies the app on the launcher, during startup, on the privacy cover, in pairing, in About and in notification icons. Luce represents the conversation, including the compact header, voice interactions and live progress. The voice screen waits for a deliberate start before showing listening or playback status. Privacy details remain available from the idle screen.

Derive Roamie artwork from Homie's checked-in master with the shared icon generator. Keep the mobile outputs in Roamie. The system may mask or tint a launcher icon. The in-app mark uses the transparent color subject and the current canvas. Changing a conversation color or animation cannot change the launcher artwork.

## Pros and Cons of the Options

- Luce everywhere needs one face, but a static launch image can look like an active session and misses the family resemblance to Homie.
- The capybara everywhere keeps a single subject, but expressing live audio states would require a second animation design.
- Separate roles preserve familiarity and live feedback. They require a clear boundary for new surfaces and checks for each system artwork format.

## Links

- [Shared master](../assets/o-machine-master.png), [icon generator](../../scripts/generate-icons.py) and [mobile presentation](../../apps/roamie/mobile/README.md#presentation).
- [Mobile ownership](0064-roamie-mobile-host.md) and [conversation interactions](0070-roamie-conversation-interactions.md).
- [Android adaptive icons](https://developer.android.com/develop/ui/compose/system/icon_design_adaptive), [Android splash screens](https://developer.android.com/develop/ui/views/launch/splash-screen), [Apple app icons](https://developer.apple.com/design/human-interface-guidelines/app-icons) and [Expo icon and splash configuration](https://docs.expo.dev/develop/user-interface/splash-screen-and-app-icon/).

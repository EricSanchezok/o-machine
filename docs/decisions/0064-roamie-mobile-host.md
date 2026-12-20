# 0064 — One mobile session across chat, work and speech

## Status

Proposed
Class: architecture

## Context and Problem Statement

A user can switch between several machines, read a Bot timeline while a reply streams, leave the application and return from an alert. Both platforms need the same selection, recovery and delivery semantics. Platform file capabilities and pairing tickets can leak through serialized view state.

## Decision Drivers

- A launcher start must have a predictable recipient. A focused Bot survives a short interruption without becoming the launch destination.
- Preserve a single delivery path and the lifetime boundaries of the existing native bindings.
- Make visual conventions and translations testable across new features.

## Considered Options

1. Restore the full navigation tree and manage transport in each feature.
2. Implement independent SwiftUI and Compose clients.
3. Compose shared React Native screens over a process-owned native session.

## Decision Outcome

Choose option 3. Navigation handles presentation and explicit destinations. A cold start selects the last successfully activated pairing by instance and opens its main timeline. External destinations must independently establish that the original pairing and permissions still apply. Native code owns data acquisition, platform permissions and resources. Rust owns session generations, delivery, drafts and operations. JavaScript sees display values and a finite set of user actions.

Features use design primitives and translation resources. Only the avatar component knows Luce. Only the bridge can import native business modules. Screens use navigation callbacks to open other features. The paired conversation is the home surface. Work appears alongside the relevant turn or in the activity view. Voice is a temporary mode of that conversation.

## Pros and Cons of the Options

- Restored routes minimize setup but can silently switch the recipient. Separate transports compete with existing recovery logic.
- Two native UIs have complete platform control but duplicate features and risk diverging confirmation rules.
- A shared UI keeps the action set and visual system consistent. It requires native builds on both platforms and explicit checks against stale observations and leaked capabilities.

## Links

- [Mobile requirements](../specs/0050-roamie-mobile-host.md) and [native lifetimes](0063-roamie-native-lifetimes.md).
- [Expo local modules](https://docs.expo.dev/modules/get-started/) and [Luce Bot Avatar](https://www.npmjs.com/package/@luce-ui/bot-avatar/v/0.10.2).

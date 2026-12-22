# 0066 — Separate notification intent from provider delivery

## Status

Accepted
Class: architecture

## Context and Problem Statement

Several installations can share an OMS source. A device address can rotate and a machine can be removed and paired again. Provider credentials belong to the distributor of a signed application. A notification may arrive after the original authorization has expired.

## Decision Drivers

- Leave consent, eligibility and protected conversation data with the device and its machine.
- Bound the authority of an independent OMS to its registered destinations.
- Support distributor-hosted and independently operated deployments with the same components.

## Considered Options

1. Give each OMS the application's provider credentials.
2. Replicate conversation and presence history at a central notification service.
3. Keep delivery policy on OMS and issue a scoped, opaque alert through a separate relay.

## Decision Outcome

Choose option 3. An installation enrolls one route per registration. The push extension filters and deduplicates eligible events for each installation and manages foreground suppression. The relay authenticates scoped delivery requests and translates a neutral hint to a provider request. A tap triggers a fresh lookup at the original machine. Neither a transport acknowledgment nor the end of a task turn proves that the task succeeded.

## Pros and Cons of the Options

- Direct distribution of provider credentials simplifies deployment for a single owner but gives every participating machine broad authority over a signed application.
- A central policy service can deduplicate across machines but needs private history and an additional model of access rights.
- Scoped alerts minimize exposed data and support multiple relays. They require managing enrollment, rotation, revocation and per-provider acceptance independently. A self-hosted operator needs matching application credentials.

## Links

- [Notification contract](../specs/0052-mobile-notifications.md) and [mobile host](0064-roamie-mobile-host.md).
- [FCM sender identity](https://firebase.google.com/docs/cloud-messaging/error-codes) and [APNs requests](https://developer.apple.com/documentation/usernotifications/sending-notification-requests-to-apns).

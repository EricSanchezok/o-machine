# Associate location with a paired device

## Status

Accepted
Class: architecture

## Context and Problem Statement

A phone can stay at home while its owner travels. A request from a laptop can refer to either phone. A message source may identify several installations, and a location permission belongs to the mobile app.

## Decision Drivers

Keep mobile permissions native, preserve the existing pairing boundary, and let the agent interpret intent from the conversation. Avoid tying chat availability to sensors.

## Considered Options

- Publish per-device observations through one optional service.
- Have the service select one position for the person.
- Register each mobile client as a separate extension.

## Decision Outcome

Use one service per machine and keep observations scoped to devices. The agent sees a compact view and targets one phone explicitly. The phone controls sampling and can stop at any time. A bounded Control wait lets the phone receive work with its existing credentials. The service owns neither a location history nor a second notification system.

## Pros and Cons of the Options

- Device observations retain uncertainty and allow explicit remote selection. The model must handle ambiguity, and a fresh fix needs a connected foreground phone.
- A single position shortens context but makes an unwarranted inference when devices disagree.
- Per-phone extensions reuse capability dispatch but require a different pairing privilege and change the available tools as phones disconnect.

## Links

- [Location contract](../specs/0065-device-location.md)
- [Mobile session lifecycle](../specs/0046-roamie-runtime.md)
- [Android location permissions](https://developer.android.com/develop/sensors-and-location/location/permissions/runtime)
- [Core Location authorization](https://developer.apple.com/documentation/corelocation/requesting-authorization-to-use-location-services)

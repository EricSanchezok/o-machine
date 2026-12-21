# New notifications disappeared after an extension replacement

Artifact-Version: 1

## Executive summary

A Body could keep moving and responding to hazards while its Bot missed arrival and danger notices. The extension reused process-local delivery numbers against a persistent timeline. Tests had fresh inboxes for every fresh process. Treat the lifetime of the inbox as the boundary for delivery identity.

## Summary

During a field run, the extension admitted 29 escalations. The bound Bot received 26 updates. Independent observations showed a sustained pause and a series of nearby threats during the gap. The Bot later reviewed only the portion still available to its recent observations. The gap alone does not establish why a specific previous activity failed.

## Timeline

- Before replacement the Bot received a progress notice and two danger notices under the same revision at consecutive positions 20 through 22.
- After replacement the Bot received positions 1 through 19 and 23 through 29. The missing positions coincided with the same revision, a stop and the first contacts. No payload survived for the missing notices.
- Running a simulated gripper in separate processes with the previous delivery keys restored reproduced both the missing sensor alert and a missing operator stop notice. The actuator entered its hold correctly. A second test found that accepted identifiers could produce a dialogue key too long for the host.

## Root cause

The extension identified independent escalations using a Body, code, volatile revision and process counter. Operator stops used the Body and revision. A restarted extension could generate an identical key and receive a successful deduplication response from the persistent Bot inbox. A distinct failure in the same path joined two independently valid identifiers into a single key longer than the host accepted.

## Guardrails

- [Delivery integration tests](../../extensions/embodied/tests/integration/notifications.rs) seed prior keys, assert new notices in the Bot timeline, check physical hold independently and retry the same delivery. They also exercise long Body, dialogue and alert identifiers.
- [Notification identity](../decisions/0054-embodied-notification-identity.md) separates new notices from producer retries. The existing [cooldown](../../extensions/embodied/tests/integration/scenarios/notifications.rs) and [reconnect](../../extensions/embodied/tests/integration/scenarios/dialogue.rs) scenarios preserve both forms of suppression.

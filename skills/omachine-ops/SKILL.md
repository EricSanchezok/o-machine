---
name: omachine-ops
version: 1.0.0
description: "Use for day-2 O-Machine operations via `om` / `oms`: managing LLM providers, failover routes, and 4-slot config; installing/upgrading/configuring extensions and MCP servers; configuring Embodied Cerebellums and Bodies; using owner-scoped Contact profiles; managing cloud Bot skills vs local agent skills; and inspecting bots, events, traces, usage, and backups."
metadata:
  requires:
    bins: ["om"]
---

# O-Machine Day-2 Operations

Operational router for managing a running O-Machine instance. Always apply `omachine-shared` rules (`om agent-skills read omachine-shared`): use `--json` for reads, verify `--machine`, keep secrets out of argv, and confirm destructive/trust/restart actions before executing.

## Live Discovery First

Never guess extension flags or custom Control Plane payloads when the server can describe them live:

```sh
om control list --json
om control inspect <namespace> --json
om <extension> --help
```

## Operational Routing Table

| Task Domain | Primary Commands | Detailed Reference |
|---|---|---|
| Models, providers, failover routes, 4-slot config, static prompt slots, compaction | `om model`, `om config`, `om slot`, `om timeline` | [`references/models-and-config.md`](references/models-and-config.md) |
| Extensions lifecycle, `NeedsConfig`, lockfile sync, trust keys, MCP servers | `om ext`, `om mcp` | [`references/extensions-and-mcp.md`](references/extensions-and-mcp.md) |
| Federated contacts and owner-scoped external CLI Agent access | `om contact` | [`references/extensions-and-mcp.md`](references/extensions-and-mcp.md) |
| Embodied Cerebellums & Bodies (`stdio` / `reverse-ws`), cloud `om skill` vs local `om agent-skills` | `om embodied`, `om skill`, `om agent-skills` | [`references/embodied-and-skills.md`](references/embodied-and-skills.md) |
| Diagnostics, traces, event search, specialist bots, usage, `ask`/`chat`, `oms` backup/restore | `om host doctor`, `om trace`, `om events`, `om bot`, `om usage`, `om ask`, `oms backup` | [`references/diagnostics-and-chat.md`](references/diagnostics-and-chat.md) |

## Quick Triage Playbook

When something looks wrong on a live O-Machine server, run this read-only sequence first:

```sh
om status --json
om host doctor --json
om ext list --json
om trace list --limit 25 --json
```

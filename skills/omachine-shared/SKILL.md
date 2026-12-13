---
name: omachine-shared
version: 1.0.0
description: "Shared operating contract for all O-Machine (`om` / `oms`) CLI tasks: live introspection before guessing flags, `--json` output parsing, multi-machine targeting, secret handling, mandatory confirmation rules for destructive operations, and handling `stderr` update/drift `_notice` messages."
metadata:
  requires:
    bins: ["om"]
---

# O-Machine Shared CLI Rules

Foundational operating contract for AI coding agents driving O-Machine via `om` (client/operator console) and `oms` (server daemon). Read this before running any O-Machine mutation or troubleshooting workflow.

## Universal Operating Rules

1. **Introspect live before guessing flags**: Run `om <subcommand> --help` (or `om <ext> --help` for companion extension CLIs) and `om control inspect <namespace>` instead of inventing arguments.
2. **Prefer `--json` for structured reads and automation**: Global `--json` works on every `om` command and emits clean machine-readable JSON on `stdout`. Check process exit code `0` for success; never scrape colored human tables when `--json` is available. Contract -> [`output-and-introspection.md`](references/output-and-introspection.md).
3. **Target the right server explicitly**: Multi-machine setups store aliases in `~/.o-machine/machines.toml`. Run `om machine list --json` first when unsure, and pass `--machine <alias>` (or stateless `--endpoint <url>` + `OMACHINE_TOKEN`) rather than silently mutating the wrong host.
4. **Keep secrets out of argv, logs, and chat transcripts**: Never echo API keys, bearer tokens, or recovery keys back to the user or place raw secrets in shell command arguments when `--api-key-stdin`, `--secret-stdin`, `--secret-file`, or `--api-key-env` is available. Rules -> [`security-and-approvals.md`](references/security-and-approvals.md).
5. **Handle `_notice` drift banners proactively**: `om` prints update, skill-drift, and client/server skew notices strictly on **`stderr`** (never polluting `stdout` JSON). Act on or surface them per [`updates-and-drift.md`](references/updates-and-drift.md).

## Mandatory User Confirmation

Always confirm explicitly with the user (naming the target machine and exact resource) before running destructive, privilege-granting, or service-disrupting commands:

- Deleting or replacing data/credentials: `oms restore`, `om token revoke`, `om pair revoke`, `om bot close`, `om slot delete`, `om skill delete`.
- Changing extension trust or lifecycle: `om ext install --allow-unsigned`, `om ext install --approve-permissions`, `om ext trust add`, `om ext remove`.
- Upgrading binaries or restarting `oms` / Docker stacks (`om update`, `docker compose up -d`).

## Reference Trigger Index

| Need | Read Reference |
|---|---|
| `--json` contract, multi-machine flags, `om control` / `om config env` introspection | [`references/output-and-introspection.md`](references/output-and-introspection.md) |
| Secret input flags (`stdin`/file/env), confirmation matrix, redaction rules | [`references/security-and-approvals.md`](references/security-and-approvals.md) |
| `stderr` `_notice` JSON schema, `om update`, `om agent-skills sync`, `OMACHINE_NO_UPDATE_CHECK` | [`references/updates-and-drift.md`](references/updates-and-drift.md) |
| Fresh local/VPS installation, pairing, initial 4-slot model & extension setup | Load sibling skill `omachine-setup` (`om agent-skills read omachine-setup`) |
| Day-2 models, extensions/MCP, Embodied bodies, cloud skills, diagnostics, chat | Load sibling skill `omachine-ops` (`om agent-skills read omachine-ops`) |

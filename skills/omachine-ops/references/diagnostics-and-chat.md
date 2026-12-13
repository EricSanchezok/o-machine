# Diagnostics, Bots, Events, Traces, Chat & Server Backups

## Live Health & Diagnostic Traces

```sh
# Overview dashboard (also flags om <-> oms version skew)
om status --json

# Read-only host diagnostics (permissions, identity, SQLite, config, extensions)
om host doctor --json

# Recent diagnostic traces (filter by kind prefix such as oracle., hook., foreground.)
om trace list --limit 30 --json
om trace list --kind oracle. --limit 20 --json

# Token consumption and estimated USD usage
om usage --json
om usage --list --limit 20 --json
```

## Immutable Timeline Events (`om events`)

Inspect or search `foreground`, `channel` (current device), `channel:<source_id>`, or `bot:<bot_id>`:

```sh
om events list --timeline foreground --limit 30 --json
om events search "error" --timeline foreground --limit 25 --json
om events get 100 --timeline foreground --around 3 --json
```

## Specialist Bots (`om bot`)

Inspect running or sleeping specialist Bots, send direct messages, or stream live activity (`om bot --help` for `spawn`/`patch` flags):

```sh
om bot list --json
om bot inspect bot-01 --json
om bot stop bot-01 --json
```

Always confirm with the user before `om bot close <bot-id>` (permanent archive).

## One-Shot Prompts & Interactive Chat

- Use `om ask` for non-interactive agent/script turns (`--json` returns structured reply on `stdout`, `--show-thinking` streams internal activity to `stderr`, `--attach <file>` uploads multimodal files via `POST /v1/blobs`):

```sh
om ask "Summarize active scheduled jobs." --json
om ask "Analyze this log" --attach /tmp/error.log --json
```

- Reserve `om chat` for interactive human TTY sessions.

## Server Backup & Restore (`oms`)

Executed on the server host (or inside the `oms` container):

```sh
# Safe online hot backup while `oms serve` is running (`0600` `.tar.gz`)
oms backup --help

# Offline verified restore (requires stopping `oms` and explicit user confirmation)
oms restore --help
```

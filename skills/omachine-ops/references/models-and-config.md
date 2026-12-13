# Models, Runtime Config, Prompt Slots & Context Compaction

## LLM Providers & Failover Routes

All provider credentials are encrypted server-side in `oracle.vault` and hot-reload without restarting `oms`.

```sh
# Inspect catalog & existing providers
om model catalog providers --json
om model catalog models openai --json
om model provider list --json
om model provider inspect deepseek --json

# Add or hot-update a provider (prefer --api-key-stdin for secrets)
printf '%s' "$OPENAI_API_KEY" | om model provider add openai --api-key-stdin --json

# Probe a saved model/route or unsaved draft config (see `om model probe --help`)
om model probe deepseek/deepseek-chat --json

# Manage ordered failover route aliases
om model route list --json
om model route set smart --target anthropic/claude-sonnet-4-5 --target deepseek/deepseek-chat --json
```

## Live Runtime Config (`om config`)

O-Machine supports 4 symmetric model slots (`default`, `bot`, `utility`, `arbiter`) with independent `reasoning_effort` (`off | low | medium | high | max`) plus concurrency and compaction guardrails. Check `om config patch --help` for every patchable flag.

```sh
om config show --json
om config patch --utility-model deepseek/deepseek-chat --utility-reasoning-effort low --json
om config patch --max-concurrent-trajectories 4 --json
```

Use `--clear-bot-model`, `--clear-utility-model`, `--clear-arbiter-model`, or `--clear-*-reasoning-effort` to restore fallback inheritance cleanly.

## Static Prompt Slots (`Zone 0C` / `Zone B0D`)

Manage persistent system-prompt slots scoped to `foreground`, `bot`, or `both`:

```sh
om slot list --json
om slot set persona --file persona.md --exposure both --json
om slot delete persona --json
```

## Timeline Context & Compaction

Inspect token occupancy, static `TurnSurface`, active channels, or trigger turn-boundary compaction:

```sh
om timeline context --timeline foreground --json
om timeline surface --timeline foreground --json
om timeline channels --json
om timeline compact --timeline foreground --keep-recent 6 --json
```

# Initial Model & Extension Configuration

After `om status --json` succeeds, configure at least one LLM provider, bind the 4 logical model slots, and install desired extensions. Everything hot-reloads without restarting `oms`.

## 1. Discover & Add an LLM Provider

Inspect the server's built-in `models.dev` catalog to confirm canonical provider IDs and model names:

```sh
om model catalog providers --query deepseek --json
om model catalog models deepseek --json
```

Add the provider securely via `stdin` (protocol and base URL auto-fill from the catalog when omitted; pass `--protocol` / `--base-url` for custom OpenAI-compatible gateways):

```sh
printf '%s' "$DEEPSEEK_API_KEY" | om model provider add deepseek --api-key-stdin --json
```

Verify live upstream connectivity before routing traffic:

```sh
om model probe deepseek/deepseek-chat --json
```

## 2. Configure the 4 Logical Model Slots & Reasoning Efforts

O-Machine exposes 4 symmetric model slots with automatic fallback (`arbiter` -> `utility` -> `default`; `bot` -> `default`):

- `default_model` + `default_reasoning_effort`: Primary Foreground reasoning.
- `bot_model` + `bot_reasoning_effort`: Specialist Bots (inherits `default_model` when unset).
- `utility_model` + `utility_reasoning_effort`: Compaction, memory extraction, and lightweight extension inference.
- `arbiter_model` + `arbiter_reasoning_effort`: Concurrent Foreground Tier-2 commutativity arbitration.

Example configuring DeepSeek across all 4 slots (deep reasoning for Foreground/Bots, fast low-effort for utility/arbiter):

```sh
om config patch \
  --default-model deepseek/deepseek-chat \
  --default-reasoning-effort max \
  --bot-model deepseek/deepseek-chat \
  --bot-reasoning-effort max \
  --utility-model deepseek/deepseek-chat \
  --utility-reasoning-effort low \
  --arbiter-model deepseek/deepseek-chat \
  --arbiter-reasoning-effort low \
  --json
```

Optional failover routes (tried in order on transient upstream errors):

```sh
om model route set primary --target deepseek/deepseek-chat --target openai/gpt-4o --json
om config patch --default-model primary --json
```

Inspect active config:

```sh
om config show --json
```

## 3. Search, Install & Configure Core Extensions

Search the official signed extension registry:

```sh
om ext search --json
```

Install desired extensions (`-y` skips interactive TTY prompts; permission escalations still require explicit flags):

```sh
om ext install memory -y --json
om ext install todo -y --json
om ext install scheduler -y --json
om ext install mcp -y --json
om ext install workspace -y --json
```

Check runtime states (`Running`, `NeedsConfig`, `NeedsDependencies`):

```sh
om ext list --json
```

If an extension reports `NeedsConfig` (or to tune optional runtime defaults), inspect its declared schema and apply keys (`--secret-stdin` for secret fields):

```sh
om ext config workspace show --json
om ext config workspace set mirror_mode=auto --json
om ext config workspace test --json
```

When `scheduler` is installed on a UTC cloud VPS, configure the user's explicit IANA timezone so wall-clock cron expressions and quiet hours match their local time:

```sh
om ext config scheduler set default_timezone=Asia/Shanghai --json
om scheduler status --json
```

## 4. Smoke-Test End-to-End

```sh
om status --json
om host doctor --json
om ask "Reply with OK and confirm which capabilities you currently see." --json
```

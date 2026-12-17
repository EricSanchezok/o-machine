# Security, Secret Handling & Confirmation Rules

## Zero-Leak Secret Handling

Never place plaintext API keys, bearer tokens, or recovery keys into shell history, command-line arguments visible via `ps`, committed files, or chat replies when safer channels exist:

- **LLM provider API keys**: Prefer `--api-key-stdin` over `--api-key`:

```sh
printf '%s' "$DEEPSEEK_API_KEY" | om model provider add deepseek --api-key-stdin --json
```

- **Extension config secrets** (`secret = true` fields declared in `extension.toml`): Prefer `--secret-stdin <KEY>` or `--secret-file <KEY>=<PATH>`:

```sh
printf '%s' "$LIVEKIT_API_SECRET" | om ext config realtime set --secret-stdin api_secret --json
```

- **Embodied Cerebellum & Body secrets**: Prefer `--api-key-env <VAR>` for Cerebellums (`om embodied cerebellum add --help`) and `--secret-env-stdin` / `--secret-env-file` for `stdio` Bodies (`om embodied body add --help`).
- **Stateless CLI auth**: Pass bearer tokens via `OMACHINE_TOKEN` environment variable rather than `--token <value>`.
- **Never read `.env` or secret files indiscriminately**: Only ask the user for the minimum credential required, or instruct them to export it in their shell / secret manager (e.g., Doppler, 1Password, systemd `EnvironmentFile`).
- **Transport safety**: Never add `--allow-insecure-http` for non-loopback endpoints unless the user explicitly acknowledges transmitting bearer tokens over plaintext HTTP/WS.

## Action Confirmation Matrix

| Risk Tier | Examples | Required Agent Behavior |
|---|---|---|
| **Read-only** | `om status`, `om config show`, `om ext list`, `om ext search`, `om host doctor`, `om control list/inspect`, `om update --check`, `om agent-skills status` | Execute freely without interrupting the user. |
| **Safe additive / reversible config** | `om pair join`, `om model provider add`, `om model route set`, `om config patch`, `om ext config <id> set`, `om agent-skills sync` | State what you are configuring clearly; proceed if directly requested by the user. |
| **High-risk / destructive / trust escalation** | `om ext install --allow-unsigned`, `om ext install --approve-permissions`, `om ext trust add`, `om ext remove`, `om token revoke`, `om pair revoke`, `om bot close`, `om skill delete`, `om slot delete`, `oms restore`, `om update`, restarting `oms` | **Stop and ask explicit user confirmation first**, naming the target `--machine`, affected resource, and expected impact (e.g., active bot interruption or trust change). |

## Permission Escalation Hygiene

When installing or upgrading an extension (`om ext install <pkg>` or `--replace`), inspect the manifest/permissions first (`om ext inspect <id> --json`). Never pass `--allow-unsigned` or `--approve-permissions` silently to bypass verification failures; explain the exact signature or permission diff to the user and get explicit sign-off.

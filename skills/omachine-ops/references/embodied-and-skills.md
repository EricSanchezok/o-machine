# Embodied Extension & Cloud vs Local Skills

## Embodied Extension (`om embodied`)

When the `embodied` extension is installed, `om embodied ...` manages remote System-1 Cerebellum API endpoints, external Body Adapters (`stdio` / `forward-ws` / `reverse-ws`), safety locks, and live sessions. Run `om embodied --help`, `om embodied cerebellum --help`, or `om embodied body --help` for complete flags.

```sh
# Health & live status
om embodied status --json
om embodied doctor --json

# Discover supported Cerebellum protocols and OpenRouter decision models
om embodied cerebellum catalog --json
om embodied cerebellum models --query claude --json
om embodied cerebellum list --json

# Test an unsaved draft Cerebellum without persisting (prefer --api-key-env)
om embodied cerebellum test --draft --protocol openrouter-decisions \
  --model anthropic/claude-sonnet-4-5 --api-key-env OPENROUTER_API_KEY --json

# Inspect and manage Body Adapters & sessions
om embodied body list --json
om embodied session list --json
```

For `stdio` Body Adapters that require secret environment variables (such as game passwords or device tokens), pass credentials via `--secret-env-stdin` or `--secret-env-file` (`om embodied body add --help`) so they are stored encrypted in the server vault rather than plaintext args.

## Disambiguation: `om skill` vs `om agent-skills`

Never confuse these two separate subsystems:

| Command | Target | Purpose |
|---|---|---|
| `om skill ...` | **Remote `oms` server** (`SkillRegistry`) | Cloud-authoritative skills read by O-Machine's own Foreground and specialist Bots via `read_skill`. |
| `om agent-skills ...` | **Local workstation** (`~/.claude`, `~/.codex`, `~/.agents`, `~/.cursor`, `~/.gemini`) | Bundled operational skills teaching external AI coding agents how to operate `om` and `oms`. |

Manage cloud-authoritative skills on `oms`:

```sh
om skill list --json
om skill inspect my-skill --content --json
om skill install ./path/to/skill-dir --json
om skill delete my-skill --json
```

Manage local external coding-agent skills:

```sh
om agent-skills status --json
om agent-skills sync --json
```

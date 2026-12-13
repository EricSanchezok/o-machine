# Output Contract, Multi-Machine Targeting & Live Introspection

## Structured Output (`--json`)

Every `om` subcommand accepts the global `--json` flag (before or after the subcommand) and prints valid JSON strictly to `stdout`:

```sh
om status --json
om machine list --json
om config show --json
om ext list --json
```

- **Success contract**: Exit code `0` indicates success. `stdout` contains solely the command's JSON payload.
- **Notice channel**: Update availability, local skill drift, and client/server version skew notices are written strictly to **`stderr`** so piping `om ... --json | jq ...` never breaks.
- **Disable colors in human output**: Set `NO_COLOR=1` if human-readable tables must be captured cleanly.

## Targeting a Specific O-Machine Server

`om` resolves its target in strict priority order:

1. Stateless ad-hoc flags / env: `--endpoint <https-url>` + `OMACHINE_TOKEN` (never pass raw tokens in `--token` when env is available).
2. Explicit paired profile: `--machine <alias>` (or `-m <alias>` / `OMACHINE_MACHINE`).
3. Active default profile in `~/.o-machine/machines.toml`.

Inspect or switch local paired profiles without touching any remote server:

```sh
om machine list --json
om machine use prod
```

Check every environment variable supported by `om` (values of sensitive vars are redacted automatically):

```sh
om config env --json
```

## Live Introspection Over Static Memory

O-Machine's Control Plane and mounted extensions are self-describing at runtime. Always discover live capabilities before composing raw RPCs or companion CLI calls:

```sh
# 1. Discover built-in CLI syntax
om --help
om model provider add --help

# 2. Discover online Control Plane namespaces (kernel + host + extensions)
om control list --json
om control list --scope extensions --json

# 3. Inspect exact RPC actions and JSON input schemas for one namespace
om control inspect timeline --json
om control inspect oracle --json

# 4. Invoke any Control Plane RPC directly when no dedicated subcommand exists
om control call host.doctor '{}' --json

# 5. Discover companion extension CLI commands (dispatched via om <ext> ...)
om mcp --help
om embodied --help
```

Companion CLIs (`om-<ext>`) are cached per-machine under `~/.o-machine/extensions/cache/` when extensions are installed via `om ext install`. If a companion CLI is missing locally, run `om ext list --json` and inspect live Control Plane actions via `om control inspect <namespace> --json`.

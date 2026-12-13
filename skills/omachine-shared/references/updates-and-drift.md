# Updates, Local Agent Skills & Drift Notices

## How Drift Detection Works

`om` performs lightweight, non-blocking drift checks and prints notices strictly to **`stderr`** so `stdout` JSON remains 100% parseable:

1. **CLI release check (`update_available`)**: Reads `<cli-dir>/update-check.json` locally (`0ms`) and refreshes in the background at most once every 24 hours from GitHub Releases (pre-release `om` binaries automatically track pre-releases; stable binaries track stable releases).
2. **Local agent skills drift (`skills_outdated`)**: Compares `env!("CARGO_PKG_VERSION")` against `<cli-dir>/agent-skills.stamp` written by `om agent-skills sync`. If `om` was upgraded without refreshing installed skills, `om` warns immediately.
3. **Client/server version skew (`server_version_skew`)**: When `om status` observes that the connected `oms` server version differs from the local `om` binary, `om` displays a warning badge and emits a `stderr` notice.

## `stderr` `_notice` Contract (`--json` Mode)

When `--json` is active, each drift notice is emitted on `stderr` as a single self-contained JSON line:

```json
{"_notice":{"kind":"update_available","current_version":"0.1.0-alpha.6","latest_version":"0.1.0-alpha.7","channel":"prerelease","action":"Run `om update`"}}
```

```json
{"_notice":{"kind":"skills_outdated","cli_version":"0.1.0-alpha.7","stamped_version":"0.1.0-alpha.6","action":"Run `om agent-skills sync`"}}
```

```json
{"_notice":{"kind":"server_version_skew","cli_version":"0.1.0-alpha.7","server_version":"0.1.0-alpha.6","action":"Upgrade oms or om so versions match"}}
```

## Agent Response Rules

- **`skills_outdated`**: Safe to resolve immediately with `om agent-skills sync --json` (or mention it and sync once the current read finishes).
- **`update_available`**: Inform the user that a newer `om` release is available and ask before running `om update` (replacing a local executable requires explicit user consent).
- **`server_version_skew`**: Inform the user of the client/server version mismatch; do not restart or upgrade remote `oms` without confirmation.

## Commands & Opt-Out

```sh
# Check for newer om releases without modifying binaries
om update --check --json

# Check including pre-release channel and connected server skew
om update --check --prerelease --check-server --json

# Self-update om (SHA-256 verified against SHA256SUMS) and auto-sync local agent skills
om update

# Inspect or refresh bundled local agent skills directly
om agent-skills status --json
om agent-skills sync --json
om agent-skills list --json
om agent-skills read omachine-shared
```

To silence background checks and `stderr` notices in CI or strict shell pipelines:

```sh
export OMACHINE_NO_UPDATE_CHECK=1
```

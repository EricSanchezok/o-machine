#!/usr/bin/env bash
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
#
# Cloud-agnostic guided setup and bootstrap script for O-Machine Server (`oms`).
# Works identically across Alibaba Cloud ECS, AWS EC2, Hetzner, DigitalOcean,
# Tencent/Huawei Cloud, and self-hosted Linux/macOS hosts (amd64 & arm64).

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
MANAGED_HEADER="# Managed by deploy/setup.sh"

# Defaults (unset flags prompt interactively unless --non-interactive is set)
PRESET=""
EXPOSURE=""
DOMAIN=""
PUBLIC_IP=""
ENDPOINT=""
MODE=""
CHANNEL=""
HOST_TZ=""
WORKSPACE_FLAVOR=""
APT_MIRROR=""
DEPLOY_DIR="$SCRIPT_DIR"
NON_INTERACTIVE=0
DRY_RUN=0
SKIP_START=0
WIPE_RECOVERY_KEY=0
FORCE=0
HEALTH_TIMEOUT_SECS=90

usage() {
  cat <<'EOF'
Usage: deploy/setup.sh [OPTIONS]

Cloud-agnostic guided setup for O-Machine Server (`oms`) with Docker Compose v2.
Generates idempotent sidecar secrets (`0400`, UID/GID `10001` on Linux), writes
`deploy/.env` (`0600`, backing up any prior `.env`), composes multi-sidecar
presets cleanly, starts the stack, and guides first-boot recovery key & pairing.

Options:
  --preset <minimal|standard|browser|full>
        Deployment preset:
          minimal  - oms core only (zero bundled extensions)
          standard - oms + isolated workspace sidecar (`oms-workspace`)
          browser  - oms + isolated Chromium sidecar (`oms-browser`)
          full     - oms + both workspace and browser sidecars
  --exposure <tls|ip-tls|tailscale|local>
        Network exposure mode:
          tls       - public domain Auto-HTTPS via Caddy + Let's Encrypt (ports 80/443)
          ip-tls    - zero-domain public IP Auto-HTTPS via Caddy + Let's Encrypt shortlived cert (ports 80/443)
          tailscale - private HTTPS via `tailscale serve` (no public ports)
          local     - localhost bind only (`127.0.0.1:8080`)
  --domain <FQDN>
        Public domain name for `--exposure tls` (e.g. `om.example.com`).
  --ip <PUBLIC_IP>
        Public IPv4/IPv6 address for `--exposure ip-tls` (auto-detected if omitted).
  --endpoint <URL>
        Explicit `OMACHINE_ADVERTISED_ENDPOINTS` URL (e.g. `https://om.tailnet.ts.net`).
  --mode <pull|build>
        Image provisioning mode: `pull` prebuilt GHCR images or `build` from checkout.
  --channel <stable|edge>
        Container image release channel for `--mode pull`: `stable` (`:latest`, default) or `edge` (`:edge` pre-releases).
  --tz <IANA_TZ>
        Container timezone written as `TZ` in `deploy/.env` (e.g. `Asia/Shanghai`, `America/Los_Angeles`; auto-detected from host if omitted).
  --workspace-flavor <latest|slim>
        Workspace sidecar image flavor for `standard`/`full` (default: `latest`).
  --apt-mirror <HOST>
        Optional Debian APT mirror host for `--mode build` (e.g. `mirrors.aliyun.com`).
  --deploy-dir <DIR>
        Target deploy directory containing `docker-compose.yml` (default: script dir).
  --non-interactive
        Disable interactive prompts (uses explicit flags and safe defaults).
  --dry-run
        Show planned changes and generated config without modifying files or Docker.
  --skip-start
        Write secrets, `.env`, and compose override, then exit before Docker pull/build/up.
  --wipe-recovery-key
        Delete `/run/handoff/recovery.key` immediately after displaying it.
  --force
        Allow overwriting a user-authored (unmanaged) `docker-compose.local.yml`.
  -h, --help
        Show this help message and exit.

Examples:
  # Interactive guided setup on any cloud VPS
  ./deploy/setup.sh

  # Zero-domain Standard + Auto-HTTPS using public IP (no domain purchase required)
  ./deploy/setup.sh --preset standard --exposure ip-tls --non-interactive

  # Non-interactive Standard + Auto-HTTPS with custom domain (AWS / Hetzner / DigitalOcean)
  ./deploy/setup.sh --preset standard --exposure tls --domain om.example.com --non-interactive

  # Non-interactive Full (workspace + browser) built from source with Mainland China APT mirror
  ./deploy/setup.sh --preset full --exposure tls --domain om.example.com \
    --mode build --apt-mirror mirrors.aliyun.com --non-interactive
EOF
}

log() {
  printf '[o-machine] %s\n' "$*"
}

warn() {
  printf '[o-machine] WARNING: %s\n' "$*" >&2
}

die() {
  printf '[o-machine] ERROR: %s\n' "$*" >&2
  exit 1
}

require_value() {
  local flag="$1"
  local remaining="$2"
  if [[ "$remaining" -lt 2 ]]; then
    die "Missing value for ${flag}. Run with --help for usage."
  fi
}

parse_args() {
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --preset)
        require_value "$1" "$#"
        PRESET="$2"
        shift 2
        ;;
      --exposure)
        require_value "$1" "$#"
        EXPOSURE="$2"
        shift 2
        ;;
      --domain)
        require_value "$1" "$#"
        DOMAIN="$2"
        shift 2
        ;;
      --ip)
        require_value "$1" "$#"
        PUBLIC_IP="$2"
        shift 2
        ;;
      --endpoint)
        require_value "$1" "$#"
        ENDPOINT="$2"
        shift 2
        ;;
      --mode)
        require_value "$1" "$#"
        MODE="$2"
        shift 2
        ;;
      --channel)
        require_value "$1" "$#"
        CHANNEL="$2"
        shift 2
        ;;
      --tz)
        require_value "$1" "$#"
        HOST_TZ="$2"
        shift 2
        ;;
      --workspace-flavor)
        require_value "$1" "$#"
        WORKSPACE_FLAVOR="$2"
        shift 2
        ;;
      --apt-mirror)
        require_value "$1" "$#"
        APT_MIRROR="$2"
        shift 2
        ;;
      --deploy-dir)
        require_value "$1" "$#"
        DEPLOY_DIR="$2"
        shift 2
        ;;
      --non-interactive)
        NON_INTERACTIVE=1
        shift
        ;;
      --dry-run)
        DRY_RUN=1
        shift
        ;;
      --skip-start)
        SKIP_START=1
        shift
        ;;
      --wipe-recovery-key)
        WIPE_RECOVERY_KEY=1
        shift
        ;;
      --force)
        FORCE=1
        shift
        ;;
      -h|--help)
        usage
        exit 0
        ;;
      *)
        die "Unknown option: $1. Run with --help for usage."
        ;;
    esac
  done
}

detect_public_ip() {
  if ! command -v curl >/dev/null 2>&1; then
    return 0
  fi
  local ip=""
  local svc=""
  for svc in "https://api.ipify.org" "https://ifconfig.me/ip" "https://icanhazip.com"; do
    ip="$(curl -4fsS --max-time 5 "$svc" 2>/dev/null | tr -d '[:space:]' || true)"
    if [[ "$ip" =~ ^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
      printf '%s' "$ip"
      return 0
    fi
  done
}

detect_tailscale_dns() {
  if ! command -v tailscale >/dev/null 2>&1; then
    return 0
  fi
  local raw=""
  raw="$(tailscale status --json 2>/dev/null || true)"
  if [[ -z "$raw" ]]; then
    return 0
  fi
  local dns=""
  if command -v jq >/dev/null 2>&1; then
    dns="$(printf '%s' "$raw" | jq -r '.Self.DNSName // empty' 2>/dev/null || true)"
  elif command -v python3 >/dev/null 2>&1; then
    dns="$(printf '%s' "$raw" | python3 -c 'import json,sys; d=json.load(sys.stdin); print((d.get("Self") or {}).get("DNSName",""))' 2>/dev/null || true)"
  fi
  dns="${dns%.}"
  if [[ -n "$dns" ]]; then
    printf 'https://%s' "$dns"
  fi
}

detect_host_timezone() {
  if [[ -n "${TZ:-}" && ! "${TZ}" =~ [[:space:]] ]]; then
    printf '%s' "${TZ}"
    return 0
  fi
  if command -v timedatectl >/dev/null 2>&1; then
    local tz=""
    tz="$(timedatectl show -p Timezone --value 2>/dev/null | tr -d '[:space:]' || true)"
    if [[ -n "$tz" ]]; then
      printf '%s' "$tz"
      return 0
    fi
  fi
  if [[ -f /etc/timezone ]]; then
    local tz=""
    tz="$(tr -d '[:space:]' < /etc/timezone || true)"
    if [[ -n "$tz" ]]; then
      printf '%s' "$tz"
      return 0
    fi
  fi
  if [[ -L /etc/localtime ]]; then
    local target=""
    target="$(readlink /etc/localtime 2>/dev/null || true)"
    if [[ "$target" == *zoneinfo/* ]]; then
      printf '%s' "${target#*zoneinfo/}"
      return 0
    fi
  fi
  printf 'UTC'
}

prompt_missing() {
  if [[ -z "$HOST_TZ" ]]; then
    HOST_TZ="$(detect_host_timezone)"
  fi
  if [[ "$NON_INTERACTIVE" -eq 1 ]]; then
    [[ -n "$PRESET" ]] || PRESET="minimal"
    [[ -n "$EXPOSURE" ]] || EXPOSURE="local"
    [[ -n "$MODE" ]] || MODE="pull"
    [[ -n "$CHANNEL" ]] || CHANNEL="stable"
    [[ -n "$WORKSPACE_FLAVOR" ]] || WORKSPACE_FLAVOR="latest"
    return 0
  fi

  if [[ ! -t 0 ]]; then
    die "Standard input is not a TTY; pass --non-interactive with explicit flags (see --help)."
  fi

  local choice=""
  if [[ -z "$PRESET" ]]; then
    printf '\nSelect deployment preset:\n'
    printf '  1) minimal  - oms core only (install extensions later via om ext install)\n'
    printf '  2) standard - oms + isolated workspace sidecar [default]\n'
    printf '  3) browser  - oms + isolated Chromium browser sidecar\n'
    printf '  4) full     - oms + workspace + browser sidecars\n'
    printf 'Choice [1-4, default 2]: '
    read -r choice
    case "${choice:-2}" in
      1|minimal)  PRESET="minimal" ;;
      2|standard) PRESET="standard" ;;
      3|browser)  PRESET="browser" ;;
      4|full)     PRESET="full" ;;
      *) die "Invalid preset selection: ${choice}" ;;
    esac
  fi

  if [[ -z "$WORKSPACE_FLAVOR" ]]; then
    if [[ "$PRESET" == "standard" || "$PRESET" == "full" ]]; then
      printf '\nSelect workspace sidecar image flavor:\n'
      printf '  1) latest - dev & personal-agent toolchain (python3/uv, node 22, git, rg, tmux) [default]\n'
      printf '  2) slim   - minimal shell + search base\n'
      printf 'Choice [1-2, default 1]: '
      read -r choice
      case "${choice:-1}" in
        1|latest) WORKSPACE_FLAVOR="latest" ;;
        2|slim)   WORKSPACE_FLAVOR="slim" ;;
        *) die "Invalid workspace flavor selection: ${choice}" ;;
      esac
    else
      WORKSPACE_FLAVOR="latest"
    fi
  fi

  if [[ -z "$EXPOSURE" ]]; then
    printf '\nSelect network exposure mode:\n'
    printf '  1) ip-tls    - zero-domain public IP Auto-HTTPS via Caddy + Let'\''s Encrypt (ports 80/443)\n'
    printf '  2) tls       - custom domain Auto-HTTPS via Caddy + Let'\''s Encrypt (ports 80/443) [default]\n'
    printf '  3) tailscale - private HTTPS via Tailscale Serve (zero public ports)\n'
    printf '  4) local     - localhost bind only (127.0.0.1:8080)\n'
    printf 'Choice [1-4, default 2]: '
    read -r choice
    case "${choice:-2}" in
      1|ip-tls)    EXPOSURE="ip-tls" ;;
      2|tls)       EXPOSURE="tls" ;;
      3|tailscale) EXPOSURE="tailscale" ;;
      4|local)     EXPOSURE="local" ;;
      *) die "Invalid exposure selection: ${choice}" ;;
    esac
  fi

  if [[ "$EXPOSURE" == "tls" && -z "$DOMAIN" ]]; then
    printf '\nPublic domain pointing to this host (e.g. om.example.com): '
    read -r DOMAIN
  fi

  if [[ "$EXPOSURE" == "ip-tls" && -z "$PUBLIC_IP" ]]; then
    local detected_ip=""
    detected_ip="$(detect_public_ip)"
    if [[ -n "$detected_ip" ]]; then
      printf '\nPublic IP address for Auto-HTTPS [%s]: ' "$detected_ip"
      read -r choice
      PUBLIC_IP="${choice:-$detected_ip}"
    else
      printf '\nPublic IP address pointing to this host (e.g. 203.0.113.10): '
      read -r PUBLIC_IP
    fi
  fi

  if [[ "$EXPOSURE" == "tailscale" && -z "$ENDPOINT" ]]; then
    local detected_ts=""
    detected_ts="$(detect_tailscale_dns)"
    if [[ -n "$detected_ts" ]]; then
      printf '\nTailscale HTTPS endpoint [%s]: ' "$detected_ts"
      read -r choice
      ENDPOINT="${choice:-$detected_ts}"
    else
      printf '\nTailscale HTTPS endpoint (e.g. https://om.tailnet.ts.net, Enter to skip): '
      read -r ENDPOINT
    fi
  fi

  if [[ -z "$MODE" ]]; then
    printf '\nSelect container image mode:\n'
    printf '  1) pull  - pull prebuilt multi-arch images from GHCR [default]\n'
    printf '  2) build - build images locally from this git checkout\n'
    printf 'Choice [1-2, default 1]: '
    read -r choice
    case "${choice:-1}" in
      1|pull)  MODE="pull" ;;
      2|build) MODE="build" ;;
      *) die "Invalid image mode selection: ${choice}" ;;
    esac
  fi

  if [[ "$MODE" == "build" && -z "$APT_MIRROR" ]]; then
    printf '\nOptional Debian APT mirror host for build (Enter for global upstream, e.g. mirrors.aliyun.com): '
    read -r APT_MIRROR
  fi
  [[ -n "$CHANNEL" ]] || CHANNEL="stable"
}

validate_inputs() {
  if [[ ! -d "$DEPLOY_DIR" ]]; then
    die "Deploy directory does not exist: ${DEPLOY_DIR}"
  fi
  DEPLOY_DIR="$(cd "$DEPLOY_DIR" && pwd)"

  if [[ ! -f "${DEPLOY_DIR}/docker-compose.yml" ]]; then
    die "Missing docker-compose.yml in deploy directory: ${DEPLOY_DIR}"
  fi

  case "$PRESET" in
    minimal|standard|browser|full) ;;
    *) die "Invalid --preset '${PRESET}'. Expected: minimal | standard | browser | full." ;;
  esac

  case "$EXPOSURE" in
    tls|ip-tls|tailscale|local) ;;
    *) die "Invalid --exposure '${EXPOSURE}'. Expected: tls | ip-tls | tailscale | local." ;;
  esac

  case "$MODE" in
    pull|build) ;;
    *) die "Invalid --mode '${MODE}'. Expected: pull | build." ;;
  esac

  case "$CHANNEL" in
    stable|edge) ;;
    *) die "Invalid --channel '${CHANNEL}'. Expected: stable | edge." ;;
  esac

  if [[ -z "$HOST_TZ" || "$HOST_TZ" =~ [[:space:]] ]]; then
    die "Invalid --tz '${HOST_TZ}': pass an IANA timezone name without whitespace (e.g. Asia/Shanghai or UTC)."
  fi

  case "$WORKSPACE_FLAVOR" in
    latest|slim) ;;
    *) die "Invalid --workspace-flavor '${WORKSPACE_FLAVOR}'. Expected: latest | slim." ;;
  esac

  if [[ "$EXPOSURE" == "tls" ]]; then
    if [[ -z "$DOMAIN" ]]; then
      die "--domain <FQDN> is required when --exposure tls is selected."
    fi
    if [[ "$DOMAIN" == *"://"* || "$DOMAIN" == *"/"* || "$DOMAIN" =~ [[:space:]] ]]; then
      die "Invalid --domain '${DOMAIN}': pass a bare hostname/FQDN without scheme or path (e.g. om.example.com)."
    fi
  fi

  if [[ "$EXPOSURE" == "ip-tls" ]]; then
    if [[ -z "$PUBLIC_IP" ]]; then
      PUBLIC_IP="$(detect_public_ip)"
    fi
    if [[ -z "$PUBLIC_IP" ]]; then
      die "--ip <PUBLIC_IP> is required when --exposure ip-tls is selected (auto-detection failed)."
    fi
    if [[ "$PUBLIC_IP" == *"://"* || "$PUBLIC_IP" == *"/"* || "$PUBLIC_IP" =~ [[:space:]] ]]; then
      die "Invalid --ip '${PUBLIC_IP}': pass a bare public IPv4 or IPv6 address (e.g. 203.0.113.10)."
    fi
    case "$PUBLIC_IP" in
      127.*|10.*|192.168.*|172.1[6-9].*|172.2[0-9].*|172.3[0-1].*|169.254.*|::1|fc*|fd*|fe80:*)
        die "Invalid --ip '${PUBLIC_IP}': Let's Encrypt only issues certificates for public IP addresses (use --exposure tailscale or --exposure local for private IPs)."
        ;;
    esac
    [[ -f "${DEPLOY_DIR}/Caddyfile.ip" ]] \
      || die "Missing ${DEPLOY_DIR}/Caddyfile.ip for --exposure ip-tls."
  fi

  if [[ -n "$ENDPOINT" ]]; then
    case "$ENDPOINT" in
      http://*|https://*) ;;
      *) die "Invalid --endpoint '${ENDPOINT}': must begin with http:// or https://." ;;
    esac
    if [[ "$ENDPOINT" =~ [[:space:]] ]]; then
      die "Invalid --endpoint '${ENDPOINT}': whitespace is not allowed."
    fi
  fi

  if [[ -n "$APT_MIRROR" ]]; then
    if [[ "$APT_MIRROR" == *"://"* || "$APT_MIRROR" == *"/"* || "$APT_MIRROR" =~ [[:space:]] ]]; then
      die "Invalid --apt-mirror '${APT_MIRROR}': pass a bare host (e.g. mirrors.aliyun.com)."
    fi
  fi

  if [[ "$PRESET" == "standard" || "$PRESET" == "full" ]]; then
    [[ -f "${DEPLOY_DIR}/docker-compose.standard.yml" ]] \
      || die "Missing ${DEPLOY_DIR}/docker-compose.standard.yml for preset '${PRESET}'."
  fi
  if [[ "$PRESET" == "browser" || "$PRESET" == "full" ]]; then
    [[ -f "${DEPLOY_DIR}/docker-compose.browser.yml" ]] \
      || die "Missing ${DEPLOY_DIR}/docker-compose.browser.yml for preset '${PRESET}'."
  fi
}

check_prerequisites() {
  if [[ "$PRESET" != "minimal" ]]; then
    command -v openssl >/dev/null 2>&1 || die "openssl is required to generate sidecar secrets."
  fi

  if [[ "$DRY_RUN" -eq 0 && "$SKIP_START" -eq 0 ]]; then
    command -v docker >/dev/null 2>&1 || die "docker CLI not found. Install Docker Engine + Compose v2 first."
    docker compose version >/dev/null 2>&1 || die "Docker Compose v2 plugin ('docker compose') is required."
  fi
}

apply_secret_permissions() {
  local secret_path="$1"
  local os_name=""
  os_name="$(uname -s)"

  if [[ "$os_name" == "Linux" ]]; then
    if [[ "$(id -u)" -eq 0 ]]; then
      chown 10001:10001 "$secret_path"
      chmod 0400 "$secret_path"
    elif command -v sudo >/dev/null 2>&1; then
      if [[ "$NON_INTERACTIVE" -eq 1 ]]; then
        if sudo -n chown 10001:10001 "$secret_path" 2>/dev/null && sudo -n chmod 0400 "$secret_path" 2>/dev/null; then
          return 0
        fi
        chmod 0400 "$secret_path"
        warn "Could not run passwordless 'sudo chown 10001:10001 ${secret_path}'. On standalone Linux Docker Engine, run: sudo chown 10001:10001 '${secret_path}' && sudo chmod 0400 '${secret_path}'"
      else
        sudo chown 10001:10001 "$secret_path"
        sudo chmod 0400 "$secret_path"
      fi
    else
      chmod 0400 "$secret_path"
      warn "Not root and 'sudo' unavailable; on standalone Linux Docker Engine, set ownership manually: chown 10001:10001 '${secret_path}' && chmod 0400 '${secret_path}'"
    fi
  else
    chmod 0400 "$secret_path"
    log "Non-Linux host (${os_name}): set ${secret_path} to mode 0400 (Docker Desktop/OrbStack maps bind-mount UID 10001 automatically)."
  fi
}

ensure_secret_file() {
  local name="$1"
  local secrets_dir="${DEPLOY_DIR}/secrets"
  local secret_path="${secrets_dir}/${name}"

  if [[ "$DRY_RUN" -eq 1 ]]; then
    if [[ -s "$secret_path" ]]; then
      log "[dry-run] Would preserve existing secret: ${secret_path}"
    else
      log "[dry-run] Would generate 256-bit secret (0400, UID 10001 on Linux): ${secret_path}"
    fi
    return 0
  fi

  mkdir -p "$secrets_dir"
  chmod 0700 "$secrets_dir"

  if [[ -s "$secret_path" ]]; then
    log "Preserving existing secret: ${secret_path}"
    apply_secret_permissions "$secret_path"
    return 0
  fi

  local tmp_file="${secret_path}.tmp.$$"
  (
    umask 077
    openssl rand -hex 32 > "$tmp_file"
  )
  mv -f "$tmp_file" "$secret_path"
  apply_secret_permissions "$secret_path"
  log "Generated 256-bit secret: ${secret_path}"
}

provision_secrets() {
  case "$PRESET" in
    minimal)
      return 0
      ;;
    standard)
      ensure_secret_file "workspace_token"
      ;;
    browser)
      ensure_secret_file "browser_token"
      ensure_secret_file "browser_master_key"
      ;;
    full)
      ensure_secret_file "workspace_token"
      ensure_secret_file "browser_token"
      ensure_secret_file "browser_master_key"
      ;;
  esac
}

is_managed_local_compose() {
  local path="$1"
  [[ -f "$path" ]] || return 1
  local first_line=""
  IFS= read -r first_line < "$path" || true
  [[ "$first_line" == "${MANAGED_HEADER}"* ]]
}

manage_local_compose() {
  local local_compose="${DEPLOY_DIR}/docker-compose.local.yml"

  if [[ "$PRESET" == "full" ]]; then
    local content
    content="$(cat <<EOF
${MANAGED_HEADER} (preset: full). Do not commit (gitignored).
# Combines workspace + browser \`--external-extension\` flags because Docker Compose
# replaces \`services.oms.command\` arrays across multiple override files.

services:
  oms:
    command:
      - serve
      - --recovery-key-file
      - /run/handoff/recovery.key
      - --external-extension
      - /etc/o-machine/manifests/workspace.toml=/run/secrets/workspace_token
      - --external-extension
      - /etc/o-machine/manifests/browser.toml=/run/secrets/browser_token
EOF
)"
    if [[ -f "$local_compose" ]] && ! is_managed_local_compose "$local_compose" && [[ "$FORCE" -ne 1 ]]; then
      die "Refusing to overwrite unmanaged ${local_compose}. Re-run with --force or merge manually."
    fi
    if [[ "$DRY_RUN" -eq 1 ]]; then
      log "[dry-run] Would write ${local_compose}:"
      printf '%s\n' "$content"
      return 0
    fi
    printf '%s\n' "$content" > "$local_compose"
    log "Wrote multi-sidecar override: ${local_compose}"
  else
    if is_managed_local_compose "$local_compose"; then
      if [[ "$DRY_RUN" -eq 1 ]]; then
        log "[dry-run] Would remove stale managed override: ${local_compose}"
      else
        rm -f "$local_compose"
        log "Removed stale managed override: ${local_compose}"
      fi
    elif [[ -f "$local_compose" ]]; then
      warn "Unmanaged ${local_compose} exists and is not referenced by COMPOSE_FILE for preset '${PRESET}'."
    fi
  fi
}

write_env_file() {
  local compose_file="docker-compose.yml"
  case "$PRESET" in
    minimal)  compose_file="docker-compose.yml" ;;
    standard) compose_file="docker-compose.yml:docker-compose.standard.yml" ;;
    browser)  compose_file="docker-compose.yml:docker-compose.browser.yml" ;;
    full)     compose_file="docker-compose.yml:docker-compose.standard.yml:docker-compose.browser.yml:docker-compose.local.yml" ;;
  esac

  local advertised_endpoint="$ENDPOINT"
  local trusted_proxies=""
  local compose_profiles=""
  local caddyfile_path=""

  case "$EXPOSURE" in
    tls)
      compose_profiles="tls"
      [[ -n "$advertised_endpoint" ]] || advertised_endpoint="https://${DOMAIN}"
      trusted_proxies="172.16.0.0/12,10.0.0.0/8,192.168.0.0/16"
      ;;
    ip-tls)
      compose_profiles="tls"
      caddyfile_path="./Caddyfile.ip"
      if [[ -z "$advertised_endpoint" ]]; then
        if [[ "$PUBLIC_IP" == *:* ]]; then
          advertised_endpoint="https://[${PUBLIC_IP}]"
        else
          advertised_endpoint="https://${PUBLIC_IP}"
        fi
      fi
      trusted_proxies="172.16.0.0/12,10.0.0.0/8,192.168.0.0/16"
      ;;
    tailscale)
      if [[ -z "$advertised_endpoint" ]]; then
        advertised_endpoint="$(detect_tailscale_dns)"
      fi
      trusted_proxies="127.0.0.1/32,::1/128,172.16.0.0/12,10.0.0.0/8,192.168.0.0/16"
      ;;
    local)
      [[ -n "$advertised_endpoint" ]] || advertised_endpoint="http://127.0.0.1:8080"
      ;;
  esac

  local env_content=""
  env_content+="${MANAGED_HEADER} on $(date -u +%Y-%m-%dT%H:%M:%SZ)\n"
  env_content+="# Preset: ${PRESET} | Exposure: ${EXPOSURE} | Mode: ${MODE} | Channel: ${CHANNEL}\n"
  env_content+="COMPOSE_FILE=${compose_file}\n"
  env_content+="TZ=${HOST_TZ}\n"
  if [[ "$CHANNEL" == "edge" ]]; then
    env_content+="OMS_IMAGE=ghcr.io/ericsanchezok/o-machine-server:edge\n"
    if [[ "$PRESET" == "browser" || "$PRESET" == "full" ]]; then
      env_content+="OMS_BROWSER_IMAGE=ghcr.io/ericsanchezok/o-machine-browser:edge\n"
    fi
  fi
  if [[ -n "$compose_profiles" ]]; then
    env_content+="COMPOSE_PROFILES=${compose_profiles}\n"
  fi
  if [[ -n "$caddyfile_path" ]]; then
    env_content+="OMS_CADDYFILE=${caddyfile_path}\n"
  fi
  if [[ "$EXPOSURE" == "tls" ]]; then
    env_content+="OMS_DOMAIN=${DOMAIN}\n"
  fi
  if [[ "$EXPOSURE" == "ip-tls" ]]; then
    env_content+="OMS_PUBLIC_IP=${PUBLIC_IP}\n"
  fi
  if [[ -n "$advertised_endpoint" ]]; then
    env_content+="OMACHINE_ADVERTISED_ENDPOINTS=${advertised_endpoint}\n"
  fi
  if [[ -n "$trusted_proxies" ]]; then
    env_content+="OMACHINE_TRUSTED_PROXIES=${trusted_proxies}\n"
  fi
  if [[ "$PRESET" == "standard" || "$PRESET" == "full" ]]; then
    if [[ "$WORKSPACE_FLAVOR" == "slim" ]]; then
      if [[ "$CHANNEL" == "edge" ]]; then
        env_content+="OMS_WORKSPACE_IMAGE=ghcr.io/ericsanchezok/o-machine-workspace:edge-slim\n"
      else
        env_content+="OMS_WORKSPACE_IMAGE=ghcr.io/ericsanchezok/o-machine-workspace:slim\n"
      fi
      env_content+="OMS_WORKSPACE_TARGET=slim\n"
    elif [[ "$CHANNEL" == "edge" ]]; then
      env_content+="OMS_WORKSPACE_IMAGE=ghcr.io/ericsanchezok/o-machine-workspace:edge\n"
    fi
  fi
  env_content+="\n# Optional LLM provider API keys (recommended: manage remotely via \`om model provider add\`)\n"
  env_content+="# OPENAI_API_KEY=\n"
  env_content+="# ANTHROPIC_API_KEY=\n"
  env_content+="# GEMINI_API_KEY=\n"

  local env_path="${DEPLOY_DIR}/.env"
  if [[ "$DRY_RUN" -eq 1 ]]; then
    log "[dry-run] Would write ${env_path} (mode 0600):"
    printf '%b' "$env_content"
    return 0
  fi

  if [[ -f "$env_path" ]]; then
    local backup_path
    backup_path="${DEPLOY_DIR}/.env.bak.$(date -u +%Y%m%dT%H%M%SZ)"
    (
      umask 077
      cp "$env_path" "$backup_path"
      chmod 0600 "$backup_path"
    )
    log "Backed up existing .env to ${backup_path} (mode 0600)"
  fi

  local tmp_env="${env_path}.tmp.$$"
  (
    umask 077
    printf '%b' "$env_content" > "$tmp_env"
    chmod 0600 "$tmp_env"
  )
  mv -f "$tmp_env" "$env_path"
  log "Wrote ${env_path} (mode 0600)"
}

start_stack() {
  if [[ "$DRY_RUN" -eq 1 ]]; then
    if [[ "$MODE" == "build" ]]; then
      if [[ -n "$APT_MIRROR" ]]; then
        log "[dry-run] Would run: (cd '${DEPLOY_DIR}' && docker compose build --build-arg APT_MIRROR=${APT_MIRROR})"
      else
        log "[dry-run] Would run: (cd '${DEPLOY_DIR}' && docker compose build)"
      fi
    else
      log "[dry-run] Would run: (cd '${DEPLOY_DIR}' && docker compose pull)"
    fi
    log "[dry-run] Would run: (cd '${DEPLOY_DIR}' && docker compose up -d)"
    return 0
  fi

  if [[ "$MODE" == "build" ]]; then
    log "Building container images from local checkout..."
    if [[ -n "$APT_MIRROR" ]]; then
      (cd "$DEPLOY_DIR" && docker compose build --build-arg "APT_MIRROR=${APT_MIRROR}")
    else
      (cd "$DEPLOY_DIR" && docker compose build)
    fi
  else
    log "Pulling prebuilt images from GHCR..."
    if ! (cd "$DEPLOY_DIR" && docker compose pull); then
      die "Failed to pull images (images may not be published yet or GHCR may be unreachable). Re-run with '--mode build' (and optional '--apt-mirror mirrors.aliyun.com')."
    fi
  fi

  log "Starting O-Machine stack..."
  (cd "$DEPLOY_DIR" && docker compose up -d)
}

wait_for_oms_healthy() {
  log "Waiting for oms container healthcheck (timeout ${HEALTH_TIMEOUT_SECS}s)..."
  local cid=""
  local elapsed=0
  local status=""

  while [[ "$elapsed" -lt "$HEALTH_TIMEOUT_SECS" ]]; do
    cid="$(cd "$DEPLOY_DIR" && docker compose ps -q oms 2>/dev/null || true)"
    if [[ -n "$cid" ]]; then
      status="$(docker inspect --format '{{if .State.Health}}{{.State.Health.Status}}{{else}}{{.State.Status}}{{end}}' "$cid" 2>/dev/null || true)"
      case "$status" in
        healthy)
          log "oms is healthy."
          return 0
          ;;
        unhealthy|exited|dead)
          warn "oms entered state '${status}'. Recent logs:"
          (cd "$DEPLOY_DIR" && docker compose logs --tail=40 oms || true) >&2
          die "oms failed to become healthy."
          ;;
      esac
    fi
    sleep 2
    elapsed=$((elapsed + 2))
  done

  warn "Timed out waiting for oms healthcheck (last state: ${status:-unknown}). Recent logs:"
  (cd "$DEPLOY_DIR" && docker compose logs --tail=40 oms || true) >&2
  die "Timed out waiting for oms to become healthy."
}

print_onboarding() {
  local recovery_present=0
  if (cd "$DEPLOY_DIR" && docker compose exec -T oms test -f /run/handoff/recovery.key >/dev/null 2>&1); then
    recovery_present=1
  fi

  if [[ "$recovery_present" -eq 1 ]]; then
    local recovery_key=""
    recovery_key="$(cd "$DEPLOY_DIR" && docker compose exec -T oms cat /run/handoff/recovery.key)"
    printf '\n========================================================================\n'
    printf '  ONE-TIME OFFLINE RECOVERY KEY (SAVE NOW — SHOWN ONCE)\n'
    printf '========================================================================\n'
    printf '%s\n' "$recovery_key"
    printf '========================================================================\n'
    printf 'Store this key offline in a password manager. Anyone with it can\n'
    printf 'recover administrative access to this O-Machine server.\n\n'

    if [[ "$WIPE_RECOVERY_KEY" -eq 1 ]]; then
      (cd "$DEPLOY_DIR" && docker compose exec -T oms rm -f /run/handoff/recovery.key)
      log "Deleted /run/handoff/recovery.key (--wipe-recovery-key)."
    elif [[ "$NON_INTERACTIVE" -eq 0 && -t 0 ]]; then
      local answer=""
      printf 'Have you saved the Recovery Key offline? Delete /run/handoff/recovery.key now? [y/N]: '
      read -r answer
      case "$answer" in
        y|Y|yes|YES)
          (cd "$DEPLOY_DIR" && docker compose exec -T oms rm -f /run/handoff/recovery.key)
          log "Deleted /run/handoff/recovery.key."
          ;;
        *)
          warn "Keeping /run/handoff/recovery.key until you delete it manually:"
          printf '  (cd "%s" && docker compose exec -T oms rm -f /run/handoff/recovery.key)\n' "$DEPLOY_DIR"
          ;;
      esac
    else
      warn "Non-interactive mode kept /run/handoff/recovery.key so automation can capture it."
      printf 'Delete it once saved offline:\n'
      printf '  (cd "%s" && docker compose exec -T oms rm -f /run/handoff/recovery.key)\n' "$DEPLOY_DIR"
    fi
  fi

  local pair_uri=""
  pair_uri="$(
    (cd "$DEPLOY_DIR" && docker compose logs --no-color oms 2>&1) \
      | grep -Eo 'om://p/[^[:space:]"'\'']+' \
      | tail -n 1 \
      || true
  )"

  printf '\n%s\n' '--- Next Steps ---------------------------------------------------------'
  if [[ -n "$pair_uri" ]]; then
    printf '1. Pair your local workstation om CLI (single-use ticket expires in 5m):\n'
    printf '     om pair join "%s"\n' "$pair_uri"
    printf '   (If expired before pairing, mint a fresh ticket: cd "%s" && docker compose restart oms)\n\n' "$DEPLOY_DIR"
  else
    printf '1. Existing volume detected (already paired). Inspect status with:\n'
    printf '     om host doctor\n\n'
  fi

  if [[ "$EXPOSURE" == "tailscale" ]]; then
    printf '   Expose privately over Tailscale Serve (if not already active):\n'
    printf '     tailscale serve --bg http://127.0.0.1:8080\n\n'
  fi

  cat <<'EOF'
2. Configure an LLM provider & default route remotely (API key stored encrypted in oracle.vault):
     printf '%s' '<API_KEY>' | om model provider add <provider> --api-key-stdin --model <model>
     om model route set default --target <provider>/<model>

3. Install recommended starter runtime extensions (optional) and set scheduler timezone:
     for ext in memory scheduler todo mcp; do om ext install "$ext"; done
     om ext config scheduler set default_timezone=<your-IANA-TZ>   # e.g. Asia/Shanghai, America/New_York

4. Schedule daily online backups:
     ./deploy/backup.sh --out-dir ./deploy/backups --keep 7

EOF
  printf '5. Day-2 Compose management (uses deploy/.env COMPOSE_FILE automatically):\n'
  printf '     cd "%s" && docker compose ps\n' "$DEPLOY_DIR"
  printf '     cd "%s" && docker compose logs -f oms\n' "$DEPLOY_DIR"
  printf '%s\n' '------------------------------------------------------------------------'
}

main() {
  parse_args "$@"
  prompt_missing
  validate_inputs
  check_prerequisites

  log "Configuration: preset=${PRESET} exposure=${EXPOSURE} mode=${MODE} channel=${CHANNEL} tz=${HOST_TZ} deploy_dir=${DEPLOY_DIR}"
  provision_secrets
  manage_local_compose
  write_env_file

  if [[ "$SKIP_START" -eq 1 ]]; then
    log "Skipped Docker start (--skip-start). Launch later with: (cd '${DEPLOY_DIR}' && docker compose up -d)"
    exit 0
  fi

  start_stack
  if [[ "$DRY_RUN" -eq 1 ]]; then
    log "[dry-run] Complete. No files or containers were modified."
    exit 0
  fi

  wait_for_oms_healthy
  print_onboarding
}

main "$@"

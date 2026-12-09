#!/usr/bin/env bash
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
#
# Cloud-agnostic online backup and retention script for O-Machine Server (`oms`).
# Supports both Docker Compose (`docker compose exec -T oms oms backup`) and
# bare-metal native (`oms backup`) deployments with optional S3, Alibaba Cloud
# OSS, and rclone offsite synchronization.

set -euo pipefail
umask 077

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

MODE="${OMACHINE_BACKUP_MODE:-auto}"
DEPLOY_DIR="${OMACHINE_BACKUP_DEPLOY_DIR:-$SCRIPT_DIR}"
DATA_DIR="${OMACHINE_DATA_DIR:-}"
OUT_DIR="${OMACHINE_BACKUP_OUT_DIR:-}"
KEEP="${OMACHINE_BACKUP_KEEP:-7}"
INCLUDE_WORKSPACE=0
RUN_DOCTOR=0
S3_URI="${OMACHINE_BACKUP_S3_URI:-}"
OSS_URI="${OMACHINE_BACKUP_OSS_URI:-}"
RCLONE_REMOTE="${OMACHINE_BACKUP_RCLONE_REMOTE:-}"
OMS_BIN="${OMACHINE_BIN:-}"
DRY_RUN=0
TMP_ARCHIVE=""

case "${OMACHINE_BACKUP_INCLUDE_WORKSPACE:-}" in
  1|true|TRUE|yes|YES) INCLUDE_WORKSPACE=1 ;;
esac
case "${OMACHINE_BACKUP_DOCTOR:-}" in
  1|true|TRUE|yes|YES) RUN_DOCTOR=1 ;;
esac

usage() {
  cat <<'EOF'
Usage: deploy/backup.sh [OPTIONS]

Create an online consistent `0600` `.tar.gz` snapshot of O-Machine Server (`oms`),
prune expired local archives (`oms-backup-*.tar.gz` only), and optionally upload
to vendor-neutral offsite storage (S3/R2/MinIO, Alibaba Cloud OSS, or rclone).

Options:
  --mode <auto|docker|native>
        Execution mode (env: OMACHINE_BACKUP_MODE, default: `auto`).
        `auto` uses a running Docker Compose `oms` container when present, else `native`.
  --deploy-dir <DIR>
        Deploy directory for Docker Compose mode (env: OMACHINE_BACKUP_DEPLOY_DIR,
        default: script directory).
  --data-dir <DIR>
        Host data directory for native mode (env: OMACHINE_DATA_DIR).
  --out-dir <DIR>
        Host backup output directory (env: OMACHINE_BACKUP_OUT_DIR, default:
        `<deploy-dir>/backups` in docker mode, `<data-dir>/backups` in native mode).
  --keep <N>
        Number of newest `oms-backup-*.tar.gz` snapshots to keep locally; `0` disables
        pruning (env: OMACHINE_BACKUP_KEEP, default: `7`).
  --include-workspace
        Pass `--include-workspace` to `oms backup` (env: OMACHINE_BACKUP_INCLUDE_WORKSPACE=1).
  --doctor
        Run read-only `oms doctor` preflight before taking the backup
        (env: OMACHINE_BACKUP_DOCTOR=1).
  --s3-uri <s3://bucket/prefix>
        Upload archive via `aws s3 cp` (works with AWS S3, Cloudflare R2, MinIO via
        `AWS_ENDPOINT_URL`; env: OMACHINE_BACKUP_S3_URI).
  --oss-uri <oss://bucket/prefix>
        Upload archive via `ossutil cp` (Alibaba Cloud OSS; env: OMACHINE_BACKUP_OSS_URI).
  --rclone-remote <remote:path>
        Upload archive via `rclone copy` (env: OMACHINE_BACKUP_RCLONE_REMOTE).
  --dry-run
        Print planned commands without creating archives, pruning, or uploading.
  -h, --help
        Show this help message and exit.

Examples:
  # Local Docker backup keeping 7 daily snapshots
  ./deploy/backup.sh --out-dir ./deploy/backups --keep 7

  # Native systemd backup synced to AWS S3 / Cloudflare R2
  ./deploy/backup.sh --mode native --data-dir /var/lib/o-machine \
    --out-dir /var/lib/o-machine/backups --keep 14 --s3-uri s3://my-bucket/o-machine

  # Docker backup synced to Alibaba Cloud OSS
  ./deploy/backup.sh --mode docker --oss-uri oss://my-bucket/o-machine --keep 7
EOF
}

log() {
  printf '[oms-backup] %s\n' "$*"
}

die() {
  printf '[oms-backup] ERROR: %s\n' "$*" >&2
  exit 1
}

cleanup() {
  if [[ -n "$TMP_ARCHIVE" && -f "$TMP_ARCHIVE" ]]; then
    rm -f -- "$TMP_ARCHIVE"
  fi
}
trap cleanup EXIT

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
      --mode)
        require_value "$1" "$#"
        MODE="$2"
        shift 2
        ;;
      --deploy-dir)
        require_value "$1" "$#"
        DEPLOY_DIR="$2"
        shift 2
        ;;
      --data-dir)
        require_value "$1" "$#"
        DATA_DIR="$2"
        shift 2
        ;;
      --out-dir)
        require_value "$1" "$#"
        OUT_DIR="$2"
        shift 2
        ;;
      --keep)
        require_value "$1" "$#"
        KEEP="$2"
        shift 2
        ;;
      --include-workspace)
        INCLUDE_WORKSPACE=1
        shift
        ;;
      --doctor)
        RUN_DOCTOR=1
        shift
        ;;
      --s3-uri)
        require_value "$1" "$#"
        S3_URI="$2"
        shift 2
        ;;
      --oss-uri)
        require_value "$1" "$#"
        OSS_URI="$2"
        shift 2
        ;;
      --rclone-remote)
        require_value "$1" "$#"
        RCLONE_REMOTE="$2"
        shift 2
        ;;
      --dry-run)
        DRY_RUN=1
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

validate_args() {
  case "$MODE" in
    auto|docker|native) ;;
    *) die "Invalid --mode '${MODE}'. Expected: auto | docker | native." ;;
  esac

  if ! [[ "$KEEP" =~ ^[0-9]+$ ]]; then
    die "Invalid --keep '${KEEP}'. Expected a non-negative integer."
  fi

  if [[ -n "$S3_URI" && "$S3_URI" != s3://* ]]; then
    die "Invalid --s3-uri '${S3_URI}'. Must start with s3://."
  fi

  if [[ -n "$OSS_URI" && "$OSS_URI" != oss://* ]]; then
    die "Invalid --oss-uri '${OSS_URI}'. Must start with oss://."
  fi
}

find_oms_bin() {
  if [[ -n "$OMS_BIN" ]]; then
    printf '%s' "$OMS_BIN"
    return 0
  fi
  if command -v oms >/dev/null 2>&1; then
    command -v oms
    return 0
  fi
  if [[ -x "/usr/local/bin/oms" ]]; then
    printf '/usr/local/bin/oms'
    return 0
  fi
  return 1
}

docker_oms_running() {
  [[ -d "$DEPLOY_DIR" && -f "${DEPLOY_DIR}/docker-compose.yml" ]] || return 1
  command -v docker >/dev/null 2>&1 || return 1
  local cid=""
  cid="$(cd "$DEPLOY_DIR" && docker compose ps --status running -q oms 2>/dev/null || true)"
  [[ -n "$cid" ]]
}

resolve_mode() {
  if [[ "$MODE" == "auto" ]]; then
    if docker_oms_running; then
      MODE="docker"
    elif find_oms_bin >/dev/null 2>&1; then
      MODE="native"
    else
      die "Auto-detection failed: no running 'oms' Compose container in '${DEPLOY_DIR}' and no local 'oms' binary found. Pass --mode docker or --mode native explicitly."
    fi
  fi

  if [[ "$MODE" == "docker" ]]; then
    if [[ -d "$DEPLOY_DIR" ]]; then
      DEPLOY_DIR="$(cd "$DEPLOY_DIR" && pwd)"
    else
      die "Deploy directory does not exist: ${DEPLOY_DIR}"
    fi
    [[ -f "${DEPLOY_DIR}/docker-compose.yml" ]] \
      || die "Missing docker-compose.yml in deploy directory: ${DEPLOY_DIR}"
    if [[ "$DRY_RUN" -eq 0 ]]; then
      command -v docker >/dev/null 2>&1 || die "docker CLI not found."
      docker compose version >/dev/null 2>&1 || die "Docker Compose v2 plugin is required."
      docker_oms_running || die "No running 'oms' container found in ${DEPLOY_DIR}."
    fi
    if [[ -z "$OUT_DIR" ]]; then
      OUT_DIR="${DEPLOY_DIR}/backups"
    fi
  else
    if [[ -z "$DATA_DIR" ]]; then
      if [[ -d "/var/lib/o-machine/storage" || -d "/var/lib/o-machine/identity" ]]; then
        DATA_DIR="/var/lib/o-machine"
      else
        DATA_DIR="${HOME}/.o-machine-server"
      fi
    fi
    if [[ -z "$OUT_DIR" ]]; then
      OUT_DIR="${DATA_DIR}/backups"
    fi
    if [[ "$DRY_RUN" -eq 0 ]]; then
      OMS_BIN="$(find_oms_bin)" || die "Could not locate 'oms' binary (checked PATH and /usr/local/bin/oms)."
    else
      OMS_BIN="$(find_oms_bin 2>/dev/null || printf 'oms')"
    fi
  fi
}

run_docker_backup() {
  local archive_name="$1"
  local host_archive="$2"
  local container_archive="/var/lib/o-machine/backups/${archive_name}"
  local extra_flag=""
  if [[ "$INCLUDE_WORKSPACE" -eq 1 ]]; then
    extra_flag=" --include-workspace"
  fi

  if [[ "$DRY_RUN" -eq 1 ]]; then
    if [[ "$RUN_DOCTOR" -eq 1 ]]; then
      log "[dry-run] Would run: (cd '${DEPLOY_DIR}' && docker compose exec -T oms oms doctor)"
    fi
    log "[dry-run] Would run: (cd '${DEPLOY_DIR}' && docker compose exec -T oms oms backup --output '${container_archive}'${extra_flag})"
    log "[dry-run] Would stream archive to '${host_archive}' (mode 0600) and remove '${container_archive}' inside container"
    return 0
  fi

  mkdir -p "$OUT_DIR"
  chmod 0700 "$OUT_DIR"

  if [[ "$RUN_DOCTOR" -eq 1 ]]; then
    log "Running preflight 'oms doctor' inside container..."
    (cd "$DEPLOY_DIR" && docker compose exec -T oms oms doctor)
  fi

  log "Creating online snapshot inside container: ${container_archive}"
  if [[ "$INCLUDE_WORKSPACE" -eq 1 ]]; then
    (cd "$DEPLOY_DIR" && docker compose exec -T oms oms backup --output "$container_archive" --include-workspace)
  else
    (cd "$DEPLOY_DIR" && docker compose exec -T oms oms backup --output "$container_archive")
  fi

  TMP_ARCHIVE="${host_archive}.tmp.$$"
  (cd "$DEPLOY_DIR" && docker compose exec -T oms cat "$container_archive") > "$TMP_ARCHIVE"
  chmod 0600 "$TMP_ARCHIVE"
  [[ -s "$TMP_ARCHIVE" ]] || die "Copied archive is empty: ${TMP_ARCHIVE}"
  mv -f "$TMP_ARCHIVE" "$host_archive"
  TMP_ARCHIVE=""

  (cd "$DEPLOY_DIR" && docker compose exec -T oms rm -f "$container_archive")
  log "Saved host backup archive (0600): ${host_archive}"
}

run_native_backup() {
  local host_archive="$1"
  local extra_flag=""
  if [[ "$INCLUDE_WORKSPACE" -eq 1 ]]; then
    extra_flag=" --include-workspace"
  fi

  if [[ "$DRY_RUN" -eq 1 ]]; then
    if [[ "$RUN_DOCTOR" -eq 1 ]]; then
      log "[dry-run] Would run: '${OMS_BIN}' doctor --data-dir '${DATA_DIR}'"
    fi
    log "[dry-run] Would run: '${OMS_BIN}' backup --data-dir '${DATA_DIR}' --output '${host_archive}'${extra_flag}"
    return 0
  fi

  mkdir -p "$OUT_DIR"
  chmod 0700 "$OUT_DIR"

  if [[ "$RUN_DOCTOR" -eq 1 ]]; then
    log "Running preflight 'oms doctor' on ${DATA_DIR}..."
    "$OMS_BIN" doctor --data-dir "$DATA_DIR"
  fi

  log "Creating online snapshot: ${host_archive}"
  if [[ "$INCLUDE_WORKSPACE" -eq 1 ]]; then
    "$OMS_BIN" backup --data-dir "$DATA_DIR" --output "$host_archive" --include-workspace
  else
    "$OMS_BIN" backup --data-dir "$DATA_DIR" --output "$host_archive"
  fi
  chmod 0600 "$host_archive"
  log "Saved backup archive (0600): ${host_archive}"
}

upload_offsite() {
  local host_archive="$1"
  local archive_name="$2"

  if [[ -n "$S3_URI" ]]; then
    local target="${S3_URI%/}/${archive_name}"
    if [[ "$DRY_RUN" -eq 1 ]]; then
      log "[dry-run] Would run: aws s3 cp '${host_archive}' '${target}'"
    else
      command -v aws >/dev/null 2>&1 || die "'aws' CLI not found for --s3-uri upload."
      log "Uploading to S3-compatible target: ${target}"
      aws s3 cp "$host_archive" "$target"
    fi
  fi

  if [[ -n "$OSS_URI" ]]; then
    local target="${OSS_URI%/}/${archive_name}"
    local oss_bin=""
    if command -v ossutil >/dev/null 2>&1; then
      oss_bin="ossutil"
    elif command -v ossutil64 >/dev/null 2>&1; then
      oss_bin="ossutil64"
    fi
    if [[ "$DRY_RUN" -eq 1 ]]; then
      log "[dry-run] Would run: ${oss_bin:-ossutil} cp '${host_archive}' '${target}'"
    else
      [[ -n "$oss_bin" ]] || die "'ossutil' (or 'ossutil64') CLI not found for --oss-uri upload."
      log "Uploading to Alibaba Cloud OSS: ${target}"
      "$oss_bin" cp "$host_archive" "$target"
    fi
  fi

  if [[ -n "$RCLONE_REMOTE" ]]; then
    local target="${RCLONE_REMOTE%/}/"
    if [[ "$DRY_RUN" -eq 1 ]]; then
      log "[dry-run] Would run: rclone copy '${host_archive}' '${target}'"
    else
      command -v rclone >/dev/null 2>&1 || die "'rclone' CLI not found for --rclone-remote upload."
      log "Uploading via rclone: ${target}"
      rclone copy "$host_archive" "$target"
    fi
  fi
}

prune_backups() {
  if [[ "$KEEP" -eq 0 ]]; then
    log "Retention pruning disabled (--keep 0)."
    return 0
  fi
  if [[ ! -d "$OUT_DIR" ]]; then
    return 0
  fi

  local count=0
  local name=""
  while IFS= read -r name; do
    [[ -n "$name" ]] || continue
    count=$((count + 1))
    if [[ "$count" -gt "$KEEP" ]]; then
      if [[ "$DRY_RUN" -eq 1 ]]; then
        log "[dry-run] Would prune old backup: ${OUT_DIR}/${name}"
      else
        rm -f -- "${OUT_DIR}/${name}"
        log "Pruned old backup: ${OUT_DIR}/${name}"
      fi
    fi
  done < <(
    find "$OUT_DIR" -maxdepth 1 -type f -name 'oms-backup-*.tar.gz' -exec basename {} \; \
      | LC_ALL=C sort -r
  )
}

main() {
  parse_args "$@"
  validate_args
  resolve_mode

  local timestamp=""
  timestamp="$(date -u +%Y%m%dT%H%M%SZ)"
  local archive_name="oms-backup-${timestamp}.tar.gz"
  local host_archive="${OUT_DIR}/${archive_name}"
  if [[ -e "$host_archive" ]]; then
    archive_name="oms-backup-${timestamp}-$$.tar.gz"
    host_archive="${OUT_DIR}/${archive_name}"
  fi

  log "Mode: ${MODE} | Output dir: ${OUT_DIR} | Keep: ${KEEP}"
  if [[ "$MODE" == "docker" ]]; then
    run_docker_backup "$archive_name" "$host_archive"
  else
    run_native_backup "$host_archive"
  fi

  upload_offsite "$host_archive" "$archive_name"
  prune_backups
  log "Done."
}

main "$@"

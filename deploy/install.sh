#!/bin/sh
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
#
# O-Machine zero-toolchain client/server binary installer for Linux & macOS.
# Downloads the official GitHub Release tarball, verifies its SHA-256 against
# SHA256SUMS, and installs `om` (or the `oms` server bundle `oms` + `om` +
# `oms-ext-ops`) into ~/.local/bin.
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/EricSanchezok/o-machine/main/deploy/install.sh | sh
#   curl -fsSL https://raw.githubusercontent.com/EricSanchezok/o-machine/main/deploy/install.sh | sh -s -- --prerelease --sync-skills
#   curl -fsSL https://raw.githubusercontent.com/EricSanchezok/o-machine/main/deploy/install.sh | sh -s -- --version v0.1.0-alpha.7
#   sh deploy/install.sh --version v0.1.0 --bin all --install-dir /usr/local/bin

set -eu

REPO="${OMACHINE_REPO:-EricSanchezok/o-machine}"
VERSION="${OMACHINE_VERSION:-latest}"
PRERELEASE=0
SYNC_SKILLS=0
BIN_SELECTION="om"
INSTALL_DIR="${OMACHINE_INSTALL_DIR:-${HOME}/.local/bin}"

usage() {
  cat <<'EOF'
Usage: install.sh [OPTIONS]

Install prebuilt O-Machine binaries (`om` / `oms`) with SHA-256 verification.

Options:
  --version <latest|vX.Y.Z>  Release tag to install (default: latest stable)
  --prerelease               Resolve the newest published release, including pre-releases (when --version is latest)
  --bin <om|oms|all>         Which binaries to install: om, oms (oms + om + oms-ext-ops), or all (default: om)
  --install-dir <DIR>        Target directory (default: ~/.local/bin)
  --repo <OWNER/REPO>        GitHub repository (default: EricSanchezok/o-machine)
  --sync-skills              Run `om agent-skills sync` after installing `om`
  -h, --help                 Show this help message
EOF
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --version)
      [ "$#" -ge 2 ] || { echo "install.sh: --version requires a value" >&2; exit 2; }
      VERSION="$2"
      shift 2
      ;;
    --prerelease)
      PRERELEASE=1
      shift
      ;;
    --sync-skills)
      SYNC_SKILLS=1
      shift
      ;;
    --bin)
      [ "$#" -ge 2 ] || { echo "install.sh: --bin requires a value" >&2; exit 2; }
      BIN_SELECTION="$2"
      shift 2
      ;;
    --install-dir)
      [ "$#" -ge 2 ] || { echo "install.sh: --install-dir requires a value" >&2; exit 2; }
      INSTALL_DIR="$2"
      shift 2
      ;;
    --repo)
      [ "$#" -ge 2 ] || { echo "install.sh: --repo requires a value" >&2; exit 2; }
      REPO="$2"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "install.sh: unknown option '$1' (run with --help)" >&2
      exit 2
      ;;
  esac
done

case "${BIN_SELECTION}" in
  om|oms|all) ;;
  *)
    echo "install.sh: invalid --bin '${BIN_SELECTION}' (expected om, oms, or all)" >&2
    exit 2
    ;;
esac

require_cmd() {
  if ! command -v "$1" >/dev/null 2>&1; then
    echo "install.sh: required command '$1' not found" >&2
    exit 1
  fi
}

require_cmd curl
require_cmd tar

detect_platform() {
  os_raw="$(uname -s)"
  arch_raw="$(uname -m)"
  case "${os_raw}" in
    Linux)  os="linux" ;;
    Darwin) os="macos" ;;
    *)
      echo "install.sh: unsupported OS '${os_raw}' (supported: Linux, macOS; Windows users download the .zip release)" >&2
      exit 1
      ;;
  esac
  case "${arch_raw}" in
    x86_64|amd64)  arch="x86_64" ;;
    arm64|aarch64) arch="aarch64" ;;
    *)
      echo "install.sh: unsupported CPU architecture '${arch_raw}' (supported: x86_64, aarch64)" >&2
      exit 1
      ;;
  esac
  if [ "${os}" = "macos" ] && [ "${arch}" != "aarch64" ]; then
    echo "install.sh: official macOS binaries target Apple Silicon (macos-aarch64)" >&2
    exit 1
  fi
  printf '%s-%s' "${os}" "${arch}"
}

resolve_release_tag() {
  if [ "${VERSION}" != "latest" ]; then
    case "${VERSION}" in
      v*) printf '%s' "${VERSION}" ;;
      *)  printf 'v%s' "${VERSION}" ;;
    esac
    return
  fi
  if [ "${PRERELEASE}" = "1" ]; then
    atom_url="https://github.com/${REPO}/releases.atom"
    releases_atom="$(curl -fsSL --proto '=https' --tlsv1.2 "${atom_url}")"
    tag="$(printf '%s\n' "${releases_atom}" \
      | sed -n 's|.*/releases/tag/\([^"/?<]*\)".*|\1|p' \
      | head -n 1)"
    case "${tag}" in
      v*) printf '%s' "${tag}" ;;
      *)
        echo "install.sh: failed to resolve latest pre-release tag from '${atom_url}'" >&2
        exit 1
        ;;
    esac
    return
  fi
  resolved_url="$(curl -fsSLI -o /dev/null -w '%{url_effective}' "https://github.com/${REPO}/releases/latest")"
  tag="${resolved_url##*/}"
  case "${tag}" in
    v*) printf '%s' "${tag}" ;;
    *)
      echo "install.sh: failed to resolve latest release tag from '${resolved_url}'" >&2
      exit 1
      ;;
  esac
}

compute_sha256() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    echo "install.sh: neither 'sha256sum' nor 'shasum' is available for integrity verification" >&2
    exit 1
  fi
}

PLATFORM="$(detect_platform)"
TAG="$(resolve_release_tag)"
ARCHIVE="o-machine-core-${TAG}-${PLATFORM}.tar.gz"
BASE_URL="https://github.com/${REPO}/releases/download/${TAG}"

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "${TMP_DIR}"' EXIT INT TERM

echo "Downloading O-Machine ${TAG} (${PLATFORM})..."
curl -fsSL --proto '=https' --tlsv1.2 "${BASE_URL}/SHA256SUMS" -o "${TMP_DIR}/SHA256SUMS"
curl -fsSL --proto '=https' --tlsv1.2 "${BASE_URL}/${ARCHIVE}" -o "${TMP_DIR}/${ARCHIVE}"

EXPECTED_SHA="$(awk -v file="${ARCHIVE}" '$2 == file { print $1 }' "${TMP_DIR}/SHA256SUMS")"
if [ -z "${EXPECTED_SHA}" ]; then
  echo "install.sh: '${ARCHIVE}' not listed in SHA256SUMS" >&2
  exit 1
fi
ACTUAL_SHA="$(compute_sha256 "${TMP_DIR}/${ARCHIVE}")"
if [ "${ACTUAL_SHA}" != "${EXPECTED_SHA}" ]; then
  echo "install.sh: SHA-256 mismatch for ${ARCHIVE} (expected ${EXPECTED_SHA}, got ${ACTUAL_SHA})" >&2
  exit 1
fi
echo "Verified SHA-256 (${ACTUAL_SHA})."

mkdir -p "${TMP_DIR}/extract" "${INSTALL_DIR}"
tar -xzf "${TMP_DIR}/${ARCHIVE}" -C "${TMP_DIR}/extract"

install_one() {
  bin_name="$1"
  src="${TMP_DIR}/extract/${bin_name}"
  if [ ! -f "${src}" ]; then
    echo "install.sh: expected binary '${bin_name}' missing from ${ARCHIVE}" >&2
    exit 1
  fi
  tmp_dst="${INSTALL_DIR}/.${bin_name}.tmp.$$"
  cp "${src}" "${tmp_dst}"
  chmod 0755 "${tmp_dst}"
  mv -f "${tmp_dst}" "${INSTALL_DIR}/${bin_name}"
  echo "Installed ${INSTALL_DIR}/${bin_name} ($("${INSTALL_DIR}/${bin_name}" --version))"
}

case "${BIN_SELECTION}" in
  om)
    install_one om
    ;;
  oms)
    install_one oms
    install_one om
    install_one oms-ext-ops
    ;;
  all)
    install_one om
    install_one oms
    install_one oms-ext-ops
    ;;
esac

if [ "${SYNC_SKILLS}" = "1" ]; then
  if [ -x "${INSTALL_DIR}/om" ]; then
    "${INSTALL_DIR}/om" agent-skills sync
  else
    echo "install.sh: skipping --sync-skills because 'om' was not installed (use --bin om or --bin all)" >&2
  fi
fi

case ":${PATH}:" in
  *":${INSTALL_DIR}:"*) ;;
  *)
    echo "Note: add '${INSTALL_DIR}' to your PATH (e.g. export PATH=\"${INSTALL_DIR}:\$PATH\")."
    ;;
esac

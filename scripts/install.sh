#!/bin/sh
set -eu

REPO="mcilvena/agent-mesh"
BIN_NAME="agent-mesh"
VERSION="${AGENT_MESH_VERSION:-latest}"
INSTALL_DIR="${AGENT_MESH_INSTALL_DIR:-$HOME/.local/bin}"

TMP_DIR=""
TMP_BIN=""

cleanup() {
  if [ -n "${TMP_BIN}" ] && [ -e "${TMP_BIN}" ]; then
    rm -f "${TMP_BIN}"
  fi
  if [ -n "${TMP_DIR}" ] && [ -d "${TMP_DIR}" ]; then
    rm -rf "${TMP_DIR}"
  fi
}

say() {
  printf '%s\n' "$*"
}

err() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

need_cmd() {
  if ! command -v "$1" >/dev/null 2>&1; then
    err "required command '$1' was not found in PATH"
  fi
}

detect_target() {
  os="$(uname -s)"
  arch="$(uname -m)"

  case "${os}" in
    Linux)
      case "${arch}" in
        x86_64 | amd64)
          printf '%s\n' "x86_64-unknown-linux-musl"
          ;;
        aarch64 | arm64)
          printf '%s\n' "aarch64-unknown-linux-musl"
          ;;
        *)
          err "unsupported Linux architecture: ${arch} (supported: x86_64, aarch64)"
          ;;
      esac
      ;;
    Darwin)
      case "${arch}" in
        arm64 | aarch64)
          printf '%s\n' "aarch64-apple-darwin"
          ;;
        x86_64 | amd64)
          printf '%s\n' "x86_64-apple-darwin"
          ;;
        *)
          err "unsupported macOS architecture: ${arch} (supported: arm64, x86_64)"
          ;;
      esac
      ;;
    *)
      err "unsupported operating system: ${os} (supported: Linux, Darwin)"
      ;;
  esac
}

download_file() {
  url="$1"
  dest="$2"

  if command -v curl >/dev/null 2>&1; then
    curl --proto '=https' --tlsv1.2 -fsSL -o "${dest}" "${url}" \
      || err "failed to download ${url}"
  elif command -v wget >/dev/null 2>&1; then
    wget --https-only -q -O "${dest}" "${url}" \
      || err "failed to download ${url}"
  else
    err "either 'curl' or 'wget' is required to download ${BIN_NAME}"
  fi
}

compute_sha256() {
  file_path="$1"

  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "${file_path}" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "${file_path}" | awk '{print $1}'
  else
    err "either 'sha256sum' or 'shasum' is required to verify download checksum"
  fi
}

main() {
  need_cmd uname
  need_cmd mktemp
  need_cmd tar
  need_cmd awk

  target="$(detect_target)"
  archive="${BIN_NAME}-${target}.tar.gz"
  checksum="${archive}.sha256"

  if [ "${VERSION}" = "latest" ]; then
    base_url="https://github.com/${REPO}/releases/latest/download"
    version_label="latest"
  else
    case "${VERSION}" in
      v*) version_tag="${VERSION}" ;;
      *)  version_tag="v${VERSION}" ;;
    esac
    base_url="https://github.com/${REPO}/releases/download/${version_tag}"
    version_label="${version_tag}"
  fi

  archive_url="${base_url}/${archive}"
  checksum_url="${base_url}/${checksum}"

  TMP_DIR="$(mktemp -d)"
  trap cleanup EXIT
  trap 'cleanup; exit 130' INT
  trap 'cleanup; exit 143' TERM

  say "Downloading ${BIN_NAME} (${version_label}, ${target})..."
  download_file "${archive_url}" "${TMP_DIR}/${archive}"
  download_file "${checksum_url}" "${TMP_DIR}/${checksum}"

  expected_sha="$(awk 'NR==1 {print $1}' "${TMP_DIR}/${checksum}")"
  if [ -z "${expected_sha}" ]; then
    err "checksum file ${checksum} was empty or malformed"
  fi

  actual_sha="$(compute_sha256 "${TMP_DIR}/${archive}")"
  if [ "${actual_sha}" != "${expected_sha}" ]; then
    err "SHA-256 verification failed for ${archive} (expected ${expected_sha}, got ${actual_sha})"
  fi
  say "Verified SHA-256: ${actual_sha}"

  tar -xzf "${TMP_DIR}/${archive}" -C "${TMP_DIR}"

  if [ ! -f "${TMP_DIR}/${BIN_NAME}" ]; then
    err "archive ${archive} did not contain expected binary '${BIN_NAME}'"
  fi

  mkdir -p "${INSTALL_DIR}"
  TMP_BIN="${INSTALL_DIR}/.${BIN_NAME}.tmp.$$"
  cp "${TMP_DIR}/${BIN_NAME}" "${TMP_BIN}"
  chmod 755 "${TMP_BIN}"
  mv -f "${TMP_BIN}" "${INSTALL_DIR}/${BIN_NAME}"
  TMP_BIN=""

  say "Installed ${BIN_NAME} to ${INSTALL_DIR}/${BIN_NAME}"
  if installed_ver="$("${INSTALL_DIR}/${BIN_NAME}" --version 2>/dev/null)"; then
    say "Version: ${installed_ver}"
  fi

  case ":${PATH:-}:" in
    *":${INSTALL_DIR}:"*)
      ;;
    *)
      say ""
      say "Note: ${INSTALL_DIR} is not currently in your PATH."
      say "Add it to your shell profile:"
      say "  export PATH=\"${INSTALL_DIR}:\$PATH\""
      ;;
  esac
}

main "$@"

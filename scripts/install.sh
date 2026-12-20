#!/usr/bin/env sh
# Installer for csfmt — native pure-Rust C# formatter, linter, and LSP server.
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/overjt/csfmt/main/scripts/install.sh | sh
#
# Environment variables:
#   CSFMT_VERSION      Release tag to install (default: latest, e.g. v0.1.0)
#   CSFMT_INSTALL_DIR  Destination directory (default: $HOME/.local/bin)

set -eu

REPO_URL="https://github.com/overjt/csfmt"
CSFMT_VERSION="${CSFMT_VERSION:-latest}"
CSFMT_INSTALL_DIR="${CSFMT_INSTALL_DIR:-${HOME}/.local/bin}"

say() {
    printf '%s\n' "$*"
}

err() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

download() {
    _url="$1"
    _dest="$2"
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL --retry 3 -o "$_dest" "$_url"
    elif command -v wget >/dev/null 2>&1; then
        wget -qO "$_dest" "$_url"
    else
        err "neither 'curl' nor 'wget' was found in PATH"
    fi
}

compute_sha256() {
    _file="$1"
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$_file" | awk '{print $1}'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$_file" | awk '{print $1}'
    else
        err "neither 'sha256sum' nor 'shasum' was found in PATH"
    fi
}

detect_target() {
    _uname_s="$(uname -s)"
    _uname_m="$(uname -m)"

    case "$_uname_s" in
        Darwin)
            _os="apple-darwin"
            ;;
        Linux)
            _os="unknown-linux-gnu"
            ;;
        *)
            err "unsupported operating system: ${_uname_s} (supported: Darwin, Linux)"
            ;;
    esac

    case "$_uname_m" in
        x86_64 | amd64)
            _arch="x86_64"
            ;;
        aarch64 | arm64)
            _arch="aarch64"
            ;;
        *)
            err "unsupported architecture: ${_uname_m} (supported: x86_64, aarch64/arm64)"
            ;;
    esac

    TARGET="${_arch}-${_os}"
}

main() {
    command -v tar >/dev/null 2>&1 || err "'tar' is required to extract the release archive"

    detect_target
    ARCHIVE="csfmt-${TARGET}.tar.gz"

    if [ "$CSFMT_VERSION" = "latest" ]; then
        BASE_URL="${REPO_URL}/releases/latest/download"
    else
        case "$CSFMT_VERSION" in
            v*) RELEASE_TAG="$CSFMT_VERSION" ;;
            *) RELEASE_TAG="v${CSFMT_VERSION}" ;;
        esac
        BASE_URL="${REPO_URL}/releases/download/${RELEASE_TAG}"
    fi

    TMP_DIR="$(mktemp -d)"
    trap 'rm -rf "$TMP_DIR"' EXIT INT TERM

    ARCHIVE_PATH="${TMP_DIR}/${ARCHIVE}"
    CHECKSUMS_PATH="${TMP_DIR}/SHA256SUMS.txt"

    say "Downloading ${ARCHIVE} (${CSFMT_VERSION})..."
    download "${BASE_URL}/${ARCHIVE}" "$ARCHIVE_PATH"
    download "${BASE_URL}/SHA256SUMS.txt" "$CHECKSUMS_PATH"

    EXPECTED_SHA="$(awk -v name="$ARCHIVE" '
        {
            file = $2
            sub(/^\*/, "", file)
            if (file == name) {
                print tolower($1)
                exit
            }
        }
    ' "$CHECKSUMS_PATH")"

    [ -n "$EXPECTED_SHA" ] || err "could not find checksum entry for ${ARCHIVE} in SHA256SUMS.txt"

    ACTUAL_SHA="$(compute_sha256 "$ARCHIVE_PATH" | tr 'A-F' 'a-f')"
    if [ "$ACTUAL_SHA" != "$EXPECTED_SHA" ]; then
        err "SHA256 checksum mismatch for ${ARCHIVE} (expected ${EXPECTED_SHA}, got ${ACTUAL_SHA})"
    fi
    say "SHA256 checksum verified."

    EXTRACT_DIR="${TMP_DIR}/extract"
    mkdir -p "$EXTRACT_DIR"
    tar -xzf "$ARCHIVE_PATH" -C "$EXTRACT_DIR"

    if [ -f "${EXTRACT_DIR}/csfmt" ]; then
        BIN_SRC="${EXTRACT_DIR}/csfmt"
    elif [ -f "${EXTRACT_DIR}/csfmt-${TARGET}/csfmt" ]; then
        BIN_SRC="${EXTRACT_DIR}/csfmt-${TARGET}/csfmt"
    else
        BIN_SRC="$(find "$EXTRACT_DIR" -maxdepth 3 -type f -name csfmt | head -n 1)"
    fi

    [ -n "$BIN_SRC" ] && [ -f "$BIN_SRC" ] || err "csfmt binary not found inside ${ARCHIVE}"

    mkdir -p "$CSFMT_INSTALL_DIR"
    INSTALL_PATH="${CSFMT_INSTALL_DIR}/csfmt"
    cp "$BIN_SRC" "$INSTALL_PATH"
    chmod +x "$INSTALL_PATH"

    say "Installed csfmt to ${INSTALL_PATH}"
    if "$INSTALL_PATH" --version >/dev/null 2>&1; then
        "$INSTALL_PATH" --version
    fi

    case ":${PATH:-}:" in
        *":${CSFMT_INSTALL_DIR}:"*)
            ;;
        *)
            say ""
            say "Add ${CSFMT_INSTALL_DIR} to your PATH to run 'csfmt' directly:"
            say "  export PATH=\"${CSFMT_INSTALL_DIR}:\$PATH\""
            ;;
    esac
}

main "$@"

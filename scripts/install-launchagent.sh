#!/usr/bin/env bash
set -euo pipefail

LABEL="com.matoi.chordis-bridge"
PLIST_DIR="${HOME}/Library/LaunchAgents"
PLIST_PATH="${PLIST_DIR}/${LABEL}.plist"
LOG_DIR="${HOME}/Library/Logs"
LOG_PATH="${LOG_DIR}/chordis-bridge.log"
INSTALL_DIR="${HOME}/.local/bin"
BIN_PATH="${INSTALL_DIR}/chordis-bridge"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

CHORD_LAYER_MODE="config" # config | enable | disable
DEBUG_FLAG=0
DO_BUILD=1

usage() {
    cat <<EOF
Usage: $(basename "$0") [OPTIONS]

Build (release) and install chordis-bridge as a macOS LaunchAgent that starts
automatically at login.

Options:
  --enable-chord-layer    Start with Chord Input layer enabled (overrides config.toml)
  --disable-chord-layer   Start with Chord Input layer disabled / default layout (overrides config.toml)
  --follow-config         Follow ~/.config/chordis-bridge/config.toml at startup (default)
  --debug                 Pass --debug to chordis-bridge (logs to ~/Library/Logs/chordis-bridge.log)
  --no-build              Reuse existing target/release/chordis-bridge without running cargo build
  -h, --help              Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --enable-chord-layer)
            CHORD_LAYER_MODE="enable"
            shift
            ;;
        --disable-chord-layer)
            CHORD_LAYER_MODE="disable"
            shift
            ;;
        --follow-config)
            CHORD_LAYER_MODE="config"
            shift
            ;;
        --debug)
            DEBUG_FLAG=1
            shift
            ;;
        --no-build)
            DO_BUILD=0
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "Unknown option: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

if [[ "${DO_BUILD}" -eq 1 ]]; then
    echo "Building chordis-bridge (release)..."
    cargo build --release --manifest-path "${REPO_ROOT}/Cargo.toml"
fi

RELEASE_BIN="${REPO_ROOT}/target/release/chordis-bridge"
if [[ ! -x "${RELEASE_BIN}" ]]; then
    echo "Release binary not found: ${RELEASE_BIN}" >&2
    exit 1
fi

mkdir -p "${INSTALL_DIR}" "${PLIST_DIR}" "${LOG_DIR}"
install -m 755 "${RELEASE_BIN}" "${BIN_PATH}"

EXTRA_ARGS=""
case "${CHORD_LAYER_MODE}" in
    enable)
        EXTRA_ARGS="${EXTRA_ARGS}        <string>--enable-chord-layer</string>"$'\n'
        ;;
    disable)
        EXTRA_ARGS="${EXTRA_ARGS}        <string>--disable-chord-layer</string>"$'\n'
        ;;
    config)
        ;;
esac

if [[ "${DEBUG_FLAG}" -eq 1 ]]; then
    EXTRA_ARGS="${EXTRA_ARGS}        <string>--debug</string>"$'\n'
fi

cat > "${PLIST_PATH}" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>${LABEL}</string>
    <key>ProgramArguments</key>
    <array>
        <string>${BIN_PATH}</string>
        <string>--log-file</string>
        <string>${LOG_PATH}</string>
${EXTRA_ARGS}    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <dict>
        <key>SuccessfulExit</key>
        <false/>
    </dict>
    <key>ProcessType</key>
    <string>Interactive</string>
    <key>LimitLoadToSessionType</key>
    <string>Aqua</string>
    <key>StandardErrorPath</key>
    <string>${LOG_PATH}.stderr</string>
</dict>
</plist>
EOF

plutil -lint "${PLIST_PATH}" >/dev/null

UID_NUM="$(id -u)"
launchctl bootout "gui/${UID_NUM}/${LABEL}" 2>/dev/null || true
for _ in $(seq 1 30); do
    if ! launchctl print "gui/${UID_NUM}/${LABEL}" >/dev/null 2>&1; then
        break
    fi
    sleep 0.1
done
launchctl bootstrap "gui/${UID_NUM}" "${PLIST_PATH}"

echo "Installed and started LaunchAgent: ${LABEL}"
echo "  Binary: ${BIN_PATH}"
echo "  Plist:  ${PLIST_PATH}"
echo "  Mode:   ${CHORD_LAYER_MODE}"
echo "  Log:    ${LOG_PATH}"

#!/usr/bin/env bash
set -euo pipefail

LABEL="com.matoi.chordis-bridge"
PLIST_PATH="${HOME}/Library/LaunchAgents/${LABEL}.plist"
BIN_PATH="${HOME}/.local/bin/chordis-bridge"
REMOVE_BIN=0

usage() {
    cat <<EOF
Usage: $(basename "$0") [--remove-bin]

Stop and remove the chordis-bridge macOS LaunchAgent.

Options:
  --remove-bin    Also remove ~/.local/bin/chordis-bridge
  -h, --help      Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --remove-bin)
            REMOVE_BIN=1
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

UID_NUM="$(id -u)"
launchctl bootout "gui/${UID_NUM}/${LABEL}" 2>/dev/null || true
rm -f "${PLIST_PATH}"
echo "Removed LaunchAgent: ${PLIST_PATH}"

if [[ "${REMOVE_BIN}" -eq 1 ]]; then
    rm -f "${BIN_PATH}"
    echo "Removed binary: ${BIN_PATH}"
fi

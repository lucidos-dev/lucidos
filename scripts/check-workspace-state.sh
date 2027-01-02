#!/usr/bin/env bash
# Check that client state, effects, timers and waits name the workspace or the page.
# usage: check-workspace-state.sh [root] [--all | --files]
#   --all    report the files that are still to sort too
#   --files  print every file with something to sort
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(dirname "$SCRIPT_DIR")"
if [ $# -gt 0 ] && [ "${1#--}" = "$1" ]; then
    ROOT="$1"
    shift
fi
exec node "$SCRIPT_DIR/lib/check_workspace_state.mjs" "$ROOT" "$@"

#!/usr/bin/env bash
#
# Run the Copilot contract suite: what Lucidos's Copilot driver assumes about
# the upstream Copilot CLI runtime, checked against a real executable and a
# loopback mock model server. Offline mode makes no paid or network calls.
#
# Usage:
#   ./scripts/copilot-contract/run.sh --copilot /path/to/copilot
#   COPILOT_CONTRACT_BIN=/path/to/copilot ./scripts/copilot-contract/run.sh
#   ./scripts/copilot-contract/run.sh --copilot /path/to/copilot --live-token-env VAR
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN="${COPILOT_CONTRACT_BIN:-}"
EXTRA_ARGS=()

while [[ $# -gt 0 ]]; do
    case "$1" in
        --copilot)
            [[ $# -ge 2 ]] || { echo "ERROR: --copilot needs a path" >&2; exit 2; }
            BIN="$2"
            shift 2
            ;;
        --live-token-env)
            [[ $# -ge 2 ]] || { echo "ERROR: --live-token-env needs an env name" >&2; exit 2; }
            EXTRA_ARGS+=(--live-token-env "$2")
            shift 2
            ;;
        --live-only)
            EXTRA_ARGS+=(--live-only)
            shift
            ;;
        *)
            echo "ERROR: unknown argument: $1" >&2
            exit 2
            ;;
    esac
done

if [[ -z "$BIN" ]]; then
    echo "ERROR: name the copilot executable with --copilot or COPILOT_CONTRACT_BIN" >&2
    exit 2
fi
if [[ ! -f "$BIN" || ! -x "$BIN" ]]; then
    echo "ERROR: not an executable: $BIN" >&2
    exit 2
fi
case "$BIN" in
    /*) ;;
    *) BIN="$PWD/$BIN" ;;
esac

exec cargo run --locked --manifest-path "$HERE/Cargo.toml" -- --copilot "$BIN" ${EXTRA_ARGS[@]+"${EXTRA_ARGS[@]}"}

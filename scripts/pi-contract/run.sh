#!/usr/bin/env bash
#
# Run the pi contract suite: what Lucidos's Pi driver assumes about an upstream
# pi, checked against a real pi executable and a scripted model endpoint on
# loopback. It makes no paid call and no network call.
#
# Usage:
#   ./scripts/pi-contract/run.sh --pi /path/to/pi/pi
#   PI_CONTRACT_BIN=/path/to/pi/pi ./scripts/pi-contract/run.sh
#
# lucidos-agent-verdicts runs it before recording a verified Pi release.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN="${PI_CONTRACT_BIN:-}"

while [[ $# -gt 0 ]]; do
    case "$1" in
        --pi)
            [[ $# -ge 2 ]] || { echo "ERROR: --pi needs a path" >&2; exit 2; }
            BIN="$2"
            shift 2
            ;;
        *)
            echo "ERROR: unknown argument: $1" >&2
            exit 2
            ;;
    esac
done

if [[ -z "$BIN" ]]; then
    echo "ERROR: name the pi executable with --pi or PI_CONTRACT_BIN" >&2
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
command -v node >/dev/null || { echo "ERROR: node is required" >&2; exit 2; }

PI_CONTRACT_BIN="$BIN" exec node --test --test-concurrency=1 "$HERE/contract.test.mjs"

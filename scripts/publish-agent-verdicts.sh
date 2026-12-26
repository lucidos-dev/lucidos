#!/usr/bin/env bash
# Sign verdicts.json with the dedicated verdict key and upload it to R2.
# Usage:
#   scripts/publish-agent-verdicts.sh --feed <verdicts.json> --key <secret.key>
#       [--pubkey <key.pub>] [--bucket lucidos-updates-agents]
#       [--base-url https://updates.lucidos.dev/coding-agents] [--dry-run]
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
FEED=""
KEY=""
PUBKEY=""
BUCKET="lucidos-updates-agents"
BASE_URL="https://updates.lucidos.dev/coding-agents"
DRY_RUN=false

while [ "$#" -gt 0 ]; do
    case "$1" in
        --feed) FEED="${2:?--feed requires a path}"; shift 2 ;;
        --key) KEY="${2:?--key requires a path}"; shift 2 ;;
        --pubkey) PUBKEY="${2:?--pubkey requires a path}"; shift 2 ;;
        --bucket) BUCKET="${2:?--bucket requires a bucket name}"; shift 2 ;;
        --base-url) BASE_URL="${2:?--base-url requires a URL}"; shift 2 ;;
        --dry-run) DRY_RUN=true; shift ;;
        *)
            echo "Usage: scripts/publish-agent-verdicts.sh --feed <verdicts.json> --key <secret.key> [--pubkey <key.pub>] [--bucket <name>] [--base-url <url>] [--dry-run]" >&2
            exit 2
            ;;
    esac
done

if [ -z "$FEED" ] || [ -z "$KEY" ]; then
    echo "ERROR: --feed and --key are required" >&2
    exit 2
fi
if [ ! -f "$FEED" ] || [ ! -s "$FEED" ]; then
    echo "ERROR: feed file missing or empty: $FEED" >&2
    exit 1
fi
if [ ! -f "$KEY" ]; then
    echo "ERROR: signing key missing: $KEY" >&2
    exit 1
fi

KEY_DIR="$(cd "$(dirname "$KEY")" && pwd -P)"
RESOLVED_KEY="$KEY_DIR/$(basename "$KEY")"
if git -C "$KEY_DIR" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    echo "ERROR: refusing to sign with a key stored inside a git repository: $RESOLVED_KEY" >&2
    exit 1
fi
case "$RESOLVED_KEY" in
    */data/*)
        echo "ERROR: refusing to sign with a key stored inside a workspace data/ tree: $RESOLVED_KEY" >&2
        exit 1
        ;;
esac

if [ -z "$PUBKEY" ]; then
    CANDIDATE="${RESOLVED_KEY%.key}.pub"
    if [ "$CANDIDATE" != "$RESOLVED_KEY" ] && [ -f "$CANDIDATE" ]; then
        PUBKEY="$CANDIDATE"
    elif [ -f "${RESOLVED_KEY}.pub" ]; then
        PUBKEY="${RESOLVED_KEY}.pub"
    fi
fi

command -v minisign >/dev/null 2>&1 || {
    echo "ERROR: minisign is required to sign verdicts.json" >&2
    exit 1
}

python3 - "$FEED" <<'PY'
import json, sys
with open(sys.argv[1], "rb") as fh:
    doc = json.load(fh)
if doc.get("schema") != 1 or not isinstance(doc.get("serial"), int) or doc["serial"] <= 0:
    raise SystemExit("ERROR: feed must have schema=1 and positive integer serial")
if not isinstance(doc.get("agents"), dict):
    raise SystemExit("ERROR: feed must contain an agents object")
PY

SCRATCH="$(mktemp -d "${TMPDIR:-/tmp}/agent-verdicts-pub.XXXXXX")"
trap 'rm -rf "$SCRATCH"' EXIT
SIG="$SCRATCH/verdicts.json.minisig"

# Empty passphrase from /dev/null: the dedicated verdict key is unencrypted (-W).
minisign -S -s "$RESOLVED_KEY" -m "$FEED" -x "$SIG" </dev/null >/dev/null

if [ -n "$PUBKEY" ]; then
    minisign -V -p "$PUBKEY" -m "$FEED" -x "$SIG" >/dev/null
fi

if [ "$DRY_RUN" = true ]; then
    echo "Dry run complete: signed and verified $FEED"
    exit 0
fi

# Upload the signature first, then the feed; clients fail closed if a read splits an update.
python3 "$SCRIPT_DIR/lib/r2_put.py" \
    --bucket "$BUCKET" \
    --key "verdicts.json.minisig" \
    --file "$SIG" \
    --content-type "text/plain; charset=utf-8"

python3 "$SCRIPT_DIR/lib/r2_put.py" \
    --bucket "$BUCKET" \
    --key "verdicts.json" \
    --file "$FEED" \
    --content-type "application/json; charset=utf-8"

BASE_TRIMMED="${BASE_URL%/}"
for attempt in $(seq 1 24); do
    served=true
    for vantage in edge origin; do
        for pair in "verdicts.json:$FEED" "verdicts.json.minisig:$SIG"; do
            name="${pair%%:*}"
            local_file="${pair#*:}"
            url="$BASE_TRIMMED/$name"
            headers=()
            if [ "$vantage" = origin ]; then
                url="$url?cb=$(date +%s)-$attempt"
                headers=(-H 'Cache-Control: no-cache' -H 'Pragma: no-cache')
            fi
            if ! curl --fail --silent --show-error --proto '=https' --max-time 15 \
                "${headers[@]+"${headers[@]}"}" "$url" > "$SCRATCH/$vantage-$name" \
                || ! cmp -s "$local_file" "$SCRATCH/$vantage-$name"; then
                served=false
            fi
        done
    done
    if [ "$served" = true ]; then
        echo "Agent verdicts feed verified at edge and origin: $BASE_TRIMMED/verdicts.json"
        exit 0
    fi
    sleep 5
done

echo "ERROR: agent verdicts feed did not match at both vantages: $BASE_TRIMMED/verdicts.json" >&2
exit 1

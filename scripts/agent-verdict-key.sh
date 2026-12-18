#!/usr/bin/env bash
# Generate or inspect the dedicated minisign key pair for coding-agent verdicts.
# Usage:
#   scripts/agent-verdict-key.sh --out /path/outside/repo/agent-verdicts.key
#   scripts/agent-verdict-key.sh --print-pubkey /path/to/agent-verdicts.pub
set -euo pipefail

OUT=""
PRINT_PUB=""

while [ "$#" -gt 0 ]; do
    case "$1" in
        --out)
            OUT="${2:?--out requires a secret key path}"
            shift 2
            ;;
        --print-pubkey)
            PRINT_PUB="${2:?--print-pubkey requires a public key path}"
            shift 2
            ;;
        *)
            echo "Usage: scripts/agent-verdict-key.sh --out <secret.key> | --print-pubkey <key.pub>" >&2
            exit 2
            ;;
    esac
done

print_pubkey_line() {
    local pub="$1"
    if [ ! -f "$pub" ]; then
        echo "ERROR: public key not found: $pub" >&2
        exit 1
    fi
    local line
    line="$(awk 'NR==2 {print; exit}' "$pub")"
    if [ -z "$line" ]; then
        echo "ERROR: could not read public key line from $pub" >&2
        exit 1
    fi
    printf '%s\n' "$line"
}

if [ -n "$PRINT_PUB" ]; then
    print_pubkey_line "$PRINT_PUB"
    exit 0
fi

if [ -z "$OUT" ]; then
    echo "Usage: scripts/agent-verdict-key.sh --out <secret.key> | --print-pubkey <key.pub>" >&2
    exit 2
fi

case "$OUT" in
    /*) ;;
    *)
        echo "ERROR: --out must be an absolute path outside any repository or workspace data/" >&2
        exit 1
        ;;
esac
case "$OUT" in
    */../*|*/..)
        echo "ERROR: --out must not contain '..' segments: $OUT" >&2
        exit 1
        ;;
    *$'\n'*)
        echo "ERROR: --out must not contain newlines" >&2
        exit 1
        ;;
esac

PARENT="$(dirname "$OUT")"
ANCESTOR="$PARENT"
TAIL=""
while [ ! -e "$ANCESTOR" ]; do
    BASE="$(basename "$ANCESTOR")"
    TAIL="$BASE${TAIL:+/$TAIL}"
    NEXT="$(dirname "$ANCESTOR")"
    if [ "$NEXT" = "$ANCESTOR" ]; then
        break
    fi
    ANCESTOR="$NEXT"
done
if [ ! -d "$ANCESTOR" ]; then
    echo "ERROR: parent path is not a directory: $ANCESTOR" >&2
    exit 1
fi
RESOLVED_ANCESTOR="$(cd "$ANCESTOR" && pwd -P)"
if [ -n "$TAIL" ]; then
    RESOLVED_PARENT="${RESOLVED_ANCESTOR%/}/$TAIL"
else
    RESOLVED_PARENT="$RESOLVED_ANCESTOR"
fi
RESOLVED_OUT="${RESOLVED_PARENT%/}/$(basename "$OUT")"
PUB="${RESOLVED_OUT%.key}.pub"
if [ "$PUB" = "$RESOLVED_OUT" ]; then
    PUB="${RESOLVED_OUT}.pub"
fi

if git -C "$RESOLVED_ANCESTOR" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    echo "ERROR: refusing to create a verdict signing key inside a git repository: $RESOLVED_OUT" >&2
    exit 1
fi
case "$RESOLVED_OUT" in
    */data/*)
        echo "ERROR: refusing to create a verdict signing key inside a workspace data/ tree: $RESOLVED_OUT" >&2
        exit 1
        ;;
esac

if [ -e "$RESOLVED_OUT" ] || [ -e "$PUB" ]; then
    echo "ERROR: key path already exists: $RESOLVED_OUT or $PUB" >&2
    exit 1
fi

command -v minisign >/dev/null 2>&1 || {
    echo "ERROR: minisign is required (install minisign on the verdict server)" >&2
    exit 1
}

# Create every newly created directory atomically with mode 0700 so Linux
# default ACLs never expose group write access, then clear any inherited
# setgid bit without modifying pre-existing ancestors.
umask 077
if [ -n "$TAIL" ]; then
    CUR="${RESOLVED_ANCESTOR%/}"
    REMAIN="$TAIL"
    while [ -n "$REMAIN" ]; do
        case "$REMAIN" in
            */*)
                part="${REMAIN%%/*}"
                REMAIN="${REMAIN#*/}"
                ;;
            *)
                part="$REMAIN"
                REMAIN=""
                ;;
        esac
        if [ -z "$part" ] || [ "$part" = "." ]; then
            continue
        fi
        CUR="$CUR/$part"
        mkdir -m 0700 "$CUR"
        chmod u=rwx,go=,ug-s "$CUR"
    done
fi

# Unencrypted (-W) because the verdict server signs daily without a human present (ADR 0863).
minisign -G -W -s "$RESOLVED_OUT" -p "$PUB" -c "Lucidos coding-agent verdict public key" >/dev/null
chmod 0600 "$RESOLVED_OUT"
chmod 0644 "$PUB"

echo "Secret key: $RESOLVED_OUT (mode 0600)"
echo "Public key file: $PUB"
echo "Bake this line into TRUSTED_KEYS in crates/lucidos-agent-runtime/src/engine/coding_agent_updates/verdicts.rs:"
print_pubkey_line "$PUB"

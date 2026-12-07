#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
SCRATCH="$(mktemp -d "${TMPDIR:-/tmp}/verdict-scripts-test.XXXXXX")"
trap 'rm -rf "$SCRATCH"' EXIT

mode_of() {
    python3 -c 'import os, sys; print(oct(os.stat(sys.argv[1]).st_mode & 0o7777))' "$1"
}

# 1. Key generator refuses a path inside a git repository without mutating permissions or creating dirs.
ROOT_MODE_BEFORE="$(mode_of "$ROOT")"
if "$ROOT/scripts/agent-verdict-key.sh" --out "$ROOT/tmp-bad.key" >/dev/null 2>&1; then
    echo "FAIL: agent-verdict-key.sh allowed a key inside the git repo" >&2
    exit 1
fi
if "$ROOT/scripts/agent-verdict-key.sh" --out "$ROOT/nonexistent-key-dir/tmp-bad.key" >/dev/null 2>&1; then
    echo "FAIL: agent-verdict-key.sh allowed a nested key inside the git repo" >&2
    exit 1
fi
if [ "$(mode_of "$ROOT")" != "$ROOT_MODE_BEFORE" ]; then
    echo "FAIL: agent-verdict-key.sh mutated permissions on $ROOT" >&2
    exit 1
fi
if [ -e "$ROOT/nonexistent-key-dir" ]; then
    echo "FAIL: agent-verdict-key.sh created a directory before refusing" >&2
    exit 1
fi

# 2. Key generator refuses a path inside a workspace data/ directory without mutating it.
mkdir -p "$SCRATCH/ws/data/artifacts"
DATA_MODE_BEFORE="$(mode_of "$SCRATCH/ws/data/artifacts")"
if "$ROOT/scripts/agent-verdict-key.sh" --out "$SCRATCH/ws/data/artifacts/new-dir/verdict.key" >/dev/null 2>&1; then
    echo "FAIL: agent-verdict-key.sh allowed a key inside data/" >&2
    exit 1
fi
if [ "$(mode_of "$SCRATCH/ws/data/artifacts")" != "$DATA_MODE_BEFORE" ]; then
    echo "FAIL: agent-verdict-key.sh mutated permissions on data/artifacts" >&2
    exit 1
fi
if [ -e "$SCRATCH/ws/data/artifacts/new-dir" ]; then
    echo "FAIL: agent-verdict-key.sh created data/artifacts/new-dir before refusing" >&2
    exit 1
fi

# 3. Publisher refuses a key inside a git repository or data/.
FEED="$SCRATCH/verdicts.json"
printf '{"schema":1,"serial":1,"issued_at":"2026-12-05T00:00:00Z","agents":{}}\n' > "$FEED"
touch "$SCRATCH/ws/data/artifacts/fake.key"
if "$ROOT/scripts/publish-agent-verdicts.sh" --feed "$FEED" --key "$SCRATCH/ws/data/artifacts/fake.key" --dry-run >/dev/null 2>&1; then
    echo "FAIL: publish-agent-verdicts.sh allowed a key inside data/" >&2
    exit 1
fi

# 4. --print-pubkey extracts line 2 of a minisign public key file.
PUB="$SCRATCH/test.pub"
printf 'untrusted comment: test\nRWRtestPubKeyLine==\n' > "$PUB"
GOT="$("$ROOT/scripts/agent-verdict-key.sh" --print-pubkey "$PUB")"
if [ "$GOT" != "RWRtestPubKeyLine==" ]; then
    echo "FAIL: expected RWRtestPubKeyLine==, got $GOT" >&2
    exit 1
fi

# 5. Valid generation creates nested key directories with explicit 0700 mode without mutating ancestor.
FAKE_BIN="$SCRATCH/bin"
mkdir -p "$FAKE_BIN"
cat > "$FAKE_BIN/minisign" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
SEC=""
PUB=""
while [ "$#" -gt 0 ]; do
    case "$1" in
        -s) SEC="$2"; shift 2 ;;
        -p) PUB="$2"; shift 2 ;;
        *) shift ;;
    esac
done
printf 'untrusted comment: fake secret\nsecret\n' > "$SEC"
printf 'untrusted comment: fake pub\nRWRfakePubKeyLine==\n' > "$PUB"
EOF
chmod +x "$FAKE_BIN/minisign"

BASE_DIR="$SCRATCH/base"
mkdir -p "$BASE_DIR"
chmod 0755 "$BASE_DIR"
BASE_MODE_BEFORE="$(mode_of "$BASE_DIR")"
PATH="$FAKE_BIN:$PATH" "$ROOT/scripts/agent-verdict-key.sh" --out "$BASE_DIR/keys/nested/verdict.key" >/dev/null
if [ "$(mode_of "$BASE_DIR")" != "$BASE_MODE_BEFORE" ]; then
    echo "FAIL: agent-verdict-key.sh mutated pre-existing ancestor mode" >&2
    exit 1
fi
for created_dir in "$BASE_DIR/keys" "$BASE_DIR/keys/nested"; do
    if [ "$(mode_of "$created_dir")" != "0o700" ]; then
        echo "FAIL: expected 0o700 on $created_dir, got $(mode_of "$created_dir")" >&2
        exit 1
    fi
done
if [ "$(mode_of "$BASE_DIR/keys/nested/verdict.key")" != "0o600" ]; then
    echo "FAIL: expected 0o600 on secret key" >&2
    exit 1
fi
if [ "$(mode_of "$BASE_DIR/keys/nested/verdict.pub")" != "0o644" ]; then
    echo "FAIL: expected 0o644 on public key" >&2
    exit 1
fi

# 6. Key generator rejects embedded newlines in --out even when minisign is available.
NEWLINE_ERR=""
if NEWLINE_ERR="$(PATH="$FAKE_BIN:$PATH" "$ROOT/scripts/agent-verdict-key.sh" --out "$SCRATCH/bad"$'\n'"dir/verdict.key" 2>&1)"; then
    echo "FAIL: agent-verdict-key.sh allowed a newline in --out" >&2
    exit 1
fi
case "$NEWLINE_ERR" in
    *newlines*) ;;
    *)
        echo "FAIL: expected newline rejection error, got: $NEWLINE_ERR" >&2
        exit 1
        ;;
esac
if [ -e "$SCRATCH/bad" ] || [ -e "$SCRATCH/bad"$'\n'"dir" ]; then
    echo "FAIL: agent-verdict-key.sh created a directory for a newline --out path" >&2
    exit 1
fi

echo "PASS: agent verdict scripts custody checks"

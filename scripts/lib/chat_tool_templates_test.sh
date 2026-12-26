#!/bin/bash
# The shipped chat-tool trigger templates post a message that must not repeat.
# Each runs against a stub `lucidos` on PATH, which records its arguments and
# exits with a chosen code. A template must pass `--single-attempt` and fail
# its run on exits 1, 3 and 22, so an unknown outcome never reads as success.
#
# Hermetic: the stub replaces the CLI and `source_thread`, so nothing reaches
# an engine or a chat service.
#
# Run: ./scripts/lib/chat_tool_templates_test.sh
set -u

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TEMPLATES="$SCRIPT_DIR/../../system-knowhow/team-workspace/chat-tool"
WORK="$(mktemp -d -t chat-tool-templates.XXXXXX)"
trap 'rm -rf "$WORK"' EXIT

mkdir -p "$WORK/bin" "$WORK/workspace/data/scripts/team-workspace"
cat > "$WORK/bin/lucidos" << 'STUB'
#!/bin/bash
printf '%s\n' "$@" > "$STUB_ARGS"
exit "$STUB_EXIT"
STUB
chmod +x "$WORK/bin/lucidos"
cat > "$WORK/workspace/data/scripts/team-workspace/source_thread.py" << 'STUB'
def keyed_by(thread_id, source):
    return thread_id, ("C0000", "1700000000.000100")


def shorten(text, limit):
    return (text or "")[:limit]


def thread_url(lucidos_url, thread_id):
    return f"{lucidos_url}/threads/{thread_id}"
STUB

failures=0
fail() {
    echo "FAIL: $*" >&2
    failures=$((failures + 1))
}

run_template() {
    local template="$1" exit_code="$2" payload="$3"
    STUB_ARGS="$WORK/args" STUB_EXIT="$exit_code" \
        PATH="$WORK/bin:$PATH" \
        LUCIDOS_WORKSPACE="$WORK/workspace" \
        TRIGGER_EVENT_THREAD_ID="thread-1" \
        TRIGGER_EVENT_PAYLOAD="$payload" \
        python3 "$TEMPLATES/$template" > /dev/null 2>&1
}

for case in 'outcomes.py|{"text":"Done."}' 'questions.py|{"question":"Ship it?","options":[{"label":"Yes"}]}'; do
    template="${case%%|*}"
    payload="${case#*|}"

    rm -f "$WORK/args"
    if ! run_template "$template" 0 "$payload"; then
        fail "$template failed on exit 0"
    fi
    if [ ! -f "$WORK/args" ]; then
        fail "$template never called lucidos proxy"
        continue
    fi
    grep -qx -- "--single-attempt" "$WORK/args" || fail "$template omits --single-attempt"
    grep -qx -- "POST" "$WORK/args" || fail "$template does not POST"

    for code in 1 3 22; do
        if run_template "$template" "$code" "$payload"; then
            fail "$template succeeded on exit $code"
        fi
    done
done

if [ "$failures" -ne 0 ]; then
    echo "$failures failure(s)" >&2
    exit 1
fi
echo "OK: both chat-tool templates send at most once and fail on 1, 3 and 22."

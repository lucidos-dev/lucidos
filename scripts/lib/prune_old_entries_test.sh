#!/bin/bash
# Runs both writers with real paths in a fixture checkout and no GitHub calls.
set -eu

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BOX="$(mktemp -d)"
trap 'rm -rf -- "$BOX"' EXIT
export FIXTURE_LIB="$SCRIPT_DIR"
mkdir -p "$BOX/scripts/lib"
cp "$SCRIPT_DIR/../e2e-github.sh" "$SCRIPT_DIR/../main-check.sh" "$BOX/scripts/"
cp "$SCRIPT_DIR"/{main_check,e2e_flaky,prune_old_entries,flock}.sh "$BOX/scripts/lib/"
# Only the runner interactions are stubbed. The driver's run-name checks and
# the main check's stdout protocol still run in the real scripts.
cat >"$BOX/scripts/lib/e2e_github.sh" <<'STUB'
source "$FIXTURE_LIB/e2e_github.sh"
e2e_github_preflight() { return 0; }
e2e_github_sweep() { :; }
e2e_github_stop_run() { :; }
e2e_github_record_timings() { :; }
e2e_github_settle_run() {
    E2E_GITHUB_RUN_STATE=success
    E2E_GITHUB_SETTLE_RC=0
    E2E_GITHUB_SETTLE_DOWNLOADED=''
}
STUB
printf 'github_auth() { return 0; }\n' >"$BOX/scripts/lib/github_auth.sh"
touch "$BOX/scripts/lib/e2e.sh"

runs="$BOX/test-results/github"
logs="$BOX/custom logs"
current=20000101-000000-ab01
expired=20000101-000000-ab02
fresh=20000101-000000-ab03
old_log="$logs/20000101-000000-0123456789ab.log"
mkdir -p "$runs/$current" "$runs/$expired" "$runs/$fresh" "$runs/notes" \
    "$logs/20000101-000001-0123456789ab.log" "$BOX/outside"
ln -s "$BOX/outside" "$runs/20000101-000000-ab04"
touch -h -t 200001010000 "$runs/20000101-000000-ab04"
touch "$runs/$current/attached-output" "$runs/$current/e2e-request.json" "$runs/$expired/old-output" "$BOX/outside/keep"
touch -t 200001010000 "$runs/$current" "$runs/$expired" "$runs/notes" \
    "$runs/$fresh/old-child" "$old_log" "$logs/notes.log" "$logs/20000101-000001-0123456789ab.log"
python3 -c 'import os, sys, time; t = time.time() - 14 * 86400 + 300; os.utime(sys.argv[1], (t, t))' "$runs/$fresh"

# Use the copied driver and an overridden log dir, regardless of caller env.
out="$(MAIN_CHECK_E2E_DRIVER="$BOX/scripts/e2e-github.sh" MAIN_CHECK_LOG_DIR="$logs" \
    "$BOX/scripts/main-check.sh" 0123456789abcdef0123456789abcdef01234567 \
    --attach https://github.com/example/project/actions/runs/42 "e2e/$current")"

check() {
    if ! test "$@"; then
        printf 'FAIL: expected %s\n' "$*" >&2
        return 1
    fi
}
check ! -e "$runs/$expired"
check -f "$runs/$current/attached-output"
check -f "$runs/$current/e2e-request.json"
check -f "$runs/$fresh/old-child"
check -d "$runs/notes"
check -L "$runs/20000101-000000-ab04"
check -f "$BOX/outside/keep"
check ! -e "$old_log"
check -f "$logs/notes.log"
check -d "$logs/20000101-000001-0123456789ab.log"
check "$(printf '%s\n' "$out" | wc -l | tr -d ' ')" = 2
check "$(printf '%s\n' "$out" | head -1)" = \
    "main-check run https://github.com/lucidos-dev/lucidos/actions/runs/42 e2e/$current"
verdict="$(printf '%s\n' "$out" | tail -1)"
log="$(python3 -c 'import json, sys; v = json.loads(sys.argv[1]); assert v["verdict"] == "pass"; print(v["log"])' \
    "${verdict#main-check verdict }")"
check -f "$log"

# A sweep cannot reach a directory through a symlink used as its root.
# shellcheck source=scripts/lib/prune_old_entries.sh
source "$SCRIPT_DIR/prune_old_entries.sh"
ln -s "$BOX/outside" "$BOX/alias"
touch -t 200001010000 "$BOX/outside/keep"
prune_old_entries "$BOX/alias" current f '^keep$'
check -f "$BOX/outside/keep"

# A sweep skips while another invocation holds the shared lock (e.g. reattaching).
locked_dir="$BOX/locked-runs"
mkdir -p "$locked_dir/20000101-000000-ab09"
touch -t 200001010000 "$locked_dir/20000101-000000-ab09"
(
    flock_open 8 "$(prune_old_entries_lock_path "$locked_dir")" sh
    prune_old_entries "$locked_dir" current d '^[0-9]{8}-[0-9]{6}-[0-9a-f]+$'
)
check -d "$locked_dir/20000101-000000-ab09"

# An entry whose mtime is refreshed after the initial scan is not removed.
raced_dir="$BOX/raced-runs"
mkdir -p "$raced_dir/20000101-000000-ab10" "$raced_dir/20000101-000000-ab11"
touch -t 200001010000 "$raced_dir/20000101-000000-ab10" "$raced_dir/20000101-000000-ab11"
(
    rm() {
        # Whichever entry is deleted first refreshes the other entry mid-loop.
        if [ "${3:-}" = "./20000101-000000-ab10" ]; then
            touch -cm "./20000101-000000-ab11"
        elif [ "${3:-}" = "./20000101-000000-ab11" ]; then
            touch -cm "./20000101-000000-ab10"
        fi
        command rm "$@"
    }
    prune_old_entries "$raced_dir" current d '^[0-9]{8}-[0-9]{6}-[0-9a-f]+$'
)
# Exactly one of the two entries was deleted; the refreshed one survived.
survivors=0
[ -d "$raced_dir/20000101-000000-ab10" ] && survivors=$((survivors + 1))
[ -d "$raced_dir/20000101-000000-ab11" ] && survivors=$((survivors + 1))
check "$survivors" = 1

# A reattach refreshes its existing run dir even while a sweep holds the exclusive lock.
reattach_id=20000101-000000-ab12
mkdir -p "$runs/$reattach_id"
touch "$runs/$reattach_id/existing-output"
touch -t 200001010000 "$runs/$reattach_id"
(
    flock_open 8 "$(prune_old_entries_lock_path "$runs")" ex
    MAIN_CHECK_E2E_DRIVER="$BOX/scripts/e2e-github.sh" MAIN_CHECK_LOG_DIR="$logs" \
        "$BOX/scripts/main-check.sh" 0123456789abcdef0123456789abcdef01234567 \
        --attach https://github.com/example/project/actions/runs/43 "e2e/$reattach_id" 8>&- >/dev/null &
    attach_pid=$!
    # Wait until the attaching driver refreshes mtime before waiting on the lock.
    for _ in $(seq 1 50); do
        if [ -z "$(find "$runs/$reattach_id" -maxdepth 0 -mmin +20160 2>/dev/null)" ]; then
            break
        fi
        sleep 0.1
    done
    [ -z "$(find "$runs/$reattach_id" -maxdepth 0 -mmin +20160 2>/dev/null)" ] \
        || { kill "$attach_pid" 2>/dev/null || true; exit 1; }
    # Release the exclusive lock by closing fd 8, then let the attach finish.
    exec 8>&-
    wait "$attach_pid"
)
check -f "$runs/$reattach_id/existing-output"

echo 'PASS: both writers prune only expired owned entries and keep the current output'

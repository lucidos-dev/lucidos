#!/usr/bin/env bash
#
# harden-gates.sh: run `/harden`'s cheap gates, the checks every diff runs.
#
#   ./scripts/harden-gates.sh
#   ./scripts/harden-gates.sh round-start <iteration> <full|fast>
#   ./scripts/harden-gates.sh suite-retry <attempt> <full|fast>
#   ./scripts/harden-gates.sh reset-rounds
#   ./scripts/harden-gates.sh extend-budget <n>
#   ./scripts/harden-gates.sh extend-suite-retries <n>
#
# Each gate takes seconds, so `/harden` runs them before it starts the test
# suites and again at Phase 4.5. A failure caught first costs no suite run
# (ADR 0536). harden.md Phase 4.5 says what each gate guards.
#
# The gates run side by side, and only read the tree. Prints one line per gate,
# PASS or FAIL with its log, so one pass shows every failure. Logs:
# .lucidos/harden-gates/ in the checkout (gitignored).
#
# Exit status: 0 every gate passed, 1 any gate failed.

set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(dirname "$SCRIPT_DIR")"
LOGS="$ROOT/.lucidos/harden-gates"
ROUNDS_DIR="$ROOT/.lucidos/harden-rounds"
DEFAULT_ROUND_BUDGET=2
DEFAULT_SUITE_RETRY_BUDGET=3

# One "<name> <command>" line per gate, in harden.md's order.
GATES='em-dash ./scripts/check-em-dashes.sh
prose ./scripts/check-prose.sh
comments ./scripts/check-comments.sh
crate-tiers ./scripts/check-crate-tiers.sh
crate-tiers-fixtures ./scripts/lib/check_crate_tiers_test.sh
crate-size ./scripts/check-crate-size.sh
crate-size-fixtures ./scripts/lib/check_crate_size_test.sh
crate-graph ./scripts/check-crate-graph.sh
crate-graph-fixtures ./scripts/lib/check_crate_graph_test.sh
codegen-inputs ./scripts/check-codegen-inputs.sh
adr ./scripts/check-adrs.sh
context-budget ./scripts/check-context-budget.sh
skills ./scripts/check-skills.sh
skills-fixtures ./scripts/lib/check_skills_test.sh
rules-for-fixtures ./scripts/lib/rules_for_test.sh
prompt-mirror ./scripts/check-prompt-mirror.sh
build-script-paths ./scripts/check-build-script-paths.sh
e2e-workflow ./scripts/check-e2e-workflow.sh
mirror-push-gate ./scripts/mirror-push-gate.sh
mirror-pushers ./scripts/check-mirror-pushers.sh
knowhow-refs ./scripts/check-knowhow-refs.sh
retired-terms ./scripts/check-retired-terms.sh
audit-scans ./scripts/check-audit-scans.sh
knowhow-coupling ./scripts/check-knowhow-coupling.sh
knowhow-coupling-fixtures ./scripts/lib/check_knowhow_coupling_test.sh
audit-fixtures ./scripts/lib/check_audit_scans_test.sh
knowhow-refs-fixtures ./scripts/lib/check_knowhow_refs_test.sh
knowhow-generated-fixtures ./scripts/lib/check_knowhow_generated_test.sh
default-flows ./scripts/check-default-flows.sh
non-rust-guards ./scripts/check-non-rust-guards.sh
non-rust-guards-fixtures ./scripts/lib/check_non_rust_guards_test.sh
workspace-client-contract ./scripts/check-workspace-client-contract.sh
workspace-client-contract-fixtures ./scripts/lib/check_workspace_client_contract_test.sh
retired-terms-fixtures ./scripts/lib/check_retired_terms_test.sh
hooks-registered ./scripts/lib/hooks_registered_test.sh
stage-rules node --test scripts/scoreboard/*.test.mjs
comment-strip ./scripts/comment-strip/run-tests.sh
eval-comments-harness ./scripts/eval-comments/run-tests.sh'

reset_rounds() {
    rm -rf "$ROUNDS_DIR"
}

extend_budget() {
    local n="${1:-}" head=""
    if [[ ! "$n" =~ ^[1-9][0-9]*$ ]]; then
        echo "harden-gates: extend-budget needs a positive integer." >&2
        return 1
    fi
    mkdir -p "$ROUNDS_DIR"
    printf '%s\n' "$n" > "$ROUNDS_DIR/budget"
    if head="$(git -C "$ROOT" rev-parse HEAD 2>/dev/null)"; then
        printf '%s\n' "$head" > "$ROUNDS_DIR/churn-baseline"
    fi
}

extend_suite_retries() {
    local n="${1:-}"
    if [[ ! "$n" =~ ^[1-9][0-9]*$ ]]; then
        echo "harden-gates: extend-suite-retries needs a positive integer." >&2
        return 1
    fi
    mkdir -p "$ROUNDS_DIR"
    printf '%s\n' "$n" > "$ROUNDS_DIR/suite-retry-budget"
}

record_suite_retry() {
    local attempt="${1:-}" tier="${2:-}" head budget last_line
    if [[ ! "$attempt" =~ ^[1-9][0-9]*$ ]] || [[ "$tier" != full && "$tier" != fast ]]; then
        echo "harden-gates: suite-retry needs an attempt and tier (full or fast)." >&2
        return 1
    fi
    head="$(git -C "$ROOT" rev-parse HEAD 2>/dev/null)" || head=""
    mkdir -p "$ROUNDS_DIR"
    if [ -f "$ROUNDS_DIR/suite-retries" ] && [ -n "$head" ]; then
        last_line="$(tail -n 1 "$ROUNDS_DIR/suite-retries" 2>/dev/null || true)"
        if [ "$last_line" = "$attempt $head $tier" ]; then
            return 0
        fi
    fi
    budget="$DEFAULT_SUITE_RETRY_BUDGET"
    if [ -f "$ROUNDS_DIR/suite-retry-budget" ]; then
        budget="$(tr -d '[:space:]' < "$ROUNDS_DIR/suite-retry-budget")"
        [[ "$budget" =~ ^[1-9][0-9]*$ ]] || budget="$DEFAULT_SUITE_RETRY_BUDGET"
    fi
    if [ "$attempt" -gt "$budget" ]; then
        echo "ESCALATE reason=suite-retry-budget attempt=$attempt budget=$budget"
        return 2
    fi
    [ -n "$head" ] && printf '%s %s %s\n' "$attempt" "$head" "$tier" >> "$ROUNDS_DIR/suite-retries"
    return 0
}

harden_non_test_files() {
    local from_sha=$1 to_sha=$2
    git -C "$ROOT" diff --no-renames --name-only "$from_sha" "$to_sha" -- 2>/dev/null \
        | grep -Ev '(^docs/|(_test|_tests)\.rs$|/tests\.rs$|/tests/|/test_|\.(test|spec)\.(ts|tsx|js|jsx|mjs)$|/__tests__/|_test\.(sh|py)$|/fixtures/)' \
        | sort -u || true
}

record_round_start() {
    local iteration="${1:-}" tier="${2:-}" branch head payload budget last_line
    local prev_sha prev_prev_sha baseline_sha delta1 delta2 overlap first_churn
    if [[ ! "$iteration" =~ ^[1-9][0-9]*$ ]] || [[ "$tier" != full && "$tier" != fast ]]; then
        echo "harden-gates: round-start needs an iteration and tier (full or fast)." >&2
        return 1
    fi
    head="$(git -C "$ROOT" rev-parse HEAD 2>/dev/null)" || head=""
    mkdir -p "$ROUNDS_DIR"
    if [ -f "$ROUNDS_DIR/history" ] && [ -n "$head" ]; then
        last_line="$(tail -n 1 "$ROUNDS_DIR/history" 2>/dev/null || true)"
        if [ "$last_line" = "$iteration $head $tier" ]; then
            return 0
        fi
    fi
    budget="$DEFAULT_ROUND_BUDGET"
    if [ -f "$ROUNDS_DIR/budget" ]; then
        budget="$(tr -d '[:space:]' < "$ROUNDS_DIR/budget")"
        [[ "$budget" =~ ^[1-9][0-9]*$ ]] || budget="$DEFAULT_ROUND_BUDGET"
    fi
    if [ "$iteration" -gt "$budget" ]; then
        echo "ESCALATE reason=round-budget iteration=$iteration budget=$budget"
        return 2
    fi
    if [ -n "$head" ] && [ -f "$ROUNDS_DIR/history" ]; then
        baseline_sha=""
        [ -f "$ROUNDS_DIR/churn-baseline" ] && baseline_sha="$(tr -d '[:space:]' < "$ROUNDS_DIR/churn-baseline")"
        prev_sha="$(tail -n 1 "$ROUNDS_DIR/history" | awk '{print $2}')"
        prev_prev_sha="$(tail -n 2 "$ROUNDS_DIR/history" | head -n 1 | awk '{print $2}')"
        if [ "$(wc -l < "$ROUNDS_DIR/history" | tr -d ' ')" -ge 2 ] \
            && [ -n "$prev_sha" ] && [ -n "$prev_prev_sha" ] \
            && [ "$prev_sha" != "$baseline_sha" ] && [ "$head" != "$baseline_sha" ] \
            && [ "$prev_prev_sha" != "$prev_sha" ] \
            && [ "$prev_sha" != "$head" ]; then
            delta1="$(harden_non_test_files "$prev_prev_sha" "$prev_sha")"
            delta2="$(harden_non_test_files "$prev_sha" "$head")"
            if [ -n "$delta1" ] && [ -n "$delta2" ]; then
                overlap="$(comm -12 <(printf '%s\n' "$delta1") <(printf '%s\n' "$delta2") || true)"
                if [ -n "$overlap" ]; then
                    first_churn="$(printf '%s\n' "$overlap" | head -n 1)"
                    echo "ESCALATE reason=file-churn file=$first_churn iteration=$iteration"
                    return 2
                fi
            fi
        fi
    fi
    [ -n "$head" ] && printf '%s %s %s\n' "$iteration" "$head" "$tier" >> "$ROUNDS_DIR/history"
    [ -n "${LUCIDOS_THREAD_ID:-}" ] || return 0
    branch="$(git -C "$ROOT" branch --show-current)" || return 0
    [ -n "$head" ] || return 0
    payload="$(python3 - "$LUCIDOS_THREAD_ID" "$branch" "$head" "$iteration" "$tier" <<'PYTHON'
import json
import sys

thread_id, branch, head, iteration, tier = sys.argv[1:]
print(json.dumps(dict(thread_id=thread_id, branch=branch or None, head_sha=head,
                      iteration=int(iteration), tier=tier)))
PYTHON
    )" || return 0
    lucidos events emit HardeningStarted --summary "harden iteration $iteration started" \
        --payload "$payload" >/dev/null ||
        echo "harden-gates: could not record round start." >&2
}

case "${1:-}" in
    round-start)
        shift
        record_round_start "$@"
        exit $?
        ;;
    suite-retry)
        shift
        record_suite_retry "$@"
        exit $?
        ;;
    reset-rounds)
        reset_rounds
        exit $?
        ;;
    extend-budget)
        shift
        extend_budget "$@"
        exit $?
        ;;
    extend-suite-retries)
        shift
        extend_suite_retries "$@"
        exit $?
        ;;
    "") ;;
    -h | --help)
        awk 'NR == 1 { next } /^#/ { sub(/^# ?/, ""); print; next } { exit }' "${BASH_SOURCE[0]}"
        exit 0
        ;;
    *)
        echo "harden-gates: use round-start, suite-retry, reset-rounds, extend-budget, extend-suite-retries, or run with no arguments." >&2
        exit 1
        ;;
esac

rm -rf "$LOGS"
mkdir -p "$LOGS"
# Conditional checks use the branch diff, including working-tree edits
# during the final gate pass. Discovery failure is its own collected failure.
if base=$(git -C "$ROOT" merge-base main HEAD 2> "$LOGS/change-discovery-input.log") \
    && changed=$(git -C "$ROOT" diff --no-renames --name-only "$base" -- 2>> "$LOGS/change-discovery-input.log") \
    && untracked=$(git -C "$ROOT" ls-files -o --exclude-standard 2>> "$LOGS/change-discovery-input.log"); then
    if printf '%s\n' "$changed" "$untracked" | grep -E '^scripts/recover-billing[^/]*\.py$' > /dev/null; then
        GATES="$GATES
recover-billing python3 scripts/recover-billing_test.py"
    fi
    if printf '%s\n' "$changed" "$untracked" | grep -E '^scripts/main-check-shadow/' > /dev/null; then
        GATES="$GATES
main-check-shadow env PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s scripts/main-check-shadow"
    fi
else
    GATES="$GATES
change-discovery cat .lucidos/harden-gates/change-discovery-input.log; echo 'ERROR: cannot discover changed paths' >&2; false"
fi
while read -r name cmd; do
    # Installing the mirror hook mutates the file inspected by mirror-pushers.
    # Retain both results even when installation fails.
    if [ "$name" = mirror-pushers ]; then
        wait "$mirror_install_pid"
    fi
    ( (cd "$ROOT" && bash -c "$cmd") > "$LOGS/$name.log" 2>&1; echo $? > "$LOGS/$name.exit" ) &
    if [ "$name" = mirror-push-gate ]; then
        mirror_install_pid=$!
    fi
done <<EOF
$GATES
EOF
wait

failed=0
while read -r name _; do
    if [ "$(cat "$LOGS/$name.exit" 2>/dev/null)" = 0 ]; then
        echo "PASS $name"
    else
        echo "FAIL $name, see $LOGS/$name.log"
        failed=1
    fi
done <<EOF
$GATES
EOF
exit "$failed"

#!/usr/bin/env bash
#
# harden-gates.sh: run `/harden`'s cheap gates, the checks every diff runs.
#
#   ./scripts/harden-gates.sh
#   ./scripts/harden-gates.sh integration-mode
#   ./scripts/harden-gates.sh integration-check [--defer-knowhow <surface>]... -- <command> [args...]
#   ./scripts/harden-gates.sh review-budget [<base> <head>]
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
REVIEW_BUDGET="$ROUNDS_DIR/budget.json"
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
harden-gate-fixtures ./scripts/lib/harden_gates_test.sh
review-budget-fixtures ./scripts/lib/review_budget_test.sh
review-roster-fixtures ./scripts/lib/review_roster_test.sh
review-rounds-fixtures ./scripts/lib/review_rounds_test.sh
harden-project-chunks-fixtures ./scripts/lib/harden_project_chunks_test.sh
non-rust-guards ./scripts/check-non-rust-guards.sh
non-rust-guards-fixtures ./scripts/lib/check_non_rust_guards_test.sh
workspace-client-contract ./scripts/check-workspace-client-contract.sh
workspace-client-contract-fixtures ./scripts/lib/check_workspace_client_contract_test.sh
workspace-state ./scripts/check-workspace-state.sh
workspace-state-fixtures ./scripts/lib/check_workspace_state_test.sh
retired-terms-fixtures ./scripts/lib/check_retired_terms_test.sh
hooks-registered ./scripts/lib/hooks_registered_test.sh
stage-rules node --test scripts/scoreboard/*.test.mjs
comment-strip ./scripts/comment-strip/run-tests.sh
eval-comments-harness ./scripts/eval-comments/run-tests.sh'

reset_rounds() {
    if [ -s "$ROUNDS_DIR/triaged" ]; then
        cat "$ROUNDS_DIR/triaged" >> "$ROOT/.lucidos/harden-triage" || return 1
    fi
    rm -rf "$ROUNDS_DIR"
}

integration_mode() (
    cd "$ROOT" || return 1
    local help mode tier
    help=$(lucidos --help) || return
    if printf '%s\n' "$help" | grep -Eq '^[[:space:]]+integration[[:space:]]'; then
        mode=$(lucidos integration mode) || return
        case "$mode" in
            hand-up | standalone) printf '%s\n' "$mode"; return ;;
            legacy) ;;
            *) echo 'Unknown integration mode.' >&2; return 1 ;;
        esac
    elif ! printf '%s\n' "$help" | grep -Eq '^[[:space:]]+hardened[[:space:]]'; then
        echo 'Lucidos help did not describe the integration or hardening commands.' >&2
        return 1
    fi
    tier=$(lucidos hardened expected-tier) || return
    case "$tier" in
        fast) echo legacy-fast ;;
        full) echo standalone ;;
        *) echo 'Unknown hardening tier.' >&2; return 1 ;;
    esac
)

integration_check() (
    local defer_args=()
    while [ "$#" -gt 0 ]; do
        case "$1" in
            --defer-knowhow)
                if [ "$#" -lt 2 ] || [ -z "$2" ] || [[ "$2" == -* ]]; then
                    echo 'Usage: harden-gates.sh integration-check [--defer-knowhow <surface>]... -- <command> [args...]' >&2
                    return 1
                fi
                defer_args+=(--defer "$2")
                shift 2
                ;;
            --)
                shift
                break
                ;;
            *)
                echo 'Usage: harden-gates.sh integration-check [--defer-knowhow <surface>]... -- <command> [args...]' >&2
                return 1
                ;;
        esac
    done
    if [ "$#" -lt 1 ]; then
        echo 'Usage: harden-gates.sh integration-check [--defer-knowhow <surface>]... -- <command> [args...]' >&2
        return 1
    fi
    cd "$ROOT" || return 1
    local attempt head base gate_failed=0
    attempt=$(lucidos integration check-start) || return
    head=$(clean_integration_head) || return
    base=$(lucidos hardened base) || return
    if [ -z "$base" ]; then
        echo 'Integration checks could not determine comparison base.' >&2
        return 1
    fi
    ./scripts/check-knowhow-coupling.sh --base "$base" ${defer_args[@]+"${defer_args[@]}"} || gate_failed=1
    ./scripts/check-em-dashes.sh --base "$base" || gate_failed=1
    [ "$gate_failed" -eq 0 ] || return 1
    "$@" || return
    if [ "$(clean_integration_head)" != "$head" ]; then
        echo 'Integration checks did not finish on the same clean commit.' >&2
        return 1
    fi
    lucidos integration ready --attempt-id "$attempt" --head-sha "$head" || return
    printf 'Integration ready: %s\n' "$head"
)

clean_integration_head() {
    local status
    status=$(git status --porcelain --untracked-files=normal --ignore-submodules=none) || return
    if [ -n "$status" ]; then
        echo 'Integration checks require a clean committed worktree.' >&2
        return 1
    fi
    git rev-parse --verify 'HEAD^{commit}'
}

review_budget() {
    if [ "$#" != 0 ] && [ "$#" != 2 ]; then
        echo "harden-gates: review-budget takes both base and head, or neither." >&2
        return 1
    fi
    if [ ! -f "$REVIEW_BUDGET" ]; then
        if [ "$#" = 0 ]; then
            echo "harden-gates: no review budget yet; pass the initial base and head." >&2
            return 1
        fi
        local budget
        budget="$(cd "$ROOT" && ./scripts/review-budget.sh change "$1" "$2")" || return 1
        mkdir -p "$ROUNDS_DIR" || return 1
        printf '%s\n' "$budget" > "$REVIEW_BUDGET" || return 1
    fi
    cat "$REVIEW_BUDGET"
}

extend_budget() {
    python3 - "$REVIEW_BUDGET" "${1:-}" <<'PYTHON'
import json
from pathlib import Path
import sys

path = Path(sys.argv[1])
try:
    budget = json.loads(path.read_text())
    cap = int(sys.argv[2])
    if not budget["cap"] < cap < 2**32:
        raise ValueError("the new cap must increase the current cap and fit an unsigned 32-bit integer")
    budget["cap"] = cap
    updated = path.with_suffix(".tmp")
    updated.write_text(json.dumps(budget, sort_keys=True) + "\n")
    updated.replace(path)
except (OSError, ValueError) as error:
    sys.exit(f"harden-gates: extend-budget: {error}")
PYTHON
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

record_round_start() {
    local iteration="${1:-}" tier="${2:-}" branch head payload last_line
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
    review-budget)
        shift
        review_budget "$@"
        exit $?
        ;;
    integration-mode)
        integration_mode
        exit $?
        ;;
    integration-check)
        shift
        integration_check "$@"
        exit $?
        ;;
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
        echo "harden-gates: see --help for commands." >&2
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
    if printf '%s\n' "$changed" "$untracked" | grep -E '^scripts/(main-check-factory/|lib/main-check-read-run\.sh)' > /dev/null; then
        GATES="$GATES
main-check-factory env PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s scripts/main-check-factory"
    fi
    # The three files outside ios/ hold names that ShellCore's tests compare.
    if printf '%s\n' "$changed" "$untracked" | grep -E '^(ios/|scripts/(ios-check|lib/ios_source_scan)|packages/lucidos-sdk/src/externalLinks\.ts|crates/lucidos-app/src/generated/gateway-constants\.ts|crates/lucidos-gateway/src/proxy\.rs)' > /dev/null; then
        GATES="$GATES
ios-check ./scripts/ios-check.sh
ios-source-scan-fixtures ./scripts/lib/ios_source_scan_test.sh"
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

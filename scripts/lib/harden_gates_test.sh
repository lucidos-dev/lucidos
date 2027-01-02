#!/usr/bin/env bash
# Hermetic gate aggregation fixtures: copied runner, fake checkers, no builds.
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
mkdir -p "$TMP/scripts/lib" "$TMP/bin"
cp "$SCRIPT_DIR/../harden-gates.sh" "$TMP/scripts/"
# Every checker is replaced, including nested fixture scripts.
while IFS= read -r path; do
    [ "$path" != ./scripts/harden-gates.sh ] || continue
    mkdir -p "$TMP/$(dirname "$path")"
    cat > "$TMP/$path" <<'STUB'
#!/usr/bin/env bash
name=$(basename "$0")
echo "$name" >> "$FIXTURE_ROOT/calls"
case "$name" in
    check-prose.sh | check-knowhow-coupling.sh | check_knowhow_refs_test.sh) exit 1 ;;
    mirror-push-gate.sh) sleep 1; touch "$FIXTURE_ROOT/mirror-installed" ;;
    check-mirror-pushers.sh) test -f "$FIXTURE_ROOT/mirror-installed" ;;
esac
STUB
    chmod +x "$TMP/$path"
done < <(grep -oE '\./scripts/[a-zA-Z0-9_./-]+\.sh' "$TMP/scripts/harden-gates.sh")
printf '#!/bin/sh\nexit 0\n' > "$TMP/bin/make"
chmod +x "$TMP/bin/make"
git -C "$TMP" init -q -b main
git -C "$TMP" config user.email fixture@example.invalid
git -C "$TMP" config user.name Fixture
printf '# baseline\n' > "$TMP/scripts/recover-billing.py"
cat > "$TMP/scripts/recover-billing_test.py" <<'PYTHON'
from pathlib import Path
import os
Path(os.environ['FIXTURE_ROOT'], 'billing-ran').touch()
raise SystemExit(19)
PYTHON
git -C "$TMP" add scripts
git -C "$TMP" commit -qm baseline
git -C "$TMP" checkout -qb fixture
export FIXTURE_ROOT="$TMP"
rc=0
PATH="$TMP/bin:$PATH" bash "$TMP/scripts/harden-gates.sh" > "$TMP/out" 2>&1 || rc=$?
[ "$rc" = 1 ]
for check in check-prose.sh check-knowhow-coupling.sh check_knowhow_refs_test.sh check_knowhow_generated_test.sh; do
    if ! grep -qx "$check" "$TMP/calls"; then
        echo "FAIL: aggregation omitted $check"; exit 1
    fi
done
[ "$(cat "$TMP/.lucidos/harden-gates/mirror-pushers.exit")" = 0 ]
echo 'PASS: independent failures aggregate and mirror inspection follows installation'

# An unavailable checker must retain its own failure alongside all other results.
rm "$TMP/scripts/check-prose.sh"
printf '#!/bin/sh\nexit 23\n' > "$TMP/scripts/mirror-push-gate.sh"
rm "$TMP/mirror-installed"
rc=0
PATH="$TMP/bin:$PATH" bash "$TMP/scripts/harden-gates.sh" > "$TMP/out" 2>&1 || rc=$?
[ "$rc" = 1 ]
[ "$(cat "$TMP/.lucidos/harden-gates/prose.exit")" != 0 ]
[ "$(cat "$TMP/.lucidos/harden-gates/mirror-push-gate.exit")" = 23 ]
[ "$(cat "$TMP/.lucidos/harden-gates/mirror-pushers.exit")" != 0 ]
[ "$(cat "$TMP/.lucidos/harden-gates/knowhow-generated-fixtures.exit")" = 0 ]
echo 'PASS: missing checker and failed installation retain independent results'

# Only a changed recovery utility selects the Python fixture. Its failure must
# join the independent checker failures rather than hiding or replacing them.
[ ! -f "$TMP/billing-ran" ]
echo 'PASS: unchanged recovery utility does not select its fixture'
printf '# changed\n' >> "$TMP/scripts/recover-billing.py"
rc=0
PATH="$TMP/bin:$PATH" bash "$TMP/scripts/harden-gates.sh" > "$TMP/out" 2>&1 || rc=$?
[ "$rc" = 1 ]
[ -f "$TMP/billing-ran" ]
[ "$(cat "$TMP/.lucidos/harden-gates/recover-billing.exit")" = 19 ]
[ "$(cat "$TMP/.lucidos/harden-gates/prose.exit")" != 0 ]
echo 'PASS: changed recovery fixture failure aggregates with other failures'

# Untracked replacements and renames must not disappear from change discovery.
git -C "$TMP" checkout -- scripts/recover-billing.py
printf '# new utility\n' > "$TMP/scripts/recover-billing-extra.py"
rm "$TMP/billing-ran"
PATH="$TMP/bin:$PATH" bash "$TMP/scripts/harden-gates.sh" > "$TMP/out" 2>&1 || :
[ -f "$TMP/billing-ran" ]
echo 'PASS: an untracked recovery utility selects its fixture'
rm "$TMP/scripts/recover-billing-extra.py" "$TMP/billing-ran"
mv "$TMP/scripts/recover-billing.py" "$TMP/scripts/renamed.py"
PATH="$TMP/bin:$PATH" bash "$TMP/scripts/harden-gates.sh" > "$TMP/out" 2>&1 || :
[ -f "$TMP/billing-ran" ]
echo 'PASS: renaming the utility retains its fixture obligation'

# A missing comparison base cannot certify that a conditional check is unowed.
git -C "$TMP" branch -D main > /dev/null
rc=0
PATH="$TMP/bin:$PATH" bash "$TMP/scripts/harden-gates.sh" > "$TMP/out" 2>&1 || rc=$?
[ "$rc" = 1 ]
[ "$(cat "$TMP/.lucidos/harden-gates/change-discovery.exit")" != 0 ]
grep -q 'cannot discover changed paths' "$TMP/.lucidos/harden-gates/change-discovery.log"
[ "$(cat "$TMP/.lucidos/harden-gates/knowhow-generated-fixtures.exit")" = 0 ]
echo 'PASS: failed change discovery fails closed and retains other checks'

# Keep the real scorer for the budget and replace only the Lucidos CLI.
cat > "$TMP/bin/lucidos" <<'LUCIDOS'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "$FIXTURE_ROOT/lucidos.calls"
LUCIDOS
chmod +x "$TMP/bin/lucidos"
mkdir -p "$TMP/src"
printf 'fn main() {}\n' > "$TMP/src/app.rs"
git -C "$TMP" add src/app.rs
git -C "$TMP" commit -qm "add app"

cp "$SCRIPT_DIR/../review-budget.sh" "$TMP/scripts/"
gate() { LUCIDOS_THREAD_ID=t1 PATH="$TMP/bin:$PATH" bash "$TMP/scripts/harden-gates.sh" "$@"; }
json_field() { python3 -c 'import json,sys; print(json.load(sys.stdin)[sys.argv[1]])' "$1"; }
if gate review-budget > "$TMP/out" 2>&1; then
    echo 'FAIL: review-budget returned nonexistent state'; exit 1
fi
expected="$(cd "$TMP" && ./scripts/review-budget.sh change HEAD~1 HEAD --no-emit)"
budget="$(gate review-budget HEAD~1 HEAD)"
cap="$(json_field cap <<< "$expected")"
[ "$(json_field cap <<< "$budget")" = "$cap" ]
[ "$(json_field panel <<< "$budget")" = "$(json_field panel <<< "$expected")" ]
[ "$(grep -c 'events emit ReviewBudgetComputed ' "$TMP/lucidos.calls")" = 1 ]

# A later head or a resumed run must not change this run's budget.
printf 'fn main() { let _ = voice(); }\n' > "$TMP/src/app.rs"
git -C "$TMP" commit -am 'change risk' > /dev/null
[ "$(gate review-budget)" = "$budget" ]
[ "$(grep -c 'events emit ReviewBudgetComputed ' "$TMP/lucidos.calls")" = 1 ]

# Iteration telemetry cannot consume a cap that counts only review panels.
gate round-start "$((cap + 1))" full
gate round-start "$((cap + 1))" full
[ "$(grep -c 'events emit HardeningStarted ' "$TMP/lucidos.calls")" = 1 ]
if gate extend-budget "$cap" > "$TMP/out" 2>&1; then
    echo 'FAIL: accepted an extension that did not increase the cap'; exit 1
fi
gate extend-budget "$((cap + 2))"
[ "$(gate review-budget | json_field cap)" = "$((cap + 2))" ]
[ "$(gate review-budget | json_field panel)" = "$(json_field panel <<< "$expected")" ]
echo 'PASS: review budget comes from the initial range and survives iterations; extension changes only its cap'

# reset-rounds clears the saved budget and round history.
PATH="$TMP/bin:$PATH" bash "$TMP/scripts/harden-gates.sh" reset-rounds
[ ! -d "$TMP/.lucidos/harden-rounds" ]
echo 'PASS: reset-rounds clears round state'

# Suite-retry budget is separate from review rounds (ADR 0854).
PATH="$TMP/bin:$PATH" bash "$TMP/scripts/harden-gates.sh" reset-rounds
rm -f "$TMP/lucidos.calls"
LUCIDOS_THREAD_ID=t1 PATH="$TMP/bin:$PATH" bash "$TMP/scripts/harden-gates.sh" round-start 1 full
[ "$(wc -l < "$TMP/lucidos.calls" | tr -d ' ')" = 1 ]

for attempt in 1 2 3; do
    printf 'fn main() { let _ = %d; }\n' "$attempt" > "$TMP/src/app.rs"
    git -C "$TMP" commit -am "suite fix $attempt" > /dev/null
    LUCIDOS_THREAD_ID=t1 PATH="$TMP/bin:$PATH" bash "$TMP/scripts/harden-gates.sh" suite-retry "$attempt" full
done
# Suite retries neither emit HardeningStarted nor consume the review-round budget.
[ "$(wc -l < "$TMP/lucidos.calls" | tr -d ' ')" = 1 ]

# Idempotent at the same (attempt, HEAD, tier).
LUCIDOS_THREAD_ID=t1 PATH="$TMP/bin:$PATH" bash "$TMP/scripts/harden-gates.sh" suite-retry 3 full

# Attempt 4 exceeds default suite-retry budget 3.
printf 'fn main() { let _ = 4; }\n' > "$TMP/src/app.rs"
git -C "$TMP" commit -am "suite fix 4" > /dev/null
rc=0
out="$(LUCIDOS_THREAD_ID=t1 PATH="$TMP/bin:$PATH" bash "$TMP/scripts/harden-gates.sh" suite-retry 4 full 2>&1)" || rc=$?
[ "$rc" = 2 ]
printf '%s' "$out" | grep -q 'ESCALATE reason=suite-retry-budget attempt=4 budget=3'

# extend-suite-retries raises only the suite-retry ceiling.
PATH="$TMP/bin:$PATH" bash "$TMP/scripts/harden-gates.sh" extend-suite-retries 5
LUCIDOS_THREAD_ID=t1 PATH="$TMP/bin:$PATH" bash "$TMP/scripts/harden-gates.sh" suite-retry 4 full

# Review round 2 still succeeds independently of suite retries.
LUCIDOS_THREAD_ID=t1 PATH="$TMP/bin:$PATH" bash "$TMP/scripts/harden-gates.sh" round-start 2 full
[ "$(wc -l < "$TMP/lucidos.calls" | tr -d ' ')" = 2 ]
echo 'PASS: suite-retry budget is independent of review rounds and escalates past 3'

cat > "$TMP/bin/lucidos" <<'LUCIDOS'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "$FIXTURE_ROOT/integration.calls"
case "$*" in
    --help)
        printf '  hardened  Run or query hardening\n'
        if [ "${MODE:-}" != old-cli ]; then
            printf '  integration  Report a ready commit\n'
        fi
        ;;
    'hardened expected-tier') printf 'fast\n' ;;
    'hardened base')
        case "${BASE_MODE:-}" in
            fail) exit 9 ;;
            empty) ;;
            *) printf '%s\n' "${HARDENED_BASE:-HEAD~1}" ;;
        esac
        ;;
    'integration mode')
        if [ "${MODE:-}" = refused ]; then exit 9; fi
        printf '%s\n' "$MODE"
        ;;
    'integration check-start') printf '%s\n' check-id ;;
    'integration ready --attempt-id check-id --head-sha '*) ;;
    *) exit 9 ;;
esac
LUCIDOS
chmod +x "$TMP/bin/lucidos"

for gate_script in check-knowhow-coupling.sh check-em-dashes.sh; do
    cat > "$TMP/scripts/$gate_script" <<'GATE'
#!/usr/bin/env bash
name=$(basename "$0")
printf '%s %s\n' "$name" "$*" >> "$FIXTURE_ROOT/integration-gates.calls"
if [ "$name" = check-knowhow-coupling.sh ] && [ "${FAIL_COUPLING:-0}" = 1 ]; then
    exit 1
fi
if [ "$name" = check-em-dashes.sh ] && [ "${FAIL_EM_DASH:-0}" = 1 ]; then
    exit 1
fi
GATE
    chmod +x "$TMP/scripts/$gate_script"
done

printf '*\n!.gitignore\n!scripts/\n!scripts/**\n!src/\n!src/**\n' > "$TMP/.gitignore"
git -C "$TMP" add .gitignore scripts src
git -C "$TMP" commit -qm 'prepare integration fixture'
fork=$(git -C "$TMP" rev-parse HEAD~1)
head=$(git -C "$TMP" rev-parse HEAD)
# shellcheck disable=SC2016 # the inner bash expands $1, proving argv reaches the check intact
HARDENED_BASE="$fork" gate integration-check -- bash -c 'test "$1" = "one argument"' _ 'one argument'
grep -Fxq "integration ready --attempt-id check-id --head-sha $head" "$TMP/integration.calls"
[ "$(cat "$TMP/integration-gates.calls")" = "$(printf 'check-knowhow-coupling.sh --base %s\ncheck-em-dashes.sh --base %s' "$fork" "$fork")" ]

# --defer-knowhow forwards repeatable --defer arguments only to knowhow-coupling.
rm -f "$TMP/integration-gates.calls"
HARDENED_BASE="$fork" gate integration-check --defer-knowhow tools --defer-knowhow audit/tools -- true
[ "$(cat "$TMP/integration-gates.calls")" = "$(printf 'check-knowhow-coupling.sh --base %s --defer tools --defer audit/tools\ncheck-em-dashes.sh --base %s' "$fork" "$fork")" ]

refuses() {
    if gate "$@"; then
        echo "FAIL: accepted $*"; return 1
    fi
}
rejected_check() {
    local ready_before
    ready_before=$(grep -c '^integration ready ' "$TMP/integration.calls" || true)
    refuses integration-check -- "$@"
    [ "$(grep -c '^integration ready ' "$TMP/integration.calls" || true)" = "$ready_before" ]
}

# Invalid integration-check options fail before starting an attempt.
start_before=$(grep -c '^integration check-start$' "$TMP/integration.calls")
refuses integration-check --defer-knowhow -- true
refuses integration-check --defer-knowhow -bad -- true
refuses integration-check --unknown -- true
refuses integration-check --
[ "$(grep -c '^integration check-start$' "$TMP/integration.calls")" = "$start_before" ]

# Base resolution failures fail closed before gates or the targeted check.
rm -f "$TMP/integration-gates.calls" "$TMP/target-ran"
BASE_MODE=fail rejected_check touch "$TMP/target-ran"
BASE_MODE=empty rejected_check touch "$TMP/target-ran"
[ ! -f "$TMP/integration-gates.calls" ]
[ ! -f "$TMP/target-ran" ]

# Per-commit gate failures run both gates, skip the targeted check, and never mark ready.
rm -f "$TMP/integration-gates.calls" "$TMP/target-ran"
HARDENED_BASE="$fork" FAIL_COUPLING=1 rejected_check touch "$TMP/target-ran"
[ ! -f "$TMP/target-ran" ]
[ "$(wc -l < "$TMP/integration-gates.calls" | tr -d ' ')" = 2 ]
rm -f "$TMP/integration-gates.calls" "$TMP/target-ran"
HARDENED_BASE="$fork" FAIL_EM_DASH=1 rejected_check touch "$TMP/target-ran"
[ ! -f "$TMP/target-ran" ]
[ "$(wc -l < "$TMP/integration-gates.calls" | tr -d ' ')" = 2 ]
echo 'PASS: integration checks enforce scoped knowhow-coupling and em-dash gates before targeted checks'

# Every retry starts before preflight, even on the SHA that just passed.
printf 'dirty\n' > "$TMP/src/app.rs"
rejected_check true
git -C "$TMP" checkout -- src/app.rs
rejected_check false
rejected_check bash -c 'printf dirty >> src/app.rs'
git -C "$TMP" checkout -- src/app.rs
rejected_check git -c commit.gpgsign=false commit --allow-empty -qm 'head moved'
[ "$(grep -c '^integration ready ' "$TMP/integration.calls")" = 2 ]
[ "$(grep -c '^integration check-start$' "$TMP/integration.calls")" = 10 ]
echo 'PASS: integration checks attest only one unchanged clean HEAD and invalidate failed retries'

for entry in hand-up standalone; do
    [ "$(MODE="$entry" gate integration-mode)" = "$entry" ]
done
[ "$(MODE=old-cli gate integration-mode)" = legacy-fast ]
[ "$(MODE=legacy gate integration-mode)" = legacy-fast ]
MODE=refused refuses integration-mode
[ "$(tail -1 "$TMP/integration.calls")" = 'integration mode' ]
echo 'PASS: only unsupported versions enter legacy hardening'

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

# Round-budget gate (ADR 0846, ADR 0857).
cat > "$TMP/bin/lucidos" <<'LUCIDOS'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "$FIXTURE_ROOT/lucidos.calls"
LUCIDOS
chmod +x "$TMP/bin/lucidos"
mkdir -p "$TMP/src"
printf 'fn main() {}\n' > "$TMP/src/app.rs"
git -C "$TMP" add src/app.rs
git -C "$TMP" commit -qm "add app"

# Rounds 1 through 6 succeed under default budget 6 even when every round edits
# the same non-test file.
rm -f "$TMP/lucidos.calls"
LUCIDOS_THREAD_ID=t1 PATH="$TMP/bin:$PATH" bash "$TMP/scripts/harden-gates.sh" round-start 1 full
[ "$(wc -l < "$TMP/lucidos.calls" | tr -d ' ')" = 1 ]

for iter in 2 3 4 5 6; do
    printf 'fn main() { let _ = %d; }\n' "$iter" > "$TMP/src/app.rs"
    git -C "$TMP" commit -am "fix $iter" > /dev/null
    LUCIDOS_THREAD_ID=t1 PATH="$TMP/bin:$PATH" bash "$TMP/scripts/harden-gates.sh" round-start "$iter" full
    [ "$(wc -l < "$TMP/lucidos.calls" | tr -d ' ')" = "$iter" ]
done

# Idempotent at the same (iteration, HEAD, tier): does not re-emit HardeningStarted.
LUCIDOS_THREAD_ID=t1 PATH="$TMP/bin:$PATH" bash "$TMP/scripts/harden-gates.sh" round-start 6 full
[ "$(wc -l < "$TMP/lucidos.calls" | tr -d ' ')" = 6 ]

# Round 7 exceeds default budget 6: exits 2, prints ESCALATE, emits no event.
printf 'fn main() { let _ = 7; }\n' > "$TMP/src/app.rs"
git -C "$TMP" commit -am "fix 7" > /dev/null
rc=0
out="$(LUCIDOS_THREAD_ID=t1 PATH="$TMP/bin:$PATH" bash "$TMP/scripts/harden-gates.sh" round-start 7 full 2>&1)" || rc=$?
[ "$rc" = 2 ]
printf '%s' "$out" | grep -q 'ESCALATE reason=round-budget iteration=7 budget=6'
[ "$(wc -l < "$TMP/lucidos.calls" | tr -d ' ')" = 6 ]
echo 'PASS: round-start enforces default budget 6 without file-churn escalation, stays idempotent, and suppresses HardeningStarted on escalation'

# extend-budget raises the ceiling and unblocks round 7 and round 8.
PATH="$TMP/bin:$PATH" bash "$TMP/scripts/harden-gates.sh" extend-budget 8
LUCIDOS_THREAD_ID=t1 PATH="$TMP/bin:$PATH" bash "$TMP/scripts/harden-gates.sh" round-start 7 full
[ "$(wc -l < "$TMP/lucidos.calls" | tr -d ' ')" = 7 ]
printf 'fn main() { let _ = 8; }\n' > "$TMP/src/app.rs"
git -C "$TMP" commit -am "fix 8" > /dev/null
LUCIDOS_THREAD_ID=t1 PATH="$TMP/bin:$PATH" bash "$TMP/scripts/harden-gates.sh" round-start 8 full
[ "$(wc -l < "$TMP/lucidos.calls" | tr -d ' ')" = 8 ]
echo 'PASS: extend-budget unblocks rounds past the default ceiling'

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

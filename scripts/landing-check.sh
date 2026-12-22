#!/usr/bin/env bash
# The Lucidos landing check (ADR 0922,system-knowhow/coding-agent-flows.md).
# The landing lane runs it from the candidate merge, before main moves:
#   landing-check.sh <main side> <certified commit> <candidate>
# It fails the merge when the merged frontend build fails, chunk budgets included.
#
# INVARIANT: Every rule comes from the candidate. This launcher extracts the
# candidate's helper and runs it, never the lander's working-tree copy.
set -euo pipefail

if [ "$#" -ne 3 ]; then
    echo "usage: $0 <main side> <certified commit> <candidate>" >&2
    exit 2
fi
scratch=${LUCIDOS_LANDING_CHECK_SCRATCH:?the landing lane sets LUCIDOS_LANDING_CHECK_SCRATCH}
helper="$scratch/first-paint-growth.mjs"
git show "$3:crates/lucidos-app/first-paint-growth.mjs" >"$helper"
exec node "$helper" landing --main-side "$1" --certified "$2" --candidate "$3"

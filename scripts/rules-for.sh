#!/usr/bin/env bash
# List always-loaded rules and rules matching any supplied repo-relative path.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/lib/context_budget.sh
source "$SCRIPT_DIR/lib/context_budget.sh"
root=$(git rev-parse --show-toplevel)
always=$(context_budget_scan "$root" | cut -f2- | awk 'NF && $0 != "AGENTS.md"' | LC_ALL=C sort -u)
matched=''
if [ "$#" -gt 0 ]; then
    scoped=$(context_budget_scan_scoped "$root" | cut -f2- | LC_ALL=C sort -u)
    matched=$(node "$SCRIPT_DIR/lib/rules_for.mjs" "$root" "$@" <<<"$scoped")
fi
printf '%s\n' "$always" "$matched" | awk 'NF'

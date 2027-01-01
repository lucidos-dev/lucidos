#!/usr/bin/env bash
# Hermetic fixture tests for scripts/check-non-rust-guards.sh.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CHECK="$SCRIPT_DIR/../check-non-rust-guards.sh"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

make_clean_tree() {
    local d=$1
    rm -rf "$d"
    mkdir -p "$d/crates/lucidos-store/migrations" \
        "$d/crates/lucidos-events/src/llm" \
        "$d/crates/lucidos-app/src/store/actions" \
        "$d/crates/lucidos-app/src/components/settings"
    printf '{"uncached_in": 1.0}\n' > "$d/crates/lucidos-events/src/llm/model_prices.json"
    printf "SELECT retire_model('old-model-1', 'new-model-2', ARRAY['low']);\n" \
        > "$d/crates/lucidos-store/migrations/20260101000000_retire.sql"
    printf "export const MODELS = [{ value: 'new-model-2' }];\n" \
        > "$d/crates/lucidos-app/src/store/models.ts"
    printf "export const PROMPT_FOOTPRINT_AUDIT_PROMPT = 'Audit my workspace prompt footprint';\n" \
        > "$d/crates/lucidos-app/src/components/settings/promptFootprint.ts"
    printf "export const SEED = 'Help me get the most out of Lucidos';\n" \
        > "$d/crates/lucidos-app/src/store/actions/compose.ts"
}

fail_msg() { echo "FAIL: $*" >&2; exit 1; }

make_clean_tree "$TMP/tree"
"$CHECK" --root "$TMP/tree" >/dev/null || fail_msg "clean tree should pass"

make_clean_tree "$TMP/tree"
printf 'export const rate = 3.0 / 1e6;\n' > "$TMP/tree/crates/lucidos-app/src/cost.ts"
if "$CHECK" --root "$TMP/tree" >/dev/null 2>&1; then
    fail_msg "ts rate literal must fail"
fi

make_clean_tree "$TMP/tree"
printf '{"cache_read": 0.5}\n' > "$TMP/tree/crates/lucidos-app/src/rates.json"
if "$CHECK" --root "$TMP/tree" >/dev/null 2>&1; then
    fail_msg "json price key outside model_prices.json must fail"
fi

make_clean_tree "$TMP/tree"
printf "export const MODELS = [{ value: 'old-model-1' }];\n" \
    > "$TMP/tree/crates/lucidos-app/src/store/models.ts"
if "$CHECK" --root "$TMP/tree" >/dev/null 2>&1; then
    fail_msg "retired model in models.ts must fail"
fi

make_clean_tree "$TMP/tree"
printf "export const PROMPT_FOOTPRINT_AUDIT_PROMPT = 'Check settings';\n" \
    > "$TMP/tree/crates/lucidos-app/src/components/settings/promptFootprint.ts"
if "$CHECK" --root "$TMP/tree" >/dev/null 2>&1; then
    fail_msg "missing audit words in promptFootprint.ts must fail"
fi

make_clean_tree "$TMP/tree"
printf "export const SEED = 'Hello';\n" \
    > "$TMP/tree/crates/lucidos-app/src/store/actions/compose.ts"
if "$CHECK" --root "$TMP/tree" >/dev/null 2>&1; then
    fail_msg "missing setup-interview anchor in compose.ts must fail"
fi

echo "check_non_rust_guards_test: passed"

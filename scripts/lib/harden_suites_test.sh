#!/bin/bash
# Tests for scripts/harden-suites.sh and its rules in
# scripts/lib/harden_suites.sh: the early suite run of `/harden` (ADR 0292).
#
# Hermetic: every run happens in a throwaway git repo, and HS_STUB_CMD replaces
# each suite with a stub, so no cargo, npm or Postgres runs. `stop` only ever
# signals the pid tree of a run this file started.
#
# Covered: suite selection row by row; the safe-path allowlist against
# commits, edits, staged edits, and untracked files added or deleted; an edit
# undone after the suite exits; the dep-info check in rustc's relative form;
# the read check, on fixtures and on this checkout, and the VOID it causes
# naming its files; a fix that widens the selection; failing and zero-test
# suites; the Codex join; the driver run in the background and its join; the
# default wait budget; a run still setting up; start refusals; stop reaching
# a grandchild and sparing a recycled pid; the run staying in the caller's
# process group; a slow, a failing and a stopped touched-spec selection; the
# WebKit specs sent to GitHub beside the local specs; the tests a failed log names; a retry round of
# what failed, and conservative test-only completion; carried touched-spec verdicts; the timings JSON; test-only
# includes selecting their test rather than the crate; a dead engine filter;
# the crate graph, the owners of each path and the crates a diff reaches, with
# the suites and commands that follow them; the TEST_CRATES pin; the
# confinement suite's real command never passing a run that did not happen.
#
# Run: ./scripts/lib/harden_suites_test.sh
set -u

# Pure selection fixtures start uncovered even inside a covered parent round.
export HS_MAIN_CHECK_COVERED=""

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/lib/harden_suites.sh
source "$SCRIPT_DIR/harden_suites.sh"
CLI="$SCRIPT_DIR/../harden-suites.sh"

PASS=0
FAIL=0
pass() { echo "  ok:   $*"; PASS=$((PASS + 1)); }
fail() { echo "  FAIL: $*"; FAIL=$((FAIL + 1)); }
expect_eq() { # <name> <expected> <actual>
    if [ "$2" = "$3" ]; then pass "$1"; else fail "$1: expected [$2], got [$3]"; fi
}
expect_has() { # <name> <needle> <haystack>
    case "$3" in
        *"$2"*) pass "$1" ;;
        *) fail "$1: [$2] not in [$3]" ;;
    esac
}

expect_lacks() { # <name> <needle> <haystack>
    case "$3" in
        *"$2"*) fail "$1: [$2] unexpectedly in [$3]" ;;
        *) pass "$1" ;;
    esac
}

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

slot_labels_in() {
    sed -n 's/.*--label "\([^"]*\)".*/\1/p' "$1"
}
engine_labels="$(sed -n 's/.*build_slot_leased "\([^"]*\)".*/\1/p' "$SCRIPT_DIR/../test-engine.sh")"
expect_eq 'engine slot labels match their producer' "$engine_labels" "$(hs_slot_labels engine-touched)"
expect_eq 'confinement slot labels match their producers' \
    "$(slot_labels_in "$SCRIPT_DIR/../confinement-tests.sh")"$'\n'"$engine_labels" "$(hs_slot_labels confinement)"
expect_eq 'lint slot label matches its producer' \
    "$(slot_labels_in "$SCRIPT_DIR/../../Makefile" | sed -n '/^make lint$/p')" "$(hs_slot_labels lint-rust)"
direct_slot="$(sed -n 's/.*hs_is_cargo_suite .* gate="\([^"]*\)".*/\1/p' "$CLI")"
expect_eq 'direct Cargo slot label matches its producer' "${direct_slot//\$suite/crates}" "$(hs_slot_labels crates)"
expect_has 'scoreboard forwards slot labels' "--slot-labels \"\$(slot_labels)\"" "$(cat "$SCRIPT_DIR/../scoreboard.sh")"

# ---------------------------------------------------------------- pure rules

echo "safe paths"
for p in docs/plans/x.md docs/plans/x.png docs/adr/0001-x.md docs/code-review-priors.md docs/temporary-measures.md \
    docs/adrx.md docs/e2e-test-decisions.md; do
    if hs_is_safe_path "$p"; then pass "safe: $p"; else fail "safe: $p"; fi
done
# A test reads the glossary, so it is no safe path.
for p in docs/glossary.md docs/x.txt system-knowhow/a.md crates/a.rs README.md; do
    if hs_is_safe_path "$p"; then fail "unsafe: $p"; else pass "unsafe: $p"; fi
done

echo "the read check on this checkout"
# A file the read check flags turns the allowlist off for every early run, and
# nothing else says so. Pinned here, so the drift fails where it lands.
CHECKOUT="$(git -C "$SCRIPT_DIR" rev-parse --show-toplevel)"
expect_eq "no file in this checkout turns the allowlist off" "" \
    "$(hs_read_check "$CHECKOUT" 2>&1)"

echo "conservative retry history"
HISTORY="$TMP/history"
git init -q "$HISTORY"
git -C "$HISTORY" config user.email test@example.com
git -C "$HISTORY" config user.name Test
git -C "$HISTORY" commit -qm initial --allow-empty
echo "import './fixture.test.ts'" > "$HISTORY/consumer.ts"
echo fixture > "$HISTORY/fixture.test.ts"
git -C "$HISTORY" add .
git -C "$HISTORY" commit -qm consumer
history_base="$(git -C "$HISTORY" rev-parse HEAD)"
for path in fixture.test.ts helpers/helper.test.ts config.json product.rs; do
    mkdir -p "$HISTORY/$(dirname "$path")"
    echo changed > "$HISTORY/$path"
    git -C "$HISTORY" add .
    git -C "$HISTORY" commit -qm change
    hs_retry_test_only "$HISTORY" "$history_base" > "$TMP/history.out"
    expect_eq "rejects $path" 1 "$?"
    history_base="$(git -C "$HISTORY" rev-parse HEAD)"
done
echo source > "$HISTORY/product.rs"
git -C "$HISTORY" commit -qam source
git -C "$HISTORY" revert --no-edit HEAD >/dev/null
hs_retry_test_only "$HISTORY" "$history_base" > /dev/null
expect_eq "reverted source still requires full round" 1 "$?"
hs_retry_test_only "$HISTORY" missing > /dev/null
expect_eq "missing baseline requires full round" 1 "$?"
history_base="$(git -C "$HISTORY" rev-parse HEAD)"
ln -s product.rs "$HISTORY/linked.test.ts"
git -C "$HISTORY" add .
git -C "$HISTORY" commit -qm symlink
hs_retry_test_only "$HISTORY" "$history_base" > /dev/null
expect_eq "test-named symlink requires full round" 1 "$?"
(
    git() {
        case "$*" in *'^@'*) return 1 ;; esac
        command git "$@"
    }
    hs_retry_test_only "$HISTORY" "$history_base" > /dev/null
)
expect_eq "unreadable parents require full round" 1 "$?"

echo "generated knowhow freshness"
for s in ts vitest knowhow-generated first-paint; do
    expect_eq "$s leaves the cargo lane" "1" "$(hs_is_cargo_suite "$s"; echo $?)"
    expect_eq "$s waits for the codegen step" "0" "$(hs_waits_for_codegen "$s"; echo $?)"
    cmd="$(hs_suite_command "$s" normal "$TMP")"
    expect_lacks "$s never runs codegen" "codegen.sh" "$cmd"
    expect_lacks "$s never runs the typecheck script" "npm run typecheck" "$cmd"
    if printf '%s' "$cmd" | grep -q -E 'npm test($| |&)' && ! printf '%s' "$cmd" | grep -q -F 'npm test --ignore-scripts'; then
        fail "$s runs a bare npm test, whose pretest hook runs codegen"
    else
        pass "$s runs no bare npm test"
    fi
done
expect_eq "engine waits for no codegen step" "1" "$(hs_waits_for_codegen engine; echo $?)"
expect_eq "a selection with ts needs the codegen step" "0" "$(hs_needs_codegen "engine
ts"; echo $?)"
expect_eq "a selection without a reader needs no codegen step" "1" "$(hs_needs_codegen "engine
harden-scope"; echo $?)"
expect_eq "the codegen step runs codegen" "./scripts/codegen.sh" "$(hs_suite_command codegen-step normal "$TMP")"
expect_has "fast docs still run freshness" "knowhow-generated" "$(printf '%s\n' docs/a.md | hs_select_suites '' '' '' '' fast)"
expect_has "freshness runs even for docs" "knowhow-generated" "$(printf '%s\n' docs/a.md | hs_select_suites)"
expect_eq "freshness compares with the cached rendering alone" "./scripts/check-knowhow-generated.sh --cached-only" "$(hs_suite_command knowhow-generated normal "$TMP")"
expect_eq "test-engine.sh runs both unit and integration targets by default" \
    "TEST_ARGS=(--no-fail-fast --lib --tests)" \
    "$(grep -E '^TEST_ARGS=\(' "$SCRIPT_DIR/../test-engine.sh" | head -n 1)"
expect_has "codegen changes run their fixtures" "codegen" "$(printf '%s\n' scripts/lib/codegen.sh | hs_select_suites)"
expect_eq "the codegen suite runs its hermetic fixtures" "rc=0; bash scripts/lib/codegen_test.sh || rc=1; bash scripts/lib/codegen_blocks_test.sh || rc=1; exit \$rc" "$(hs_suite_command codegen normal "$TMP")"
expect_has "block parser edits run codegen fixtures" "codegen" "$(printf '%s\n' scripts/lib/codegen_blocks.py | hs_select_suites)"
expect_has "engine build input edits run codegen fixtures" "codegen" "$(printf '%s\n' crates/lucidos-engine/build.rs | hs_select_suites)"
expect_has "fast engine build edits keep codegen fixtures" "codegen" "$(printf '%s\n' crates/lucidos-engine/build.rs | hs_select_suites '' '' '' '' fast)"

echo "suite selection"
# Path-selection assertions omit the unconditional freshness suite tested above.
# The compile inputs are a fixed list, so selection never depends on a build.
printf '%s\n' CHANGELOG.md crates/lucidos-core/src/llm/cc_menu_options.json \
    crates/lucidos-api/src/api/sdk_iframe.css \
    crates/lucidos-app/src/components/settings/LocaleSection.tsx \
    crates/lucidos-app/src/store/actions/preferences.ts crates/lucidos-app/tauri.conf.json > "$TMP/inputs"
# The engine files the CLI's own source includes, as `start` records them.
printf '%s\n' crates/lucidos-core/src/llm/cc_menu_options.json > "$TMP/cli-inputs"
# The files a Vitest test reads, as `start` records them from hs_vitest_inputs.
printf '%s\n' crates/lucidos-api/src/api \
    crates/lucidos-core/src/engine/event_bus_system_event.rs .claude/rules/frontend.md \
    | hs_normalize_paths "$TMP" > "$TMP/vitest-inputs"
# A workspace graph shaped like the real one, as `start` records it: the engine
# has four dependents, and the gateway, app and CLI have none.
printf 'lucidos-agent-codex\tcrates/lucidos-agent-codex\tlucidos-engine lucidos-core\nlucidos-agent-loop\tcrates/lucidos-agent-loop\tlucidos-engine lucidos-core\nlucidos-agent-pi\tcrates/lucidos-agent-pi\tlucidos-engine lucidos-core\nlucidos-agent-sandbox\tcrates/lucidos-agent-sandbox\t\nlucidos-agent-session\tcrates/lucidos-agent-session\tlucidos-engine lucidos-core\nlucidos-api\tcrates/lucidos-api\tlucidos-engine\nlucidos-api-proxy\tcrates/lucidos-api-proxy\tlucidos-engine lucidos-core\nlucidos-api-threads\tcrates/lucidos-api-threads\tlucidos-engine lucidos-core\nlucidos-app\tcrates/lucidos-app\tlucidos-home\nlucidos-capabilities\tcrates/lucidos-capabilities\t\nlucidos-chat\tcrates/lucidos-chat\tlucidos-engine lucidos-core\nlucidos-cli\tcrates/lucidos-cli\tlucidos-capabilities lucidos-home\nlucidos-content\tcrates/lucidos-content\tlucidos-store\nlucidos-e2e\tcrates/lucidos-e2e\tlucidos-engine lucidos-local-token\nlucidos-events\tcrates/lucidos-events\tlucidos-home\nlucidos-core\tcrates/lucidos-core\tlucidos-store lucidos-home lucidos-local-token\nlucidos-engine\tcrates/lucidos-engine\tlucidos-core lucidos-content lucidos-snapshot lucidos-llm\nlucidos-engine-bin\tcrates/lucidos-engine-bin\tlucidos-agent-codex lucidos-agent-loop lucidos-agent-pi lucidos-agent-session lucidos-api lucidos-api-proxy lucidos-api-threads lucidos-chat lucidos-engine lucidos-local-token lucidos-llm-providers lucidos-runtime lucidos-tools\nlucidos-llm\tcrates/lucidos-llm\tlucidos-store\nlucidos-llm-providers\tcrates/lucidos-llm-providers\tlucidos-engine lucidos-core\nlucidos-runtime\tcrates/lucidos-runtime\tlucidos-engine lucidos-core\nlucidos-snapshot\tcrates/lucidos-snapshot\tlucidos-store\nlucidos-store\tcrates/lucidos-store\tlucidos-events lucidos-agent-sandbox lucidos-home lucidos-local-token\nlucidos-tools\tcrates/lucidos-tools\tlucidos-engine lucidos-core\nlucidos-gateway\tcrates/lucidos-gateway\tlucidos-gateway-base lucidos-gateway-storage lucidos-home\nlucidos-gateway-base\tcrates/lucidos-gateway-base\tlucidos-home\nlucidos-gateway-storage\tcrates/lucidos-gateway-storage\tlucidos-gateway-base\nlucidos-home\tcrates/lucidos-home\t\nlucidos-local-token\tcrates/lucidos-local-token\tlucidos-home\n' > "$TMP/sel-graph"
printf 'CHANGELOG.md\tcrates/lucidos-engine\ncrates/lucidos-llm-providers/src/llm/openai/responses.rs\tcrates/lucidos-core\ncrates/lucidos-llm-providers/src/llm/openai/responses.rs\tcrates/lucidos-engine\n' > "$TMP/sel-owners"
ALL_SUITES="lint-static lint-rust crates gateway cli app-lib eval core engine agents confinement"
select_cfg() { # [drift-file] [tier]
    hs_select_suites "$TMP/inputs" "$TMP/cli-inputs" "$TMP/vitest-inputs" "${1:-}" "${2:-}" "" "" "$TMP/sel-graph" "$TMP/sel-owners" | sed '/^knowhow-generated$/d' | tr '\n' ' ' | sed 's/ $//'
}
select_for() { printf '%s\n' "$@" | select_cfg; }
expect_eq "an agent edit skips the lower engine suite" "lint-static lint-rust crates eval agents" \
    "$(select_for crates/lucidos-chat/src/engine/chat/mod.rs)"
expect_eq "a root package edit runs both binary suites" "lint-static lint-rust crates eval" "$(select_for crates/lucidos-engine-bin/src/main.rs)"
expect_eq "an engine edit" "lint-static lint-rust crates eval engine agents" "$(select_for crates/lucidos-engine/src/a.rs)"
expect_eq "a core edit runs all three libraries" "lint-static lint-rust crates eval core engine agents" \
    "$(select_for crates/lucidos-core/src/a.rs)"
expect_eq "Cargo.lock" "$ALL_SUITES" "$(select_for Cargo.lock)"
expect_eq "Cargo.toml" "lint-static lint-rust crates eval engine agents" "$(select_for crates/lucidos-engine/Cargo.toml)"
# The files that configure every build, and the fail-safe cases, select every
# crate and lint the whole workspace.
for p in Cargo.lock Cargo.toml .cargo/config.toml rust-toolchain.toml clippy.toml Makefile crates/vendor/x/src/lib.rs; do
    expect_eq "$p selects every crate's suite" "$ALL_SUITES" "$(select_for "$p" crates/lucidos-gateway/src/a.rs)"
done
expect_eq "a .rs outside every member selects every crate" "$ALL_SUITES" "$(select_for tools/x.rs)"
expect_eq "an empty graph selects every crate" "$ALL_SUITES" \
    "$(printf '%s\n' crates/lucidos-gateway/src/a.rs | hs_select_suites "$TMP/inputs" "$TMP/cli-inputs" "$TMP/vitest-inputs" "" "" "" "" /dev/null /dev/null | sed '/^knowhow-generated$/d' | tr '\n' ' ' | sed 's/ $//')"
expect_eq "a missing graph selects every crate" "$ALL_SUITES" \
    "$(printf '%s\n' crates/lucidos-gateway/src/a.rs | hs_select_suites "$TMP/inputs" "" "" "" "" "" "" /nonexistent /nonexistent | sed '/^knowhow-generated$/d' | tr '\n' ' ' | sed 's/ $//')"
expect_eq "a gateway edit skips the engine and every other crate" "lint-static lint-rust gateway" "$(select_for crates/lucidos-gateway/src/a.rs)"
expect_eq "a gateway library edit tests that library and the gateway" "lint-static lint-rust crates gateway" \
    "$(select_for crates/lucidos-gateway-base/src/auth.rs)"
expect_eq "a storage library edit tests that library and the gateway" "lint-static lint-rust crates gateway" \
    "$(select_for crates/lucidos-gateway-storage/src/trash.rs)"
expect_eq "a small crate edit tests the small crates and the CLI above it" "lint-static lint-rust crates cli" "$(select_for crates/lucidos-capabilities/Cargo.toml)"
expect_eq "a shared crate reaches every crate that depends on it" "lint-static lint-rust crates gateway cli app-lib eval core engine agents" \
    "$(select_for crates/lucidos-home/src/a.rs)"
expect_eq "a provider leaf edit selects its library, source readers and root binary" "lint-static lint-rust crates eval core engine agents" \
    "$(select_for crates/lucidos-llm-providers/src/llm/openai/responses.rs)"
expect_eq "an eval source edit runs the root binary suites" "lint-static lint-rust crates eval" "$(select_for crates/lucidos-engine-bin/src/bin/lucidos-eval/a.rs)"
expect_eq "an e2e edit lints and runs no suite" "lint-static lint-rust" "$(select_for crates/lucidos-e2e/tests/a.rs)"
expect_eq "ORT download policy" "$ALL_SUITES ort-download" "$(select_for crates/vendor/ort-sys/build.rs)"
expect_eq "ORT mirror tests" "lint-static ort-download" "$(select_for scripts/lib/onnxruntime_mirror_test.sh)"

expect_eq ".shellcheckrc" "lint-static" "$(select_for .shellcheckrc)"
expect_eq "an app compile input runs the app tests, and the gateway pins it" "lint-static lint-rust gateway app-lib first-paint" "$(select_for crates/lucidos-app/tauri.conf.json)"
expect_eq "migration" "lint-static lint-rust crates eval core engine agents" "$(select_for crates/lucidos-store/migrations/1_x.sql)"
expect_eq "app crate" "lint-static lint-rust app-lib" "$(select_for crates/lucidos-app/src/lib.rs)"
expect_eq "cli crate" "lint-static lint-rust cli" "$(select_for crates/lucidos-cli/src/main.rs)"
expect_eq "a CLI include runs the CLI tests" "lint-static lint-rust crates cli eval core engine agents" \
    "$(select_for crates/lucidos-core/src/llm/cc_menu_options.json)"
expect_eq "no cli-inputs file" "lint-static lint-rust crates eval core engine agents" \
    "$(printf '%s\n' crates/lucidos-core/src/llm/cc_menu_options.json | hs_select_suites "$TMP/inputs" "" "" "" "" "" "" "$TMP/sel-graph" "$TMP/sel-owners" | sed '/^knowhow-generated$/d' | tr '\n' ' ' | sed 's/ $//')"
expect_eq "a compiled-in markdown file" "lint-static lint-rust crates eval engine agents" "$(select_for CHANGELOG.md)"
expect_eq "no compile-inputs file" "" "$(printf '%s\n' CHANGELOG.md | hs_select_suites | sed '/^knowhow-generated$/d' | tr '\n' ' ')"
expect_eq "a capability manifest change runs the CLI tests" "lint-static lint-rust crates cli" \
    "$(select_for crates/lucidos-capabilities/src/lib.rs)"
printf 'drift\n' > "$TMP/drift"
expect_eq "generated drift runs the TS suite" "lint-static lint-rust crates eval engine agents ts" \
    "$(printf '%s\n' crates/lucidos-engine/src/x.rs | select_cfg "$TMP/drift")"
: > "$TMP/no-drift"
expect_eq "no generated drift leaves the TS suite out" "lint-static lint-rust crates eval engine agents" \
    "$(printf '%s\n' crates/lucidos-engine/src/x.rs | select_cfg "$TMP/no-drift")"

echo "generated drift"
# A stub stands in for scripts/codegen.sh: it answers each fingerprint and
# cached rendering from the environment, and logs every render.
DRIFT_REPO="$TMP/drift-repo"
git init -q -b main "$DRIFT_REPO"
git -C "$DRIFT_REPO" -c user.email=t@example.com -c user.name=t commit -q --allow-empty -m base
cat > "$TMP/codegen-stub" <<'STUB'
#!/bin/bash
case "${1:-}" in
    --fingerprint)
        shift
        step=""
        if [ "${1:-}" = "--step" ]; then step=$2; shift 2; fi
        if [ -n "${1:-}" ]; then echo "$STUB_BASE_FP"; else echo "$STUB_HEAD_FP"; fi ;;
    --cache-dir)
        shift
        step=""
        if [ "${1:-}" = "--step" ]; then step=$2; shift 2; fi
        if [ "$step" = "wire" ] && [ -n "${STUB_WIRE_BASE_DIR:-}" ]; then
            if [ -n "${1:-}" ]; then dir=$STUB_WIRE_BASE_DIR; else dir=$STUB_WIRE_HEAD_DIR; fi
        else
            if [ -n "${1:-}" ]; then dir=$STUB_BASE_DIR; else dir=$STUB_HEAD_DIR; fi
        fi
        [ -d "$dir" ] && echo "$dir" ;;
    "") echo rendered >> "$STUB_LOG" ;;
esac
STUB
chmod +x "$TMP/codegen-stub"
mkdir -p "$TMP/render-base" "$TMP/render-same" "$TMP/render-other"
echo "export const A = 1;" > "$TMP/render-base/a.ts"
echo "export const A = 1;" > "$TMP/render-same/a.ts"
echo "export const A = 2;" > "$TMP/render-other/a.ts"
drift_for() { # <base-fp> <head-fp> <base-dir> <head-dir>
    HS_CODEGEN="$TMP/codegen-stub" STUB_BASE_FP=$1 STUB_HEAD_FP=$2 STUB_BASE_DIR=$3 STUB_HEAD_DIR=$4 \
        STUB_LOG="$TMP/render-log" hs_generated_drift "$DRIFT_REPO" 2>/dev/null
}
: > "$TMP/render-log"
expect_eq "an unchanged fingerprint is no drift" "" "$(drift_for f1 f1 "$TMP/render-base" "$TMP/render-base")"
expect_eq "an unchanged fingerprint renders nothing" "" "$(cat "$TMP/render-log")"
expect_eq "a new fingerprint with the same output is no drift" "" \
    "$(drift_for f1 f2 "$TMP/render-base" "$TMP/render-same")"
expect_eq "a new fingerprint renders the branch" "rendered" "$(cat "$TMP/render-log")"
expect_eq "a changed output is drift" "drift" "$(drift_for f1 f2 "$TMP/render-base" "$TMP/render-other")"
expect_eq "wire-only changed output is drift" "drift" \
    "$(STUB_WIRE_BASE_DIR="$TMP/render-base" STUB_WIRE_HEAD_DIR="$TMP/render-other" drift_for f1 f2 "$TMP/render-base" "$TMP/render-same")"
expect_eq "no rendering for the base is drift" "drift" "$(drift_for f1 f2 "$TMP/absent" "$TMP/render-same")"
expect_eq "shell" "lint-static" "$(select_for scripts/foo.sh)"
expect_eq "Makefile" "$ALL_SUITES" "$(select_for Makefile)"
expect_eq "installer" "lint-static gateway install" "$(select_for install.sh)"
expect_eq "installer: service.sh" "lint-static gateway install" "$(select_for scripts/lib/service.sh)"
for f in uninstall.sh scripts/lib/stage_runtime.sh \
    scripts/lib/stage_runtime_test.sh scripts/lib/stage_runtime_linux_smoke.sh \
    scripts/build-headless.sh scripts/lib/install_test.sh \
    scripts/lib/headless_tarball.sh scripts/lib/install_common.sh \
    scripts/sync-installer-libs.sh scripts/lib/sync_installer_libs_test.sh; do
    expect_eq "installer: $f" "lint-static install" "$(select_for "$f")"
done
for f in scripts/lib/stage_runtime_linux.py scripts/lib/stage_runtime_linux_test.py; do
    expect_eq "Linux closure: $f" "install" "$(select_for "$f")"
done
expect_eq "a script both crates pin" "lint-static gateway engine-filtered" \
    "$(select_for scripts/lib/workspace_constants.sh)"
expect_eq "a script the engine pins" "lint-static engine-filtered" "$(select_for scripts/status.sh)"
expect_eq "a gateway edit subsumes the gateway pins" "lint-static lint-rust gateway install" \
    "$(select_for install.sh crates/lucidos-gateway/src/a.rs)"
expect_eq "release script" "lint-static release" "$(select_for scripts/release.sh)"
expect_eq "Beta state selects its release tests" "release" "$(select_for scripts/lib/release_channel_state.py)"
expect_eq "feed composer selects its release tests" "release" "$(select_for scripts/lib/update_channel_feed.cjs)"
expect_eq "preferences" "lint-static lint-rust app-lib ts first-paint" "$(select_for crates/lucidos-app/src/store/actions/preferences.ts)"
expect_eq "proc tree" "lint-static harden-suites" "$(select_for scripts/lib/proc_tree.sh)"
expect_eq "release" "lint-static release" "$(select_for scripts/lib/release_draft.sh)"
expect_eq "self" "lint-static harden-suites" "$(select_for scripts/lib/harden_suites.sh)"
expect_eq "fast tier keeps estimate guards" "rung-estimates" "$(hs_fast_tier_suite rung-estimates)"
expect_eq "rung estimator tests" "rung-estimates" "$(select_for .agents/skills/update-lucidos-models/test_estimate_rungs.py)"
expect_eq "rung input refresh" "rung-estimates" "$(select_for docs/plans/rung-estimate-inputs/aa_coding.csv)"
expect_has "rung suite runs Python regressions" "unittest discover" "$(hs_suite_command rung-estimates normal "$TMP")"
expect_eq "harden scope" "lint-static harden-scope" "$(select_for scripts/harden-scope.sh)"
expect_eq "harden scope test" "lint-static harden-scope" "$(select_for scripts/lib/harden_scope_test.sh)"
expect_eq "the sandbox crate runs the confinement tests" "lint-static lint-rust crates eval core engine agents confinement" \
    "$(select_for crates/lucidos-agent-sandbox/src/lib.rs)"
for f in crates/lucidos-store/src/core/agent_sandbox.rs crates/lucidos-store/src/runtime/agent_sandbox_tests.rs \
    crates/lucidos-runtime/src/runtime/python.rs crates/lucidos-runtime/src/runtime/browser/session.rs \
    crates/lucidos-runtime/src/runtime/browser/mod.rs; do
    suites="lint-static lint-rust crates eval agents confinement"
    case "$f" in crates/lucidos-store/*) suites="lint-static lint-rust crates eval core engine agents confinement" ;; esac
    expect_eq "engine sandbox wiring: $f" "$suites" "$(select_for "$f")"
done
expect_eq "another engine runtime file skips the confinement tests" "lint-static lint-rust crates eval agents" \
    "$(select_for crates/lucidos-runtime/src/runtime/python_tests.rs)"
expect_eq "the confined Claude profile runs the confinement tests" "lint-static lint-rust cli confinement" \
    "$(select_for crates/lucidos-cli/src/claude_profile.rs)"
for f in crates/lucidos-agent-codex/src/codex.rs crates/lucidos-agent-session/src/engine/agent_session.rs \
    crates/lucidos-agent-loop/src/engine/draft_submission.rs \
    crates/lucidos-engine-bin/tests/{coding_executor_tests,event_wait_integration,lane_model_wait_integration,runtime_integration_tests}.rs; do
    expect_has "real agent launches: $f" confinement "$(select_for "$f")"
done
for f in scripts/confinement-tests.sh scripts/lib/confinement_tests_test.sh; do
    expect_eq "the confinement runner: $f" "lint-static confinement" "$(select_for "$f")"
done
expect_eq "ts" "ts first-paint" "$(select_for crates/lucidos-app/src/a.ts)"
expect_eq "css" "vite first-paint" "$(select_for crates/lucidos-app/src/a.css)"
expect_eq "sdk iframe css" "lint-static lint-rust crates eval agents vitest" "$(select_for crates/lucidos-api/src/api/sdk_iframe.css)"
expect_eq "a Rust file a Vitest test reads" "lint-static lint-rust crates eval core engine agents vitest" \
    "$(select_for crates/lucidos-core/src/engine/event_bus_system_event.rs)"
expect_eq "a Rust file no Vitest test reads" "lint-static lint-rust crates eval engine agents" "$(select_for crates/lucidos-engine/src/engine/other.rs)"
expect_eq "a rule a Vitest test reads" "vitest" "$(select_for .agents/rules/frontend.md)"
expect_eq "a deleted file under a named directory" "lint-static lint-rust crates eval agents vitest" \
    "$(select_for crates/lucidos-api/src/api/gone.rs)"
expect_eq "ts already runs Vitest" "lint-static lint-rust crates eval core engine agents ts first-paint" \
    "$(select_for crates/lucidos-core/src/engine/event_bus_system_event.rs crates/lucidos-app/src/a.ts)"
expect_eq "vitest stays selected on a >64KB path list under pipefail" "vitest" \
    "$(bash -c 'set -uo pipefail; source "$1"; { echo ".agents/rules/frontend.md"; awk "BEGIN { for (i = 0; i < 2000; i++) printf \"docs/plans/2026-01-01-long-plan-name-%04d-padding-to-exceed-pipe-buf.md\\n\", i }"; } | hs_select_suites "$2" "$3" "$4" "" "" "" "" "$5" "$6" | sed "/^knowhow-generated$/d" | tr "\n" " " | sed "s/ $//"' _ "$SCRIPT_DIR/harden_suites.sh" "$TMP/inputs" "$TMP/cli-inputs" "$TMP/vitest-inputs" "$TMP/sel-graph" "$TMP/sel-owners")"

echo "the main-check coverage probe result"
for v in here another-host; do
    if hs_main_check_covers "$v"; then pass "$v covers the round"; else fail "$v covers the round"; fi
done
for v in off "" fast unknown; do
    if hs_main_check_covers "$v"; then fail "'$v' must not cover the round"; else pass "'$v' keeps the full round"; fi
done

echo "a round a main check covers"
# A touched spec file, so the e2e suites can be selected at all.
printf 'chat.spec.ts\n' > "$TMP/sel-touched"
select_with() { # <covered: 0|1> <path>...
    local covered=$1
    shift
    printf '%s\n' "$@" | HS_MAIN_CHECK_COVERED="${covered#0}" hs_select_suites "$TMP/inputs" "$TMP/cli-inputs" \
        "$TMP/vitest-inputs" "" "" "$TMP/sel-touched" "" "$TMP/sel-graph" "$TMP/sel-owners" \
        | sed '/^knowhow-generated$/d' | tr '\n' ' ' | sed 's/ $//'
}
select_covered() { select_with 1 "$@"; }
expect_eq "covered: an engine edit runs the guard and touched-module tests" \
    "lint-static lint-rust engine-touched" "$(select_covered crates/lucidos-engine/src/a.rs)"
expect_eq "covered: a gateway edit leaves the gateway suite to the main check" \
    "lint-static lint-rust engine-touched" "$(select_covered crates/lucidos-gateway/src/a.rs)"
expect_eq "covered: a small crate the diff touches runs its own suite" \
    "lint-static lint-rust crates engine-touched" "$(select_covered crates/lucidos-capabilities/src/lib.rs)"
expect_eq "covered: a docs edit skips Rust engine-touched" \
    "" "$(select_covered docs/a.md)"
expect_eq "covered: a CSS-only edit skips Rust engine-touched" \
    "vite first-paint" "$(select_covered crates/lucidos-app/src/a.css)"
expect_eq "covered: the frontend skips Rust engine-touched and touched specs" \
    "ts first-paint" "$(select_covered crates/lucidos-app/src/a.ts)"
expect_eq "covered: knowhow still runs engine-touched" \
    "engine-touched" "$(select_covered system-knowhow/a.md)"
expect_eq "covered: the release suite stays without Rust engine-touched" \
    "lint-static release" "$(select_covered scripts/release.sh)"
expect_eq "covered: a changed script library runs its own test without Rust" \
    "lint-static script-libs" "$(select_covered scripts/lib/flock.sh)"
expect_eq "covered: the confinement suite stays" \
    "lint-static lint-rust engine-touched confinement" "$(select_covered crates/lucidos-runtime/src/runtime/python.rs)"

# I2: whatever a covered round drops, the main check runs.
for p in crates/lucidos-engine/src/a.rs crates/lucidos-gateway/src/a.rs crates/lucidos-capabilities/src/lib.rs \
    crates/lucidos-cli/src/main.rs crates/lucidos-app/src/lib.rs crates/lucidos-engine-bin/src/bin/lucidos-eval/a.rs Cargo.lock \
    crates/lucidos-app/src/a.ts system-knowhow/a.md scripts/status.sh scripts/lib/flock.sh scripts/release.sh \
    install.sh crates/lucidos-runtime/src/runtime/python.rs docs/a.md; do
    lost=""
    for s in $(select_with 0 "$p"); do
        case " $(select_covered "$p") $HS_MAIN_CHECK_RUNS " in
            *" $s "*) ;;
            *) lost="$lost $s" ;;
        esac
    done
    expect_eq "covered: $p drops only what the main check runs" "" "$lost"
done
for s in $HS_MAIN_CHECK_CRATE_SUITES; do
    case " $HS_MAIN_CHECK_RUNS " in
        *" $s "*) pass "the main check's crates job runs $s" ;;
        *) fail "the crates job runs $s, but the covered round does not count on it" ;;
    esac
done

echo "the engine module filters"
module_filters() { printf '%s\n' "$@" | hs_engine_module_filters; }
expect_eq "a module file" "engine::git_ops::restart_detection" \
    "$(module_filters crates/lucidos-engine/src/engine/git_ops/restart_detection.rs)"
expect_eq "a mod.rs names its directory" "engine::git_ops" "$(module_filters crates/lucidos-engine/src/engine/git_ops/mod.rs)"
expect_eq "a _tests sibling names the module it tests" "engine::change_ops" \
    "$(module_filters crates/lucidos-engine/src/engine/change_ops_tests.rs)"
expect_eq "a file in a _tests directory names the module it tests" "engine::git_ops" \
    "$(module_filters crates/lucidos-engine/src/engine/git_ops_tests/branch_queries.rs)"
expect_eq "an api file" "api::history" "$(module_filters crates/lucidos-api-threads/src/api/history.rs)"
expect_eq "the crate root names no module" "" "$(module_filters crates/lucidos-engine/src/lib.rs)"
expect_eq "a migration names the migration tests" "migration_tests" \
    "$(module_filters crates/lucidos-store/migrations/1_x.sql)"
expect_eq "integration test files do not emit bogus module filters" "" \
    "$(module_filters crates/lucidos-core/tests/event_bus_tests/wake_mode.rs crates/lucidos-store/tests/mod_tests.rs crates/lucidos-core/tests/common/mod.rs)"
expect_eq "other paths name nothing, and a module is named once" "api::history" \
    "$(module_filters crates/lucidos-gateway/src/a.rs crates/lucidos-api-threads/src/api/history.rs crates/lucidos-api-threads/src/api/history_tests.rs)"

echo "fast tier selection (an integrated sub-thread)"
select_fast() { printf '%s\n' "$@" | select_cfg "" fast; }
expect_eq "fast: an engine edit runs the lint, not the engine suite" "lint-static lint-rust" "$(select_fast crates/lucidos-engine/src/a.rs)"
expect_eq "fast: the app crate drops its tests" "lint-static lint-rust" "$(select_fast crates/lucidos-app/src/lib.rs)"
expect_eq "fast: the cli crate drops its tests" "lint-static lint-rust" "$(select_fast crates/lucidos-cli/src/main.rs)"
expect_eq "fast: ts keeps tsc, Vitest and vite build, drops first-paint" "ts" "$(select_fast crates/lucidos-app/src/a.ts)"
expect_eq "fast: css keeps vite build" "vite" "$(select_fast crates/lucidos-app/src/a.css)"
expect_eq "fast: a rule a Vitest test reads keeps Vitest" "vitest" "$(select_fast .agents/rules/frontend.md)"
expect_eq "fast: shell keeps the shell lint" "lint-static" "$(select_fast scripts/foo.sh)"
expect_eq "fast: the installer drops its suites" "lint-static" "$(select_fast install.sh)"
expect_eq "fast: the release path drops its suites" "lint-static" "$(select_fast scripts/release.sh)"
expect_eq "fast: an engine pin drops the filtered engine tests" "lint-static" "$(select_fast scripts/status.sh)"
expect_eq "fast: knowhow drops the filtered engine tests" "" "$(select_fast system-knowhow/a.md)"
expect_eq "fast: the script tests stay" "lint-static harden-scope" "$(select_fast scripts/harden-scope.sh)"
expect_eq "fast: the confinement tests wait for the parent" "lint-static lint-rust" "$(select_fast crates/lucidos-agent-sandbox/src/lib.rs)"
expect_eq "fast: mixed engine and ts" "lint-static lint-rust ts" \
    "$(select_fast crates/lucidos-engine/src/a.rs crates/lucidos-app/src/a.ts)"
expect_eq "full is the default tier" "lint-static lint-rust crates eval engine agents" \
    "$(printf '%s\n' crates/lucidos-engine/src/a.rs | select_cfg "")"
expect_eq "fast: generated drift keeps the TS suite" "lint-static lint-rust ts" \
    "$(printf '%s\n' crates/lucidos-engine/src/a.rs | select_cfg "$TMP/drift" fast)"
expect_eq "an unknown tier is the full tier" "full" "$(hs_normalize_tier banana)"
expect_eq "fast normalizes to fast" "fast" "$(hs_normalize_tier fast)"

echo "vitest inputs, scanned from this checkout"
CHECKOUT="$(cd "$SCRIPT_DIR/../.." && pwd)"
VI="$(hs_vitest_inputs "$CHECKOUT")"
expect_has "the event enum the coverage test reads" "crates/lucidos-events/src/engine/event_bus_system_event.rs" "$VI"
expect_has "the stylesheet the CSS parse test reads" "crates/lucidos-api/src/api/sdk_iframe.css" "$VI"
expect_lacks "no path escapes the checkout" "../" "$VI"
VI_CONFIGURED="$(GIT_CONFIG_COUNT=2 GIT_CONFIG_KEY_0=grep.lineNumber GIT_CONFIG_VALUE_0=true \
    GIT_CONFIG_KEY_1=grep.column GIT_CONFIG_VALUE_1=true hs_vitest_inputs "$CHECKOUT")"
expect_eq "a git config cannot change the scan" "$VI" "$VI_CONFIGURED"
expect_eq "ts subsumes css" "ts first-paint" "$(select_for crates/lucidos-app/src/a.ts crates/lucidos-app/src/a.css)"
expect_eq "locale" "lint-static lint-rust app-lib ts first-paint" \
    "$(select_for crates/lucidos-app/src/components/settings/LocaleSection.tsx)"
expect_eq "knowhow" "engine-filtered" "$(select_for system-knowhow/a.md)"
expect_eq "an engine edit subsumes filters" "lint-static lint-rust crates eval engine agents" "$(select_for system-knowhow/a.md crates/lucidos-engine/src/a.rs)"
expect_eq "docs only" "" "$(select_for docs/a.md docs/b.md)"
expect_eq "an SDK source" "ts first-paint" "$(select_for packages/lucidos-sdk/src/a.ts)"
expect_eq "the lockfile" "first-paint" "$(select_for package-lock.json)"
expect_eq "a system widget" "first-paint" "$(select_for system-widgets/a/index.html)"
expect_eq "an app Rust file is no first-paint input" "lint-static lint-rust app-lib" "$(select_for crates/lucidos-app/src/a.rs)"
# The row must cover every root the growth check reads, so read them from it.
FP_ROOTS="$(sed -n "s/^export const ARCHIVE_PATHS = \[\(.*\)\];$/\1/p" "$CHECKOUT/crates/lucidos-app/first-paint-growth.mjs" | tr -d "' " | tr ',' ' ')"
expect_has "the growth check's roots were read" "crates/lucidos-app" "$FP_ROOTS"
for root in $FP_ROOTS; do
    expect_has "first-paint root $root selects the suite" "first-paint" "$(select_for "$root" "$root/a.js")"
done

echo "engine filters"
expect_eq "knowhow filters" \
    "always_loaded_context_stays_under_budget system_knowhow_descriptions_stay_routing_sized the_plugins_knowhow value_pins_tests" \
    "$(printf '%s\n' crates/a.ts system-knowhow/a.md | hs_engine_filters)"
expect_eq "an engine-pinned script runs the pins alone" "value_pins_tests" \
    "$(printf '%s\n' scripts/status.sh | hs_engine_filters)"
expect_eq "SDK appearance contract runs its engine guard tests" \
    "reads_a_pre_grid_scale_name_as_the_sdk_does the_theme_seed_key_the_sdk_reads_is_the_one_this_route_writes" \
    "$(printf '%s\n' packages/lucidos-sdk/src/appearance.ts | hs_engine_filters)"
expect_eq "no knowhow, no filters" "" "$(printf '%s\n' crates/a.ts | hs_engine_filters)"

echo "pinned paths, scanned from this checkout"
# Each list must name exactly the non-knowhow files its pin test reads, so a
# new pin row cannot go unselected.
pin_test_paths() { # <rust file>
    grep -o -E '"(scripts/[^"]+|install\.sh|README\.md|crates/[^"]+)"' "$CHECKOUT/$1" | tr -d '"' | sort -u | tr '\n' ' '
}
sorted_words() { # <space-separated list>
    printf '%s\n' "$1" | tr ' ' '\n' | sed '/^$/d' | sort -u | tr '\n' ' '
}
expect_eq "HS_GATEWAY_PINNED names what the gateway pins read" "$(sorted_words "$HS_GATEWAY_PINNED")" \
    "$(pin_test_paths crates/lucidos-gateway/src/value_pins_tests.rs)"
expect_eq "HS_ENGINE_PINNED names what the engine pins read" "$(sorted_words "$HS_ENGINE_PINNED")" \
    "$(pin_test_paths crates/lucidos-api/src/value_pins_tests.rs)"

echo "source includes"
SRC="$TMP/src"
mkdir -p "$SRC/crates/c/src/api" "$SRC/crates/c/assets"
: > "$SRC/crates/c/Cargo.toml"
cat > "$SRC/crates/c/src/api/a.rs" << 'EOF'
const A: &str = include_str!("../../assets/a.css");
const B: &[u8] = include_bytes!(
    "../../../../CHANGELOG.md"
);
const C: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/c.json"));
// prose that says include_str! without a literal is not an include
EOF
git -C "$SRC" init -q && git -C "$SRC" add -A
expect_eq "every include form resolves" "CHANGELOG.md crates/c/assets/a.css crates/c/assets/c.json" \
    "$(hs_source_includes "$SRC" | tr '\n' ' ' | sed 's/ $//')"
mkdir -p "$SRC/crates/d/src"
: > "$SRC/crates/d/Cargo.toml"
echo 'const D: &str = include_str!("../../c/src/api/a.rs");' > "$SRC/crates/d/src/d.rs"
git -C "$SRC" add -A
expect_eq "a pathspec narrows to one crate" "crates/c/src/api/a.rs" \
    "$(hs_source_includes "$SRC" 'crates/d/*.rs' | tr '\n' ' ' | sed 's/ $//')"

echo "test-only includes"
# A path every include site of which is a test fn selects that test. Any
# production site keeps it a production input, which selects the Rust suite.
INC="$TMP/inc"
mkdir -p "$INC/crates/lucidos-engine/src" "$INC/crates/lucidos-cli/src" "$INC/crates/other/src" "$INC/docs"
: > "$INC/crates/lucidos-engine/Cargo.toml"
: > "$INC/crates/lucidos-cli/Cargo.toml"
: > "$INC/crates/other/Cargo.toml"
cat > "$INC/crates/lucidos-engine/src/a.rs" << 'EOF'
const MODULE: &str = include_str!("../../../docs/module-const.md");

fn helper() -> &'static str {
    include_str!("../../../docs/helper.md")
}

pub fn production() -> usize {
    let text = include_str!("../../../docs/mixed.md");
    text.len()
}

#[cfg(test)]
mod tests {
    const IN_TESTS_MOD: &str = include_str!("../../../docs/tests-mod-const.md");

    /// A doc comment between the attribute and the fn.
    #[test]
    fn reads_the_test_doc() {
        assert!(include_str!("../../../docs/test-only.md").contains("x"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn reads_it_too() {
        let checks = [
            include_str!("../../../docs/test-only.md"),
            include_str!("../../../docs/mixed.md"),
        ];
        assert!(!checks.is_empty());
    }

    #[test]
    fn a_const_in_a_test_fn() {
        const LOCAL: &str = include_str!("../../../docs/fn-const.md");
        assert!(!LOCAL.is_empty());
    }

    #[test]
    fn names_a_build_input() {
        assert!(!include_str!("../../../docs/built.md").is_empty());
    }
}
EOF
echo 'fn main() { println!("cargo:rerun-if-changed=../../docs/built.md"); }' > "$INC/crates/lucidos-engine/build.rs"
cat > "$INC/crates/lucidos-cli/src/c.rs" << 'EOF'
#[test]
fn the_cli_reads_it() {
    assert!(!include_str!("../../../docs/cli-test.md").is_empty());
}
EOF
cat > "$INC/crates/other/src/o.rs" << 'EOF'
#[test]
fn a_crate_without_a_suite() {
    assert!(!include_str!("../../../docs/other.md").is_empty());
}
EOF
cat > "$INC/crates/lucidos-engine/src/main.rs" << 'EOF'
#[test]
fn a_bin_target_test() {
    assert!(!include_str!("../../../docs/bin-test.md").is_empty());
}
EOF
git -C "$INC" init -q && git -C "$INC" add -A
site_of() { hs_include_sites "$INC" | awk -F '\t' -v p="docs/$1" '$1 == p { print $2 " " $3 }' | tr '\n' ',' | sed 's/,$//'; }
expect_eq "a module-level const is production" "prod " "$(site_of module-const.md)"
expect_eq "a helper fn is production" "prod " "$(site_of helper.md)"
expect_eq "a const in a test module is production" "prod " "$(site_of tests-mod-const.md)"
expect_eq "a test fn names itself" "test reads_it_too,test reads_the_test_doc" "$(site_of test-only.md)"
expect_eq "a const inside a test fn is the test's" "test a_const_in_a_test_fn" "$(site_of fn-const.md)"
expect_eq "a mixed path keeps both sites" "prod ,test reads_it_too" "$(site_of mixed.md)"
expect_eq "a test outside the lib target counts as production" "prod a_bin_target_test" "$(site_of bin-test.md)"

# The 400-byte lookahead window after an include may end inside a multibyte
# character. Two pads put the cut on either byte of a two-byte one.
MB="$TMP/multibyte"
mkdir -p "$MB/crates/lucidos-engine/src"
: > "$MB/crates/lucidos-engine/Cargo.toml"
accents="$(printf '\303\251%.0s' $(seq 300))"
for pad in 3 4; do
    printf '#[test]\nfn pad_%s() {\n    let _ = include_str!("pad-%s.md");\n    //%*s%s\n}\n' \
        "$pad" "$pad" "$((pad - 2))" '' "$accents" > "$MB/crates/lucidos-engine/src/pad_$pad.rs"
done
git -C "$MB" init -q && git -C "$MB" add -A
# Any UTF-8 locale the host lists, since a Linux host may lack en_US.UTF-8.
utf8="$(locale -a 2> /dev/null | grep -i -m 1 -E 'utf-?8$' || echo C)"
mb_out="$(LC_ALL="$utf8" hs_include_sites "$MB" 2> "$TMP/multibyte.err" | cut -f1-3 | tr '\t' ' ' | tr '\n' ',')"
expect_eq "a multibyte character in the window warns nothing" "" "$(cat "$TMP/multibyte.err")"
expect_eq "a multibyte character in the window keeps the include" \
    "crates/lucidos-engine/src/pad-3.md test pad_3,crates/lucidos-engine/src/pad-4.md test pad_4," "$mb_out"
hs_test_inputs "$INC" > "$TMP/test-inputs"
expect_eq "only test-only paths in suites of their own are test inputs" \
    "docs/cli-test.md cli | docs/fn-const.md engine-filtered a_const_in_a_test_fn | docs/test-only.md engine-filtered reads_it_too | docs/test-only.md engine-filtered reads_the_test_doc" \
    "$(tr '\t' ' ' < "$TMP/test-inputs" | sed 's/ $//' | awk '{ printf "%s%s", (NR > 1 ? " | " : ""), $0 }')"
hs_source_includes "$INC" > "$TMP/inc-inputs"
select_inc() { printf '%s\n' "$@" | hs_select_suites "$TMP/inc-inputs" '' '' '' '' '' "$TMP/test-inputs" | sed '/^knowhow-generated$/d' | tr '\n' ' ' | sed 's/ $//'; }
for doc in module-const.md helper.md tests-mod-const.md mixed.md built.md other.md bin-test.md; do
    expect_eq "docs/$doc selects every crate, no owner lists it" "$ALL_SUITES" "$(select_inc "docs/$doc")"
done
expect_eq "a .tsx plus a test-only doc runs that test, not the crate" "engine-filtered ts first-paint" \
    "$(select_inc crates/lucidos-app/src/a.tsx docs/test-only.md)"
expect_eq "the filter is each including test fn" "reads_it_too reads_the_test_doc" \
    "$(printf '%s\n' docs/test-only.md | hs_engine_filters "$TMP/test-inputs")"
expect_eq "knowhow filters come first" \
    "always_loaded_context_stays_under_budget system_knowhow_descriptions_stay_routing_sized the_plugins_knowhow value_pins_tests a_const_in_a_test_fn" \
    "$(printf '%s\n' docs/fn-const.md system-knowhow/a.md | hs_engine_filters "$TMP/test-inputs")"
expect_eq "a test-only CLI include runs the CLI suite" "cli" "$(select_inc docs/cli-test.md)"
expect_eq "a test-only include still voids an early result" "docs/test-only.md" \
    "$(printf '%s\n' docs/test-only.md | hs_unsafe_paths "$TMP/inc-inputs" 0)"

echo "test-only includes on this checkout"
# The diff that prompted this: a frontend fix plus a reworded plugins.md.
hs_source_includes "$CHECKOUT" > "$TMP/checkout-inputs"
hs_test_inputs "$CHECKOUT" > "$TMP/checkout-test-inputs"
plugins_selection="$(printf '%s\n' crates/lucidos-app/src/components/plugins/PluginDetailPage.tsx system-knowhow/plugins.md \
    | hs_select_suites "$TMP/checkout-inputs" '' '' '' '' '' "$TMP/checkout-test-inputs")"
expect_eq "plugins.md no longer selects the lint or the engine suite" "" \
    "$(printf '%s\n' "$plugins_selection" | grep -x -e lint-rust -e engine)"
expect_has "it selects the filtered engine run" "engine-filtered" "$plugins_selection"
expect_has "and the TS suite" "ts" "$plugins_selection"
expect_has "a plugins.md edit runs the plugin knowhow pins" "the_plugins_knowhow" \
    "$(printf '%s\n' system-knowhow/plugins.md | hs_engine_filters "$TMP/checkout-test-inputs")"

echo "the crate graph"
# A fixture workspace: home <- token <- engine <- eval, e2e (dev); home <- gateway, app, cli;
# caps <- cli (build). `cargo metadata` is a stub, so no cargo runs.
GRAPH_ROOT="$TMP/graph-root"
mkdir -p "$GRAPH_ROOT"
package_json() { # <name> [<dependency>[:<kind>]]...
    local name=$1 deps="" d dep kind
    shift
    for d in "$@"; do
        dep=${d%%:*}
        kind=null
        [ "$dep" = "$d" ] || kind="\"${d#*:}\""
        deps="$deps${deps:+,}{\"name\":\"$dep\",\"path\":\"$GRAPH_ROOT/crates/$dep\",\"kind\":$kind}"
    done
    deps="$deps${deps:+,}{\"name\":\"serde\",\"kind\":null}"
    printf '{"name":"%s","manifest_path":"%s/crates/%s/Cargo.toml","dependencies":[%s]}' "$name" "$GRAPH_ROOT" "$name" "$deps"
}
{
    printf '{"workspace_root":"%s","packages":[' "$GRAPH_ROOT"
    {
        package_json home
        package_json token home
        package_json caps
        package_json engine token home
        package_json eval engine token
        package_json e2e engine:dev token:dev
        package_json gateway home
        package_json app home
        package_json cli home caps:build
    } | sed 's/}{/},{/g'
    printf ']}'
} > "$TMP/metadata.json"
export HS_CARGO_METADATA_CMD="cat $TMP/metadata.json"
hs_crate_graph "$GRAPH_ROOT" > "$TMP/graph"
expect_eq "the graph lists each member with its directory and path dependencies" \
    "$(printf 'app\tcrates/app\thome|caps\tcrates/caps\t|cli\tcrates/cli\tcaps home|e2e\tcrates/e2e\tengine token|engine\tcrates/engine\thome token|eval\tcrates/eval\tengine token|gateway\tcrates/gateway\thome|home\tcrates/home\t|token\tcrates/token\thome')" \
    "$(tr '\n' '|' < "$TMP/graph" | sed 's/|$//')"
expect_eq "a failed cargo gives an empty graph" "" "$(HS_CARGO_METADATA_CMD="exit 1" hs_crate_graph "$GRAPH_ROOT")"
expect_eq "an unparsable answer gives an empty graph" "" "$(HS_CARGO_METADATA_CMD="echo not json" hs_crate_graph "$GRAPH_ROOT")"
unset HS_CARGO_METADATA_CMD

echo "compile owners"
# A dep-info file belongs to the member whose own sources it lists, whatever its name.
OWNERS_DEPS="$TMP/owners-target/debug/deps"
mkdir -p "$OWNERS_DEPS"
cat > "$OWNERS_DEPS/engine-abc.d" << DEPINFO
$GRAPH_ROOT/target/debug/deps/libengine-abc.rmeta: crates/engine/src/lib.rs crates/engine/src/../../../CHANGELOG.md /outside/registry/serde/src/lib.rs $GRAPH_ROOT/crates/engine/migrations/1_x.sql

crates/engine/src/lib.rs:
CHANGELOG.md:
DEPINFO
# An integration test and a build script carry names that are no crate's.
cat > "$OWNERS_DEPS/api_flow-def.d" << DEPINFO
$GRAPH_ROOT/target/debug/deps/api_flow-def: crates/e2e/tests/api_flow.rs crates/e2e/tests/../../../docs/shared.txt
DEPINFO
cat > "$OWNERS_DEPS/build_script_build-123.d" << DEPINFO
$GRAPH_ROOT/target/debug/build/cli-1/build_script_build-123: crates/cli/build.rs crates/cli/../caps/manifest.toml
DEPINFO
git init -q "$GRAPH_ROOT"
mkdir -p "$GRAPH_ROOT/crates/gateway/src"
printf 'const A: &str = include_str!("../../../README.md");\n' > "$GRAPH_ROOT/crates/gateway/src/lib.rs"
printf '[package]\n' > "$GRAPH_ROOT/crates/gateway/Cargo.toml"
git -C "$GRAPH_ROOT" add -A
owners="$(CARGO_TARGET_DIR="$TMP/owners-target" hs_compile_owners "$GRAPH_ROOT" "$TMP/graph")"
expect_has "a compile input belongs to the member whose sources list it" "$(printf 'CHANGELOG.md\tcrates/engine')" "$owners"
expect_has "an integration test's dep-info belongs to its crate" "$(printf 'docs/shared.txt\tcrates/e2e')" "$owners"
expect_has "a build script's dep-info belongs to its crate" "$(printf 'crates/caps/manifest.toml\tcrates/cli')" "$owners"
expect_lacks "a path outside the checkout is no owner row" "/outside/registry" "$owners"
expect_lacks "a crate's own sources are no owner rows" "crates/engine/src/lib.rs" "$owners"
expect_lacks "a crate's own migration is no owner row" "migrations/1_x.sql" "$owners"
expect_has "an include site names its crate with no build" "$(printf 'README.md\tcrates/gateway')" "$owners"
expect_eq "no build and no graph still lists the include sites" "$(printf 'README.md\tcrates/gateway')" \
    "$(CARGO_TARGET_DIR="$TMP/no-target" hs_compile_owners "$GRAPH_ROOT" /nonexistent)"
readers="$(HS_SOURCE_READERS="crates/gateway/src crates/caps" CARGO_TARGET_DIR="$TMP/no-target" hs_compile_owners "$GRAPH_ROOT" /nonexistent)"
expect_has "a source reader owns each Rust file under the dir it reads" "$(printf 'crates/gateway/src/lib.rs\tcrates/caps')" "$readers"
expect_lacks "a source reader owns no file outside that dir" "$(printf 'crates/gateway/Cargo.toml\tcrates/caps')" "$readers"
while read -r src reader; do
    expect_eq "source reader row $src $reader names two crate dirs" "yes" \
        "$([ -d "$SCRIPT_DIR/../../$src" ] && [ -f "$SCRIPT_DIR/../../$reader/Cargo.toml" ] && echo yes)"
done <<< "$HS_SOURCE_READERS"
printf '%s\n' "$owners" > "$TMP/owners"

echo "reached crates"
: > "$TMP/no-inputs"
reach() { printf '%s\n' "$@" | hs_reached_crates "${REACH_INPUTS:-$TMP/no-inputs}" "${REACH_TESTS:-$TMP/no-inputs}" "${REACH_GRAPH:-$TMP/graph}" "$TMP/owners" | tr '\n' ' ' | sed 's/ $//'; }
expect_eq "a gateway edit reaches only the gateway" "gateway" "$(reach crates/gateway/src/a.rs)"
printf '%s\n' "$readers" > "$TMP/reader-owners"
expect_eq "an edit under a read source dir reaches the reader directly" "caps gateway" \
    "$(printf 'crates/gateway/src/lib.rs\n' | hs_reached_crates "$TMP/no-inputs" "$TMP/no-inputs" "$TMP/graph" "$TMP/reader-owners" direct | tr '\n' ' ' | sed 's/ $//')"
expect_eq "an engine edit reaches its dependents" "e2e engine eval" "$(reach crates/engine/src/a.rs)"
expect_eq "a leaf crate manifest reaches its closure" "app" "$(reach crates/app/Cargo.toml)"
expect_eq "a migration belongs to its member" "e2e engine eval" "$(reach crates/engine/migrations/2_y.sql)"
expect_eq "the closure runs through each level" "app cli e2e engine eval gateway home token" "$(reach crates/home/src/a.rs)"
expect_eq "a build dependency counts as an edge" "caps cli" "$(reach crates/caps/src/a.rs)"
expect_eq "a dev dependency counts as an edge" "e2e" "$(reach crates/e2e/tests/x.rs)"
expect_eq "two edits reach the union" "app gateway" "$(reach crates/gateway/src/a.rs crates/app/src/b.rs)"
expect_eq "a non-Rust path reaches nothing" "" "$(reach README.md docs/plans/x.md crates/app/src/a.ts)"
for p in Cargo.lock Cargo.toml .cargo/config.toml rust-toolchain.toml clippy.toml Makefile crates/vendor/x/src/lib.rs; do
    expect_eq "$p reaches every crate" "*" "$(reach "$p" crates/gateway/src/a.rs)"
done
expect_eq "a .rs outside every member reaches every crate" "*" "$(reach tools/x.rs)"
expect_eq "a Cargo.toml outside every member reaches every crate" "*" "$(reach signers/x/Cargo.toml)"
expect_eq "a migration outside every member reaches every crate" "*" "$(reach docs/plans/x.sql)"
expect_eq "an empty graph reaches every crate" "*" "$(REACH_GRAPH=/dev/null reach crates/gateway/src/a.rs)"
expect_eq "a missing graph reaches every crate" "*" "$(REACH_GRAPH=/nonexistent reach crates/gateway/src/a.rs)"
expect_eq "an empty graph with no Rust path reaches nothing" "" "$(REACH_GRAPH=/dev/null reach README.md)"
printf '%s\n' CHANGELOG.md docs/shared.txt docs/unowned.txt > "$TMP/reach-inputs"
REACH_INPUTS="$TMP/reach-inputs"
expect_eq "a compile input reaches the closure of its owner" "e2e engine eval" "$(reach CHANGELOG.md)"
expect_eq "a compile input no owner lists reaches every crate" "*" "$(reach docs/unowned.txt)"
printf 'CHANGELOG.md\tengine-filtered\tsome_test\n' > "$TMP/reach-tests"
REACH_TESTS="$TMP/reach-tests"
expect_eq "a test-only include is no Rust path" "" "$(reach CHANGELOG.md)"
unset REACH_INPUTS REACH_TESTS

echo "dead filters"
printf '%s\n' 'running 3 tests' 'test core::a::alpha_works ... ok' 'test core::b::beta_skipped ... ignored' \
    'test core::c::gamma ... FAILED' > "$TMP/filtered.log"
expect_eq "every filter matched" "" "$(hs_dead_filters "$TMP/filtered.log" alpha_works core::a)"
expect_eq "an ignored or failed test is no match" "beta_skipped gamma" \
    "$(hs_dead_filters "$TMP/filtered.log" alpha beta_skipped gamma)"

echo "guard tests expected"
mkdir -p "$TMP/guard-root/crates/guarded/src" "$TMP/guard-root/crates/bare/src"
printf 'mod guard_tests;\n' > "$TMP/guard-root/crates/guarded/src/lib.rs"
printf 'mod tests;\n' > "$TMP/guard-root/crates/bare/src/lib.rs"
printf 'guarded\tcrates/guarded\t\nbare\tcrates/bare\t\n' > "$TMP/guard-graph"
guard_expected() {
    if hs_runs_guard_tests "$TMP/guard-root" "$TMP/guard-graph" "$1"; then echo yes; else echo no; fi
}
expect_eq "an unscoped run expects guard tests" yes "$(guard_expected './scripts/test-engine.sh -- -- guard_tests')"
expect_eq "an upper run expects guard tests" yes "$(guard_expected './scripts/test-engine.sh --upper -- -- guard_tests')"
expect_eq "a run of a guarded crate expects guard tests" yes \
    "$(guard_expected './scripts/test-engine.sh --package bare --package guarded -- -- guard_tests')"
expect_eq "a run of crates without guard tests expects none" no \
    "$(guard_expected './scripts/test-engine.sh --package bare -- -- guard_tests runner')"
expect_eq "a crate the graph cannot place expects guard tests" yes \
    "$(guard_expected './scripts/test-engine.sh --package unknown -- -- guard_tests')"

echo "suite commands"
# A run's state directory, as `start` leaves it.
CMD_STATE="$TMP/cmd-state"
mkdir -p "$CMD_STATE"
: > "$CMD_STATE/paths"
: > "$CMD_STATE/touched-specs"
echo abc123 > "$CMD_STATE/start-sha"
command_for() { HS_STUB_CMD='' hs_suite_command "$1" "$2" "$CMD_STATE"; }
early_engine="$(command_for engine early)"
expect_has "early engine skips codex driver" "--skip codex::driver_tests" "$early_engine"
expect_has "early engine skips app-server driver" "--skip codex_app_server::driver_tests" "$early_engine"
expect_eq "early engine passes the skips after the filter separators" "./scripts/test-engine.sh --engine -- -- --skip codex::driver_tests --skip codex_app_server::driver_tests" "$early_engine"
expect_eq "normal engine skips nothing" "./scripts/test-engine.sh --engine" "$(command_for engine normal)"
cp "$TMP/sel-graph" "$CMD_STATE/crate-graph"
cp "$TMP/sel-owners" "$CMD_STATE/compile-owners"
: > "$CMD_STATE/compile-inputs"
: > "$CMD_STATE/test-inputs"
paths_are() { printf '%s\n' "$@" > "$CMD_STATE/paths"; }
pi_gate_extension=crates/lucidos-agent-pi/src/pi_gate_extension.ts
printf '%s\n' "$pi_gate_extension" > "$CMD_STATE/compile-inputs"
printf '%s\t%s\n' "$pi_gate_extension" crates/lucidos-agent-pi >> "$CMD_STATE/compile-owners"
paths_are "$pi_gate_extension"
expect_eq "Pi code selects the Pi driver library" \
    "./scripts/test-engine.sh --agents --package lucidos-agent-pi" \
    "$(command_for agents normal)"
: > "$CMD_STATE/compile-inputs"

paths_are crates/lucidos-agent-codex/src/a.rs
expect_eq "early agents with lucidos-agent-codex skips the codex driver modules" \
    "./scripts/test-engine.sh --agents --package lucidos-agent-codex -- -- --skip codex::driver_tests --skip codex_app_server::driver_tests" \
    "$(command_for agents early)"
expect_eq "normal agents with lucidos-agent-codex skips nothing" \
    "./scripts/test-engine.sh --agents --package lucidos-agent-codex" \
    "$(command_for agents normal)"
printf '%s\n' "voice::call::tests::a_reply" > "$CMD_STATE/agents.retry"
expect_eq "agents retry keeps the reached extra engine packages" \
    "./scripts/test-engine.sh --agents --package lucidos-agent-codex -- -- --exact voice::call::tests::a_reply" \
    "$(command_for agents normal)"
rm -f "$CMD_STATE/agents.retry"
paths_are crates/lucidos-gateway/src/a.rs
expect_eq "a gateway edit lints the gateway alone" "make lint-rust CLIPPY_SCOPE='-p lucidos-gateway'" "$(command_for lint-rust normal)"
paths_are crates/lucidos-engine/src/a.rs
expect_eq "an engine edit lints its dependents too" "make lint-rust CLIPPY_SCOPE='-p lucidos-agent-codex -p lucidos-agent-loop -p lucidos-agent-pi -p lucidos-agent-session -p lucidos-api -p lucidos-api-proxy -p lucidos-api-threads -p lucidos-chat -p lucidos-e2e -p lucidos-engine -p lucidos-engine-bin -p lucidos-llm-providers -p lucidos-runtime -p lucidos-tools'" "$(command_for lint-rust normal)"
expect_eq "an orchestration edit compiles only its test binary" \
    "./scripts/test-engine.sh --package lucidos-engine -- -- guard_tests a" "$(command_for engine-touched normal)"
paths_are crates/lucidos-store/tests/mod_tests.rs
expect_eq "an integration test edit runs that crate's integration targets unfiltered" \
    "rc=0; ./scripts/test-engine.sh --package lucidos-store -- -- guard_tests || rc=1; ./scripts/test-engine.sh --tests-only --package lucidos-store || rc=1; exit \$rc" \
    "$(command_for engine-touched normal)"
paths_are crates/lucidos-core/tests/event_bus_tests/wake_mode.rs crates/lucidos-engine/tests/content_event_bus.rs
expect_eq "integration test edits across crates run each touched crate's integration targets" \
    "rc=0; ./scripts/test-engine.sh --package lucidos-core --package lucidos-engine -- -- guard_tests || rc=1; ./scripts/test-engine.sh --tests-only --package lucidos-core --package lucidos-engine || rc=1; exit \$rc" \
    "$(command_for engine-touched normal)"
paths_are crates/lucidos-core/src/b.rs
expect_eq "a core edit compiles only its test binary" \
    "./scripts/test-engine.sh --package lucidos-core -- -- guard_tests b" "$(command_for engine-touched normal)"
paths_are crates/lucidos-api/src/c.rs
expect_eq "an API edit compiles only its test binary" \
    "./scripts/test-engine.sh --package lucidos-api -- -- guard_tests c" "$(command_for engine-touched normal)"
paths_are crates/lucidos-engine/src/a.rs crates/lucidos-core/src/b.rs
expect_eq "edits across libraries compile both test binaries" \
    "./scripts/test-engine.sh --package lucidos-core --package lucidos-engine -- -- guard_tests a b" "$(command_for engine-touched normal)"
paths_are crates/lucidos-gateway/src/a.rs
expect_eq "an edit outside engine libraries keeps the upper suite" \
    "./scripts/test-engine.sh --upper -- -- guard_tests" "$(command_for engine-touched normal)"
paths_are Cargo.lock
expect_eq "a lockfile edit keeps all libraries" \
    "./scripts/test-engine.sh -- -- guard_tests" "$(command_for engine-touched normal)"
paths_are crates/lucidos-store/migrations/1_x.sql
expect_eq "a store migration keeps the engine migration tests" \
    "./scripts/test-engine.sh -- -- guard_tests migration_tests" "$(command_for engine-touched normal)"
paths_are system-knowhow/example.md
expect_eq "knowhow reaches its explicitly selected core guard" \
    "./scripts/test-engine.sh -- -- guard_tests always_loaded_context_stays_under_budget system_knowhow_descriptions_stay_routing_sized the_plugins_knowhow value_pins_tests" \
    "$(command_for engine-touched normal)"
paths_are crates/lucidos-engine/src/a.rs system-knowhow/example.md
expect_eq "an explicit filter keeps all libraries alongside a module filter" \
    "./scripts/test-engine.sh -- -- guard_tests a always_loaded_context_stays_under_budget system_knowhow_descriptions_stay_routing_sized the_plugins_knowhow value_pins_tests" \
    "$(command_for engine-touched normal)"
paths_are crates/lucidos-home/src/a.rs
expect_eq "a leaf-dependency edit lints each crate that reaches it" \
    "make lint-rust CLIPPY_SCOPE='-p lucidos-agent-codex -p lucidos-agent-loop -p lucidos-agent-pi -p lucidos-agent-session -p lucidos-api -p lucidos-api-proxy -p lucidos-api-threads -p lucidos-app -p lucidos-chat -p lucidos-cli -p lucidos-content -p lucidos-core -p lucidos-e2e -p lucidos-engine -p lucidos-engine-bin -p lucidos-events -p lucidos-gateway -p lucidos-gateway-base -p lucidos-gateway-storage -p lucidos-home -p lucidos-llm -p lucidos-llm-providers -p lucidos-local-token -p lucidos-runtime -p lucidos-snapshot -p lucidos-store -p lucidos-tools'" "$(command_for lint-rust normal)"
paths_are crates/lucidos-home/src/a.rs crates/lucidos-capabilities/src/a.rs crates/lucidos-agent-sandbox/src/a.rs
expect_eq "reaching every member lints the workspace" "make lint-rust" "$(command_for lint-rust normal)"
for p in Cargo.lock Cargo.toml .cargo/config.toml rust-toolchain.toml clippy.toml Makefile crates/vendor/x/src/lib.rs; do
    paths_are "$p"
    expect_eq "$p lints the workspace" "make lint-rust" "$(command_for lint-rust normal)"
    expect_eq "$p tests every small crate" "make test-crates" "$(command_for crates normal)"
done
paths_are
expect_eq "a state with no reach lints the workspace" "make lint-rust" "$(command_for lint-rust normal)"
paths_are crates/lucidos-capabilities/src/a.rs
expect_eq "a small crate edit tests that crate" "cargo test --locked -p lucidos-capabilities" "$(command_for crates normal)"
paths_are crates/lucidos-home/src/a.rs
expect_eq "small crate tests that reach the executable use disposable Postgres" \
    "./scripts/test-engine.sh --package-targets --package lucidos-engine-bin --package lucidos-gateway-base --package lucidos-gateway-storage --package lucidos-home --package lucidos-local-token" \
    "$(command_for crates normal)"
paths_are crates/lucidos-api/src/api/settings.rs
expect_eq "the agents suite runs only the API library" "./scripts/test-engine.sh --agents" "$(command_for agents normal)"
for wave_d_crate in lucidos-api-proxy lucidos-tools lucidos-chat lucidos-agent-session lucidos-agent-loop lucidos-api-threads; do
    paths_are "crates/$wave_d_crate/src/lib.rs"
    expect_eq "Wave D crate $wave_d_crate runs in the agents suite" \
        "./scripts/test-engine.sh --agents --package $wave_d_crate" "$(command_for agents normal)"
done
for wave_e_crate in lucidos-content lucidos-snapshot lucidos-llm; do
    paths_are "crates/$wave_e_crate/src/lib.rs"
    expect_has "Wave E crate $wave_e_crate runs in the agents suite" \
        "--package $wave_e_crate" "$(command_for agents normal)"
done
(
    export HS_TIER_MAP="$TMP/future-tiers"
    cp "$HS_TIER_MAP_DEFAULT" "$HS_TIER_MAP"
    printf 'lucidos-future-leaf\t7\tleaf\n' >> "$HS_TIER_MAP"
    printf 'lucidos-future-leaf\tcrates/lucidos-future-leaf\t\n' >> "$CMD_STATE/crate-graph"
    paths_are crates/lucidos-future-leaf/src/example.rs
    expect_eq "a new engine leaf is assigned to the Postgres suite" \
        "./scripts/test-engine.sh --agents --package lucidos-future-leaf" "$(command_for agents normal)"
    expect_eq "the engine module filter follows a new engine leaf" "example" \
        "$(module_filters crates/lucidos-future-leaf/src/example.rs)"
)
expect_eq "the engine suite runs only the lower library" "./scripts/test-engine.sh --engine" "$(command_for engine normal)"
expect_eq "the eval suite runs the gated eval target" "cargo test --locked -p lucidos-engine-bin --features eval --bin lucidos-eval" "$(command_for eval normal)"
expect_eq "a shell-only diff runs the static linters" "make lint-static" "$(command_for lint-static normal)"
# /harden runs make lint as its two halves, so a check added to `lint` alone
# would never run in a round.
expect_eq "make lint waits for its static half" "lint-static" \
    "$(sed -n 's/^lint: *//p' "$SCRIPT_DIR/../../Makefile")"
# Match Make syntax literally; the shell must not expand its variable.
# shellcheck disable=SC2016
expect_eq "make lint runs its Rust half after the barrier" \
    '@$(MAKE) --no-print-directory lint-rust' \
    "$(sed -n '/^lint:/{n;s/^[[:space:]]*//;p;}' "$SCRIPT_DIR/../../Makefile")"
# lint-static runs outside the cargo lane, so nothing it reaches may run cargo.
static_targets="$(sed -n 's/^LINT_STATIC_TARGETS = *//p' "$SCRIPT_DIR/../../Makefile")"
for narrowed in '' lint-shell; do
    out="$(LINT_STATIC_TARGETS="$narrowed" make -sn -f "$SCRIPT_DIR/../../Makefile" lint-static)"
    expect_has "environment cannot narrow static lint" 'lint-shell lint-eval lint-knowhow lint-tool-outcomes' "$out"
done
expect_eq "standalone static lint retains every component" "lint-shell lint-eval lint-knowhow lint-tool-outcomes" "$static_targets"
static_cargo=""
for t in $static_targets; do
    sed -n "/^$t:/,/^\$/p" "$SCRIPT_DIR/../../Makefile" | grep -q -w cargo && static_cargo="$static_cargo $t"
    while IFS= read -r f; do
        grep -v '^[[:space:]]*#' "$SCRIPT_DIR/../../$f" | grep -q -E '(^|[;&|(]|\$\()[[:space:]]*cargo[[:space:]]' \
            && static_cargo="$static_cargo $f"
    done <<EOF
$(sed -n "/^$t:/,/^\$/p" "$SCRIPT_DIR/../../Makefile" | grep -o 'scripts/[a-z0-9_-]*\.sh')
EOF
done
expect_eq "lint-static runs no cargo" "" "$static_cargo"
if hs_is_cargo_suite lint-rust; then pass "lint-rust shares the cargo lane"; else fail "lint-rust shares the cargo lane"; fi
if hs_is_cargo_suite lint-static; then fail "lint-static runs outside the cargo lane"; else pass "lint-static runs outside the cargo lane"; fi
if hs_is_cargo_suite confinement; then pass "confinement shares the cargo lane"; else fail "confinement shares the cargo lane"; fi
expect_eq "the confinement suite asks no owner" \
    "bash scripts/lib/confinement_tests_test.sh && ./scripts/confinement-tests.sh --hold-secs 0 --commit $(cat "$CMD_STATE/start-sha")" "$(command_for confinement normal)"

echo "the confinement suite never passes on a run that did not happen"
# The suite's real command, from the real tree, inside a coding-agent thread on
# a macOS host whose seatbelt cannot nest. Stubs on PATH stand in for uname,
# sandbox-exec, cargo and the CLI, which answers as the engine route would.
CONF_STUBS="$TMP/confinement-bin"
mkdir -p "$CONF_STUBS"
printf '#!/bin/bash\necho Darwin\n' > "$CONF_STUBS/uname"
printf '#!/bin/bash\nexit 71\n' > "$CONF_STUBS/sandbox-exec"
printf '#!/bin/bash\nexit 0\n' > "$CONF_STUBS/cargo"
chmod +x "$CONF_STUBS"/*
confinement_suite_rc() { # <cli-output> <cli-exit>
    printf '#!/bin/bash\necho "$*" > "%s/lucidos.args"\necho "%s"\nexit %s\n' "$CONF_STUBS" "$1" "$2" > "$CONF_STUBS/lucidos"
    chmod +x "$CONF_STUBS/lucidos"
    (cd "$SCRIPT_DIR/../.." && env -u LUCIDOS_AGENT_SANDBOXED LUCIDOS_THREAD_ID=thread-1 PATH="$CONF_STUBS:$PATH" \
        bash -c "$(command_for confinement normal)" > /dev/null 2>&1)
    echo $?
}
expect_eq "no grant: the not-run exit" 75 "$(confinement_suite_rc "no permission covers this thread (unpermitted)" 75)"
expect_eq "the suite asks for no card" "confinement-tests run --hold-secs 0" "$(cat "$CONF_STUBS/lucidos.args")"
expect_eq "a closed card: the not-run exit" 75 "$(confinement_suite_rc "the owner denied the card (closed)" 75)"
expect_eq "a refusal fails" 1 "$(confinement_suite_rc "an inherited engine refuses" 1)"
expect_eq "a granted run passes with the task" 0 "$(confinement_suite_rc "the task exited 0" 0)"
expect_has "driver names both modules" \
    "codex::driver_tests codex_app_server::driver_tests" \
    "$(command_for driver early)"
printf '%s\n' system-knowhow/a.md > "$CMD_STATE/paths"
expect_has "engine-filtered carries filters" "-- -- always_loaded" "$(command_for engine-filtered normal)"
expect_eq "gateway runs the gateway crate" "cargo test --locked -p lucidos-gateway" \
    "$(command_for gateway normal)"
if hs_is_cargo_suite gateway; then pass "gateway shares the cargo lane"; else fail "gateway shares the cargo lane"; fi
expect_eq "first-paint runs the growth check" "cd crates/lucidos-app && node first-paint-growth.mjs check" \
    "$(command_for first-paint normal)"
if hs_is_cargo_suite first-paint; then fail "first-paint gets its own lane"; else pass "first-paint gets its own lane"; fi

echo "the touched browser specs"
printf '%s\n' chat.spec.ts rail.spec.ts > "$TMP/touched"
: > "$TMP/touched-none"
select_touched() { # <touched-file> <tier> <paths...>
    local touched=$1 tier=$2
    shift 2
    printf '%s\n' "$@" | hs_select_suites "$TMP/inputs" "$TMP/cli-inputs" "$TMP/vitest-inputs" /dev/null "$tier" "$touched" "" "$TMP/sel-graph" "$TMP/sel-owners" | sed '/^knowhow-generated$/d' | tr '\n' ' ' | sed 's/ $//'
}
expect_eq "a touched spec selects e2e-touched" "ts first-paint e2e-touched" \
    "$(select_touched "$TMP/touched" full crates/lucidos-app/src/a.ts)"
expect_eq "a spec change alone selects it" "ts first-paint e2e-touched" \
    "$(select_touched "$TMP/touched" full crates/lucidos-app/e2e/chat.spec.ts)"
expect_eq "no touched spec selects none" "ts first-paint" \
    "$(select_touched "$TMP/touched-none" full crates/lucidos-app/src/a.ts)"
expect_eq "a backend-only diff selects no e2e" "lint-static lint-rust crates eval engine agents" \
    "$(select_touched "$TMP/touched-none" full crates/lucidos-engine/src/a.rs)"
expect_eq "the fast tier leaves the specs to the parent" "ts" \
    "$(select_touched "$TMP/touched" fast crates/lucidos-app/src/a.ts)"
cp "$TMP/touched" "$CMD_STATE/touched-specs"
expect_eq "each touched spec is one -f" "./scripts/e2e-browser.sh -f chat.spec.ts -f rail.spec.ts" \
    "$(command_for e2e-touched normal)"
if hs_is_cargo_suite e2e-touched; then fail "e2e-touched gets its own lane"; else pass "e2e-touched gets its own lane"; fi

echo "the touched specs mobile-webkit runs go to GitHub on every host"
for os in Linux Darwin; do
    mkdir -p "$TMP/host-$os"
    printf '#!/bin/bash\necho %s\n' "$os" > "$TMP/host-$os/uname"
    chmod +x "$TMP/host-$os/uname"
done
printf '%s\n' chat.spec.ts nav-mobile.spec.ts rail-all.spec.ts > "$TMP/touched-phone"
expect_eq "a phone spec selects the WebKit suite too" "ts first-paint e2e-touched e2e-touched-webkit" \
    "$(select_touched "$TMP/touched-phone" full crates/lucidos-app/src/a.ts)"
expect_eq "the fast tier drops the WebKit suite" "ts" \
    "$(select_touched "$TMP/touched-phone" fast crates/lucidos-app/src/a.ts)"
expect_eq "only the specs mobile-webkit runs" "nav-mobile.spec.ts rail-all.spec.ts" \
    "$(hs_webkit_specs < "$TMP/touched-phone" | tr '\n' ' ' | sed 's/ $//')"
listed_desktop="$(grep -- '-desktop\.spec\.ts$' "$E2E_DESKTOP_WEBKIT_SPECS" | head -1)"
expect_eq "a desktop spec on the desktop-webkit list is a WebKit spec too" "$listed_desktop" \
    "$(printf '%s\n' chat.spec.ts "$listed_desktop" | hs_webkit_specs)"
cp "$TMP/touched-phone" "$CMD_STATE/touched-specs"
expect_eq "a Linux host sends the WebKit suite to GitHub, pinned to the start commit" \
    "./scripts/e2e-browser.sh --github --webkit --commit abc123 -f nav-mobile.spec.ts -f rail-all.spec.ts" \
    "$(PATH="$TMP/host-Linux:$PATH" command_for e2e-touched-webkit normal)"
expect_eq "a macOS host sends the WebKit suite to GitHub, pinned to the start commit" \
    "./scripts/e2e-browser.sh --github --webkit --commit abc123 -f nav-mobile.spec.ts -f rail-all.spec.ts" \
    "$(PATH="$TMP/host-Darwin:$PATH" command_for e2e-touched-webkit normal)"
expect_eq "the local suite still runs every touched spec" \
    "./scripts/e2e-browser.sh -f chat.spec.ts -f nav-mobile.spec.ts -f rail-all.spec.ts" \
    "$(command_for e2e-touched normal)"
if hs_is_cargo_suite e2e-touched-webkit; then fail "e2e-touched-webkit gets its own lane"; else pass "e2e-touched-webkit gets its own lane"; fi
expect_eq "the project rule selects the harden-suites tests" "lint-static harden-suites" \
    "$(select_for scripts/lib/e2e_projects.sh)"

echo "a retried suite runs only what failed"
printf '%s\n' engine::a::tests::x engine::b::tests::y > "$CMD_STATE/engine.retry"
expect_eq "engine tests by exact name" "./scripts/test-engine.sh --engine -- -- --exact engine::a::tests::x engine::b::tests::y" \
    "$(command_for engine early)"
agents_full="$(command_for agents normal)"
cp "$CMD_STATE/engine.retry" "$CMD_STATE/agents.retry"
expect_eq "agent retries stay in the agents suite" \
    "$agents_full -- -- --exact engine::a::tests::x engine::b::tests::y" \
    "$(command_for agents normal)"
cp "$CMD_STATE/engine.retry" "$CMD_STATE/engine-filtered.retry"
expect_eq "a filtered engine suite reruns by name too" \
    "./scripts/test-engine.sh -- -- --exact engine::a::tests::x engine::b::tests::y" "$(command_for engine-filtered normal)"
echo rail-all.spec.ts > "$CMD_STATE/e2e-touched.retry"
expect_eq "the local specs that failed" "./scripts/e2e-browser.sh -f rail-all.spec.ts" "$(command_for e2e-touched normal)"
echo rail-all.spec.ts > "$CMD_STATE/e2e-touched-webkit.retry"
expect_eq "the WebKit specs that failed, on Linux" "./scripts/e2e-browser.sh --github --webkit --commit abc123 -f rail-all.spec.ts" \
    "$(PATH="$TMP/host-Linux:$PATH" command_for e2e-touched-webkit normal)"
expect_eq "the WebKit specs that failed, on macOS" "./scripts/e2e-browser.sh --github --webkit --commit abc123 -f rail-all.spec.ts" \
    "$(PATH="$TMP/host-Darwin:$PATH" command_for e2e-touched-webkit normal)"
echo whatever > "$CMD_STATE/ts.retry"
expect_eq "a suite with no named tests reruns whole" \
    "cd crates/lucidos-app && npx tsc --noEmit && npm test --ignore-scripts && npx vite build" "$(command_for ts normal)"
rm -f "$CMD_STATE"/*.retry

echo "a passing touched-spec verdict carries into the next round"
CARRY_REPO="$TMP/carry-repo"
git init -q -b main "$CARRY_REPO"
git -C "$CARRY_REPO" config user.email "t@t"
git -C "$CARRY_REPO" config user.name "t"
mkdir -p "$CARRY_REPO/crates/lucidos-app/src" "$CARRY_REPO/docs"
carry_commit() { # <relpath> <content>
    echo "$2" > "$CARRY_REPO/$1"
    git -C "$CARRY_REPO" add -A && git -C "$CARRY_REPO" commit -qm "$1"
    git -C "$CARRY_REPO" rev-parse HEAD
}
: > "$TMP/carry-inputs"
C0="$(carry_commit crates/lucidos-app/src/a.ts one)"
carried() { # <record> [<disabled>]
    hs_carried_valid "$CARRY_REPO" "$1" "$TMP/carry-inputs" "${2:-0}" | tr '\n' ';' | sed 's/;$//'
}
fingerprint() { # <commit>: the untracked fingerprint a run at <commit> started on
    mkdir -p "$TMP/record.untracked"
    hs_untracked_fingerprint "$CARRY_REPO" > "$TMP/record.untracked/$1"
}
printf 'e2e-touched a.spec.ts %s\n' "$C0" > "$TMP/record"
expect_eq "a record with no fingerprint never carries" "" "$(carried "$TMP/record")"
fingerprint "$C0"
expect_eq "a record at the same commit carries" "e2e-touched a.spec.ts $C0" "$(carried "$TMP/record")"
echo helper > "$CARRY_REPO/crates/lucidos-app/src/helper.ts"
expect_eq "a new untracked source file refuses the carry" "" "$(carried "$TMP/record")"
fingerprint "$C0"
expect_eq "an untracked file the run started on still carries" "e2e-touched a.spec.ts $C0" "$(carried "$TMP/record")"
echo edited > "$CARRY_REPO/crates/lucidos-app/src/helper.ts"
expect_eq "an edit to that untracked file refuses the carry" "" "$(carried "$TMP/record")"
rm "$CARRY_REPO/crates/lucidos-app/src/helper.ts"
fingerprint "$C0"
C1="$(carry_commit docs/note.md docs)"
expect_eq "a docs-only commit since still carries" "e2e-touched a.spec.ts $C0" "$(carried "$TMP/record")"
expect_eq "a disabled allowlist carries nothing across a commit" "" "$(carried "$TMP/record" 1)"
C2="$(carry_commit crates/lucidos-app/src/a.ts two)"
expect_eq "a source commit since refuses the carry" "" "$(carried "$TMP/record")"
printf '%s\n' "e2e-touched a.spec.ts $C0" "e2e-touched b.spec.ts $C2" "e2e-touched-webkit c.spec.ts $C2" > "$TMP/record"
fingerprint "$C2"
C3="$(carry_commit docs/note.md docs2)"
expect_eq "a partial carry keeps only the specs still valid" "e2e-touched b.spec.ts $C2;e2e-touched-webkit c.spec.ts $C2" "$(carried "$TMP/record")"
git -C "$CARRY_REPO" checkout -q -b other "$C1"
OTHER="$(carry_commit docs/other.md x)"
git -C "$CARRY_REPO" checkout -q main
printf '%s\n' "e2e-touched a.spec.ts $OTHER" "e2e-touched b.spec.ts not-a-commit" > "$TMP/record"
expect_eq "a commit off this branch, or no commit, never carries" "" "$(carried "$TMP/record")"
expect_eq "no record carries nothing" "" "$(carried "$TMP/no-such-record")"

rm -rf "$TMP/record" "$TMP/record.untracked"
printf '%s\n' a.spec.ts b.spec.ts > "$TMP/ran-specs"
printf 'abc\tscratch.txt\n' > "$TMP/run-untracked"
hs_record_carry "$TMP/record" e2e-touched "$C0" "$TMP/ran-specs" "$TMP/run-untracked"
expect_eq "a pass records each spec with its commit" "e2e-touched a.spec.ts $C0;e2e-touched b.spec.ts $C0" \
    "$(tr '\n' ';' < "$TMP/record" | sed 's/;$//')"
expect_eq "a pass records the run's untracked fingerprint" "$(cat "$TMP/run-untracked")" \
    "$(cat "$TMP/record.untracked/$C0")"
printf '%s\n' b.spec.ts > "$TMP/ran-specs"
hs_record_carry "$TMP/record" e2e-touched "$C3" "$TMP/ran-specs" "$TMP/run-untracked"
hs_record_carry "$TMP/record" e2e-touched "$C3" "$TMP/ran-specs" "$TMP/run-untracked"
expect_eq "a later pass replaces the spec's commit, once" "e2e-touched a.spec.ts $C0;e2e-touched b.spec.ts $C3" \
    "$(sort "$TMP/record" | tr '\n' ';' | sed 's/;$//')"
hs_record_carry "$TMP/record" e2e-touched-webkit "$C3" "$TMP/ran-specs" "$TMP/run-untracked"
expect_eq "each suite keeps its own record" "e2e-touched b.spec.ts $C3;e2e-touched-webkit b.spec.ts $C3" \
    "$(grep ' b.spec.ts ' "$TMP/record" | sort | tr '\n' ';' | sed 's/;$//')"
printf '%s\n' a.spec.ts > "$TMP/ran-specs"
hs_record_carry "$TMP/record" e2e-touched "$C3" "$TMP/ran-specs" "$TMP/run-untracked"
expect_eq "a fingerprint no line names is dropped" "$(basename "$C3")" "$(ls "$TMP/record.untracked")"

echo "a carried spec is left out of the suite's command"
cp "$TMP/touched-phone" "$CMD_STATE/touched-specs"
printf '%s\n' "e2e-touched chat.spec.ts abc1234567" "e2e-touched-webkit nav-mobile.spec.ts abc1234567" > "$CMD_STATE/carried"
expect_eq "the local suite drops its carried spec" \
    "./scripts/e2e-browser.sh -f nav-mobile.spec.ts -f rail-all.spec.ts" "$(command_for e2e-touched normal)"
expect_eq "the specs it runs are recorded for the verdict" "nav-mobile.spec.ts rail-all.spec.ts" \
    "$(tr '\n' ' ' < "$CMD_STATE/e2e-touched.specs" | sed 's/ $//')"
expect_eq "the WebKit suite drops its own carried spec" \
    "./scripts/e2e-browser.sh --github --webkit --commit abc123 -f rail-all.spec.ts" \
    "$(PATH="$TMP/host-Darwin:$PATH" command_for e2e-touched-webkit normal)"
printf '%s\n' "e2e-touched chat.spec.ts abc1234567" "e2e-touched nav-mobile.spec.ts abc1234567" "e2e-touched rail-all.spec.ts abc1234567" > "$CMD_STATE/carried"
expect_has "every spec carried runs nothing" "carried" "$(command_for e2e-touched normal)"
if [ -f "$CMD_STATE/e2e-touched.all-carried" ]; then pass "every spec carried is marked"; else fail "every spec carried is marked"; fi
case "$(command_for e2e-touched normal)" in
    *e2e-browser*) fail "every spec carried starts no browser run" ;;
    *) pass "every spec carried starts no browser run" ;;
esac
rm -f "$CMD_STATE/e2e-touched.all-carried"
echo chat.spec.ts > "$CMD_STATE/e2e-touched.retry"
expect_eq "a retry round carries nothing" "./scripts/e2e-browser.sh -f chat.spec.ts" "$(command_for e2e-touched normal)"
if [ -f "$CMD_STATE/e2e-touched.all-carried" ]; then fail "a retry round is never marked carried"; else pass "a retry round is never marked carried"; fi
rm -f "$CMD_STATE"/*.retry "$CMD_STATE/carried" "$CMD_STATE"/*.specs "$CMD_STATE"/*.all-carried

echo "empty explicit selections run nothing"
: > "$CMD_STATE/touched-specs"
for s in e2e-touched e2e-touched-webkit; do
    expect_lacks "$s with no specs starts no browser run" 'e2e-browser.sh' "$(command_for "$s" normal)"
done
echo crates/lucidos-engine/src/a.rs > "$CMD_STATE/paths"
cmd="$(command_for script-libs normal)"
bash -c "$cmd"
expect_eq "script-libs with no matching library succeeds" 0 "$?"
for s in gateway script-libs e2e-touched codegen; do
    hs_is_suite "$s"
    expect_eq "$s remains a public suite" 0 "$?"
done
HS_STUB_CMD=/usr/bin/true hs_is_suite nonexistent 2> /dev/null
expect_eq "command stubs cannot validate unknown names" 1 "$?"
hs_is_suite codegen-step 2> /dev/null
expect_eq "the internal step is not a public suite" 1 "$?"

echo "the tests a failed suite names"
cat > "$TMP/cargo.log" << 'EOF'
     Running unittests src/lib.rs (target/debug/deps/lucidos_engine-0a1b2c3d4e5f6789)
running 3 tests
test engine::a::tests::x ... FAILED
test engine::a::tests::ok ... ok
test engine::b::tests::y ... FAILED

failures:

---- engine::a::tests::x stdout ----
panicked

failures:
    engine::a::tests::x
    engine::b::tests::y

test result: FAILED. 1 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out
EOF
expect_eq "engine lib failures by name" "engine::a::tests::x engine::b::tests::y" \
    "$(hs_failed_tests engine "$TMP/cargo.log" | tr '\n' ' ' | sed 's/ $//')"
cat >> "$TMP/cargo.log" << 'EOF'
     Running unittests src/lib.rs (target/debug/deps/lucidos_gateway-0a1b2c3d4e5f6789)
test proxy::tests::z ... FAILED
EOF
expect_has "a failure outside the engine lib cannot be named" "?" "$(hs_failed_tests engine "$TMP/cargo.log")"
cat > "$TMP/pw.log" << 'EOF'
  1) [chromium] › e2e/chat.spec.ts:10:5 › sends ──────
  2 failed
    [chromium] › e2e/chat.spec.ts:10:5 › sends a message
    [mobile] › e2e/rail-all.spec.ts:4:3 › opens
  1 flaky
    [chromium] › e2e/board.spec.ts:2:3 › flakes
  71 passed (3.5m)
EOF
expect_eq "failed specs by file, flaky ones left out" "chat.spec.ts rail-all.spec.ts" \
    "$(hs_failed_tests e2e-touched "$TMP/pw.log" | tr '\n' ' ' | sed 's/ $//')"
expect_eq "a suite with no named tests names none" "" "$(hs_failed_tests ts "$TMP/pw.log")"

echo "the retry plan"
RETRY_ROOT="$TMP/retry-root"
mkdir -p "$RETRY_ROOT/crates/lucidos-app/e2e" "$TMP/retry-state"
touch "$RETRY_ROOT/crates/lucidos-app/e2e/chat.spec.ts"
echo chat.spec.ts > "$TMP/current-specs"
plan="$(printf '%s\n' "engine engine::a::tests::x" "ts" "e2e-touched chat.spec.ts" "e2e-touched gone.spec.ts" \
    "e2e-touched-webkit gone-all.spec.ts" "engine engine::b::tests::y" | hs_retry_plan "$RETRY_ROOT" "$TMP/retry-state" "$TMP/current-specs")"
expect_eq "each suite once, a suite whose specs are gone dropped" "engine ts e2e-touched" "$(printf '%s' "$plan" | tr '\n' ' ' | sed 's/ $//')"
expect_eq "the engine tests to rerun" "engine::a::tests::x engine::b::tests::y" \
    "$(tr '\n' ' ' < "$TMP/retry-state/engine.retry" | sed 's/ $//')"
expect_eq "a gone spec is dropped" "chat.spec.ts" "$(cat "$TMP/retry-state/e2e-touched.retry")"
if [ -f "$TMP/retry-state/ts.retry" ]; then fail "a whole suite has no retry list"; else pass "a whole suite has no retry list"; fi
printf '%s\n' 'engine engine::a::tests::x' ts 'e2e-touched chat.spec.ts' 'e2e-touched gone.spec.ts' \
    'e2e-touched-webkit gone-all.spec.ts' 'engine engine::b::tests::y' > "$TMP/retry-record"
echo engine > "$TMP/prior-includes"
expect_eq "only added suites are classified, and every obligation must survive" \
    $'new cli\nnew e2e-touched\nnew e2e-touched-webkit\nowed ts' \
    "$(printf '%s\n' cli e2e-touched e2e-touched-webkit engine ts | \
        hs_include_requirements "$TMP/prior-includes" "$TMP/retry-record" "$plan" "$TMP/retry-state")"
for records in 'engine engine::a::tests::x|engine' 'engine|engine engine::a::tests::x'; do
    mkdir -p "$TMP/whole-engine-state"
    rm -f "$TMP/whole-engine-state"/*
    plan="$(printf '%s' "$records" | tr '|' '\n'; echo)"
    plan="$(printf '%s\n' "$plan" | hs_retry_plan "$RETRY_ROOT" "$TMP/whole-engine-state")"
    expect_eq "a whole-engine obligation dominates named failures" engine "$plan"
    if [ -f "$TMP/whole-engine-state/engine.retry" ]; then
        fail "a whole-engine obligation cannot keep a test filter"
    else
        pass "a whole-engine obligation cannot keep a test filter"
    fi
done
mkdir -p "$TMP/whole-browser-state"
plan="$(printf '%s\n' 'e2e-touched' | hs_retry_plan "$RETRY_ROOT" "$TMP/whole-browser-state" "$TMP/current-specs")"
expect_eq "an unfinished browser suite remains selected" e2e-touched "$plan"
expect_eq "a whole browser obligation expands to current specs" chat.spec.ts \
    "$(cat "$TMP/whole-browser-state/e2e-touched.retry" 2>/dev/null)"
mkdir -p "$TMP/obsolete-state"
plan="$(printf '%s\n' 'e2e-touched chat.spec.ts' 'engine engine::a::tests::x' | hs_retry_plan "$RETRY_ROOT" "$TMP/obsolete-state" /dev/null)"
expect_eq "an existing spec no longer selected is dropped, engine retries remain" "engine" "$plan"
printf '%s\n' 'e2e-touched chat.spec.ts' | hs_retry_plan "$RETRY_ROOT" "$TMP/obsolete-state" "$TMP/missing-specs" > /dev/null 2>&1
expect_eq "a missing selection fails closed" 1 "$?"
# A record an earlier script left names `rust`, which no suite runs now.
mkdir -p "$TMP/stale-state"
plan="$(printf '%s\n' "rust engine::a::tests::x" "rust" "ts" | hs_retry_plan "$RETRY_ROOT" "$TMP/stale-state")"
expect_eq "a record naming a retired suite is dropped" "ts" "$(printf '%s' "$plan" | tr '\n' ' ' | sed 's/ $//')"
if [ -f "$TMP/stale-state/rust.retry" ]; then fail "a retired suite keeps no retry list"; else pass "a retired suite keeps no retry list"; fi
plan="$(printf '%s\n' "rust engine::a::tests::x" | hs_retry_plan "$RETRY_ROOT" "$TMP/stale-state")"
expect_eq "a record of retired suites alone leaves nothing to retry" "" "$plan"
expect_eq "the selector's own files select the harden-suites tests" "lint-static harden-suites" \
    "$(select_for scripts/lib/touched_specs.sh)"

echo "every workspace crate's tests run in a suite"
# `make lint` compiles every crate's tests and runs none, so each crate needs a
# suite that runs them. Reads the real Makefile through `make -n`.
REAL_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
suite_cmds="$(make -s -n -C "$REAL_ROOT" test 2> /dev/null)
$(command_for app-lib normal)
$(command_for cli normal)"
while read -r crate; do
    if hs_is_listed "$crate" "$(hs_engine_libraries | paste -sd " " -)"; then
        needle="test-engine.sh"
    elif [ "$crate" = lucidos-e2e ]; then
        continue # the e2e scripts run it against a live engine
    elif ! hs_has_own_suite "$crate"; then
        needle="--package $crate"
    else
        needle="-p $crate"
    fi
    expect_has "$crate is tested" "$needle" "$suite_cmds"
done < <(sed -n '/^members = \[/,/^\]/p' "$REAL_ROOT/Cargo.toml" | grep -o 'crates/[a-z0-9-]*' | sed 's|crates/||')
# `make test-crates` and the `crates` suite cover the same set: every member
# without a suite of its own. Both read the tier map.
members="$(sed -n '/^members = \[/,/^\]/p' "$REAL_ROOT/Cargo.toml" | grep -o 'crates/[a-z0-9-]*' | sed 's|crates/||' | sort)"
small_members="$(for m in $members; do hs_has_own_suite "$m" || echo "$m"; done)"
makefile_crates="$(make -s -n -C "$REAL_ROOT" test-crates 2> /dev/null | tr ' ' '\n' | grep '^lucidos-' | sort)"
expect_eq "the Makefile's TEST_CRATES are the members the script calls small" "$small_members" "$makefile_crates"

# ---------------------------------------------------------------- fixture repo

REPO="$TMP/repo"
STUB_DIR="$TMP/stub"
mkdir -p "$REPO" "$STUB_DIR"
git -C "$REPO" init -q -b main
git -C "$REPO" config user.email "t@t"
git -C "$REPO" config user.name "t"
printf '.lucidos/\ntarget/\n' > "$REPO/.gitignore"
mkdir -p "$REPO/crates/lucidos-engine/src" "$REPO/crates/lucidos-app/src" "$REPO/docs/plans" "$REPO/scripts"
# A stable fingerprint keeps suite fixtures independent of real Cargo writers.
printf '#!/bin/sh\necho fixture-fingerprint\n' > "$REPO/scripts/codegen.sh"
chmod +x "$REPO/scripts/codegen.sh"
export HS_CODEGEN="$REPO/scripts/codegen.sh"
echo "fn a() {}" > "$REPO/crates/lucidos-engine/src/a.rs"
echo "export {}" > "$REPO/crates/lucidos-app/src/a.ts"
git -C "$REPO" add -A && git -C "$REPO" commit -qm base
git -C "$REPO" checkout -q -b feature
echo "fn a() { 1; }" > "$REPO/crates/lucidos-engine/src/a.rs"
echo "export const x = 1" > "$REPO/crates/lucidos-app/src/a.ts"
git -C "$REPO" add -A && git -C "$REPO" commit -qm change
ROOT="$(git -C "$REPO" rev-parse --show-toplevel)"
# The fixture repo's two crates, as `cargo metadata` would list them: no edges,
# so an engine edit reaches the engine alone. A stub, so no cargo runs.
printf '{"workspace_root":"%s","packages":[{"name":"lucidos-engine","manifest_path":"%s/crates/lucidos-engine/Cargo.toml","dependencies":[]},{"name":"lucidos-app","manifest_path":"%s/crates/lucidos-app/Cargo.toml","dependencies":[]}]}' "$REPO" "$REPO" "$REPO" > "$TMP/repo-metadata.json"
export HS_CARGO_METADATA_CMD="cat $TMP/repo-metadata.json"

# The stub reads its behaviour per suite from $STUB_DIR: <suite>.rc (exit
# code), <suite>.sleep (seconds), <suite>.child (spawn a grandchild),
# <suite>.killlane (SIGKILL the cargo lane, from the run's state directory).
cat > "$STUB_DIR/stub.sh" << 'EOF'
#!/bin/bash
s=$1
d=$(dirname "$0")
echo "start $s" >> "$d/events"
ps -o pgid= -p $$ | tr -d ' ' > "$d/$s.pgid"
printf '%s\n' "${CARGO_INCREMENTAL:-unset}" > "$d/$s.incremental"
echo ran >> "$d/$s.ran"
if [ -f "$d/$s.child" ]; then
    sleep 300 &
    echo $! > "$d/$s.childpid"
fi
while [ -f "$d/$s.hold" ]; do sleep 0.1; done
[ -f "$d/$s.say" ] && cat "$d/$s.say"
[ -f "$d/$s.killlane" ] && kill -9 "$(cat .lucidos/harden-suites/codegen-step.pid)"
[ -f "$d/$s.sleep" ] && sleep "$(cat "$d/$s.sleep")"
[ "$s" = driver ] && [ ! -f "$d/driver.notests" ] && echo "running 3 tests"
echo "end $s" >> "$d/events"
exit "$(cat "$d/$s.rc" 2>/dev/null || echo 0)"
EOF
chmod +x "$STUB_DIR/stub.sh"
export HS_STUB_CMD="$STUB_DIR/stub.sh"
# No engine answers here, through a stub CLI that prints nothing, so `start`
# never asks a real engine. HARDEN_TIER then names the tier.
cat > "$STUB_DIR/lucidos.sh" << 'EOF3'
#!/bin/bash
cat "$(dirname "$0")/lucidos.answer" 2>/dev/null
exit 0
EOF3
chmod +x "$STUB_DIR/lucidos.sh"
export HS_LUCIDOS_CMD="$STUB_DIR/lucidos.sh"
cat > "$STUB_DIR/coverage.sh" << 'EOF'
#!/bin/bash
d=$(dirname "$0")
printf '%s\n' "${2:-}" >> "$d/coverage.calls"
[ -f "$d/coverage.answer" ] && cat "$d/coverage.answer"
printf '%s\n' 'probe-private-fixture' >&2
exit "$(cat "$d/coverage.rc" 2>/dev/null || echo 0)"
EOF
chmod +x "$STUB_DIR/coverage.sh"
export HS_MAIN_CHECK_COVERAGE_CMD="$STUB_DIR/coverage.sh"
export HARDEN_TIER=full

# The build memory gate, stubbed so no test reads the real host. It records
# each label it was asked about and exits with the code in gate.rc.
cat > "$STUB_DIR/gate.sh" << 'EOF2'
#!/bin/bash
d=$(dirname "$0")
printf '%s\n' "$2" >> "$d/gate.calls"
exit "$(cat "$d/gate.rc" 2>/dev/null || echo 0)"
EOF2
chmod +x "$STUB_DIR/gate.sh"
export HS_MEMORY_GATE_CMD="$STUB_DIR/gate.sh"

hs() { (cd "$REPO" && bash "$CLI" "$@"); }
reset_stub() { rm -f "$STUB_DIR"/*.rc "$STUB_DIR"/*.sleep "$STUB_DIR"/*.child "$STUB_DIR"/*.ran \
    "$STUB_DIR"/*.pgid "$STUB_DIR"/*.incremental "$STUB_DIR"/*.childpid "$STUB_DIR"/*.killlane "$STUB_DIR"/driver.notests "$STUB_DIR"/gate.calls "$STUB_DIR"/*.say \
    "$STUB_DIR"/select.fail "$STUB_DIR"/select.out "$STUB_DIR"/*.hold "$STUB_DIR"/events "$TMP"/repo*/.lucidos/harden-retry "$TMP"/repo*/.lucidos/harden-retry-base "$TMP"/repo*/.lucidos/harden-carried "$TMP"/repo*/.lucidos/harden-included-suites; }
# A loaded host can spend many seconds before a stub writes its marker.
# An action taken before then tests a refusal or a spawn race instead.
await_file() { # <path>
    for _ in $(seq 1 1200); do [ -s "$1" ] && break; sleep 0.1; done
    expect_eq "$(basename "$1") was written" yes "$([ -s "$1" ] && echo yes)"
}
await_engine_child() { await_file "$STUB_DIR/engine.childpid"; }
commit_file() { # <relpath> <content>
    mkdir -p "$REPO/$(dirname "$1")"
    echo "$2" > "$REPO/$1"
    git -C "$REPO" add -- "$1" && git -C "$REPO" commit -qm "$1"
}

# Cheap checks must precede generation, admission and replacement of evidence.
cat > "$STUB_DIR/cheap.sh" << 'CHEAP'
#!/bin/bash
if ( : >&8 ) 2>/dev/null; then exit 99; fi
printf 'cheap\n' >> "$(dirname "$0")/cheap.calls"
if [ -f "$(dirname "$0")/cheap.sleep" ]; then
    echo $$ > "$(dirname "$0")/cheap.pid"
    echo entered > "$(dirname "$0")/cheap.entered"
    sleep 30
fi
exit "$(cat "$(dirname "$0")/cheap.rc" 2>/dev/null || echo 0)"
CHEAP
chmod +x "$STUB_DIR/cheap.sh"
export HS_GATES_CMD="$STUB_DIR/cheap.sh"

cat > "$STUB_DIR/prerequisites.sh" << 'PREREQUISITES'
#!/bin/bash
printf '%s\n' "$*" > "$(dirname "$0")/prerequisites.args"
exit "$(cat "$(dirname "$0")/prerequisites.rc" 2>/dev/null || echo 0)"
PREREQUISITES
chmod +x "$STUB_DIR/prerequisites.sh"
export HS_PREREQUISITES_CMD="$STUB_DIR/prerequisites.sh"

# An abandoned startup must never reveal earlier evidence.
mkdir -p "$REPO/.lucidos"
echo pending > "$REPO/.lucidos/harden-start.status"
hs verdict > /dev/null
expect_eq "abandoned startup refuses old evidence" 1 "$?"
hs wait --budget 1 > /dev/null
expect_eq "wait refuses abandoned startup" 1 "$?"

# An old verdict must stay hidden while a new start runs its gates.
reset_stub
mkdir -p "$REPO/.lucidos/harden-suites"
echo preserved > "$REPO/.lucidos/harden-suites/old-evidence"
touch "$STUB_DIR/cheap.sleep"
hs start > "$TMP/startup.out" 2>&1 &
startup_job=$!
await_file "$STUB_DIR/cheap.entered"
out="$(hs verdict)"
expect_eq "pending startup has no stale verdict" 3 "$?"
expect_has "pending startup is visible" "startup gates" "$out"
hs start > "$TMP/second-start.out" 2>&1
expect_eq "a second startup cannot replace evidence" 1 "$?"
out="$(hs wait --budget 1)"
expect_eq "wait joins the pending startup" 3 "$?"
hs stop > "$TMP/stop-startup.out" 2>&1
wait "$startup_job" 2>/dev/null
expect_eq "startup stop preserves old evidence" preserved "$(cat "$REPO/.lucidos/harden-suites/old-evidence")"
hs verdict > /dev/null
expect_eq "stopped startup cannot expose an old pass" 1 "$?"
rm -f "$STUB_DIR/cheap.sleep" "$STUB_DIR/cheap.entered"
# Kill only the CLI supervisor, leaving its startup worker alive. Stop must
# still own that worker, and replacement start must not overlap its lane.
reset_stub
touch "$STUB_DIR/cheap.sleep"
(cd "$REPO" && exec bash "$CLI" start) > "$TMP/killed-start.out" 2>&1 &
startup_job=$!
await_file "$STUB_DIR/cheap.entered"
supervisor="$startup_job"
old_gate="$(cat "$STUB_DIR/cheap.pid")"
# exec makes this the exact CLI pid, including on Bash 3.2.
kill -KILL "$supervisor"
hs start > "$TMP/orphan-overlap.out" 2>&1
expect_eq "an orphaned startup still excludes a second start" 1 "$?"
hs stop > "$TMP/killed-stop.out" 2>&1
expect_lacks "stop sees startup after supervisor SIGKILL" "No suite run" "$(cat "$TMP/killed-stop.out")"
gate_state="$(ps -o stat= -p "$old_gate")"
case "$gate_state" in
    "" | Z*) pass "stop drained the old startup gate" ;;
    *) fail "the old startup gate survived stop" ;;
esac
rm -f "$STUB_DIR/cheap.sleep" "$STUB_DIR/cheap.entered"
hs start > "$TMP/replacement.out" 2>&1
expect_eq "replacement starts after draining killed startup" 0 "$?"
# The drained gate cannot later launch suites into replacement evidence.
wait "$startup_job" 2>/dev/null
expect_eq "only the replacement launched engine" ran "$(cat "$STUB_DIR/engine.ran")"
reset_stub

# A run recorded but not yet holding a suite list reads as no suites, and the
# wait stays silent. The runner is a sleep this file spawned.
NOSUITES="$TMP/repo-nosuites"
git init -q "$NOSUITES"
mkdir -p "$NOSUITES/.lucidos/harden-suites"
sleep 30 &
nosuites_runner=$!
echo "$nosuites_runner" > "$NOSUITES/.lucidos/harden-suites/pid"
ps -o lstart= -p "$nosuites_runner" | sed 's/^ *//; s/ *$//' > "$NOSUITES/.lucidos/harden-suites/pid-started"
echo full > "$NOSUITES/.lucidos/harden-suites/mode"
(cd "$NOSUITES" && bash "$CLI" wait --budget 1) > "$TMP/nosuites.out" 2>&1
expect_eq "wait before the suite list exists joins the live run" 3 "$?"
expect_lacks "wait before the suite list exists is silent" "No such file" "$(cat "$TMP/nosuites.out")"
kill "$nosuites_runner"
wait "$nosuites_runner" 2>/dev/null
reset_stub
for barrier_mode in normal early; do
    reset_stub
    mkdir -p "$REPO/.lucidos/harden-suites"
    echo preserved > "$REPO/.lucidos/harden-suites/old-evidence"
    echo 'ts whole' > "$REPO/.lucidos/harden-retry"
    git -C "$REPO" rev-parse HEAD > "$REPO/.lucidos/harden-retry-base"
    echo 1 > "$STUB_DIR/cheap.rc"
    barrier_arg=""
    [ "$barrier_mode" != early ] || barrier_arg=--early
    hs start $barrier_arg --include-suite gateway > "$TMP/barrier.out" 2>&1
    expect_eq "$barrier_mode refuses a failed cheap barrier" 1 "$?"
    expect_eq "$barrier_mode preserves old suite evidence" preserved \
        "$(cat "$REPO/.lucidos/harden-suites/old-evidence" 2>/dev/null)"
    expect_eq "$barrier_mode preserves retry obligations" 'ts whole' \
        "$(cat "$REPO/.lucidos/harden-retry" 2>/dev/null)"
    expect_eq "$barrier_mode runs selected static lint" ran "$(cat "$STUB_DIR/lint-static.ran" 2>/dev/null)"
    expect_eq "$barrier_mode starts no codegen" "" "$(cat "$STUB_DIR/codegen-step.ran" 2>/dev/null)"
    expect_eq "$barrier_mode requests no memory admission" "" "$(cat "$STUB_DIR/gate.calls" 2>/dev/null)"
done
rm -f "$STUB_DIR/cheap.rc"
reset_stub

mkdir -p "$REPO/.lucidos/harden-suites"
echo preserved > "$REPO/.lucidos/harden-suites/old-evidence"
echo 1 > "$STUB_DIR/prerequisites.rc"
hs start --include-suite ts > "$TMP/prerequisites.out" 2>&1
expect_eq "missing host prerequisites refuse start" 1 "$?"
expect_has "the included suite is preflighted" ts "$(cat "$STUB_DIR/prerequisites.args")"
expect_eq "prerequisite refusal cannot emit previous timings" '{}' "$(hs timings)"
expect_eq "prerequisite refusal records refused" refused "$(cat "$REPO/.lucidos/harden-start.status")"
expect_eq "prerequisite refusal preserves evidence" preserved "$(cat "$REPO/.lucidos/harden-suites/old-evidence")"
expect_eq "prerequisite refusal starts no codegen" "" "$(cat "$STUB_DIR/codegen-step.ran" 2>/dev/null)"
rm -f "$STUB_DIR/prerequisites.rc"
reset_stub

cat > "$STUB_DIR/build-prerequisites.sh" <<'BUILD_PRECHECK'
#!/bin/bash
printf 'fixture native prerequisite failure: %s\n' "$*" >&2
exit 72
BUILD_PRECHECK
chmod +x "$STUB_DIR/build-prerequisites.sh"
echo 1 > "$STUB_DIR/cheap.rc"
echo 2 > "$STUB_DIR/lint-static.rc"
HS_BUILD_PREREQUISITES_CMD="$STUB_DIR/build-prerequisites.sh" hs start \
    --include-suite app-lib > "$TMP/build-precheck.out" 2>&1
expect_eq "combined startup failure refuses start" 1 "$?"
expect_has "combined startup reports cheap failure" "Independent hardening gates failed" "$(cat "$TMP/build-precheck.out")"
expect_has "combined startup reports desktop scope" "-p lucidos-app" "$(cat "$TMP/build-precheck.out")"
expect_has "combined startup reports selected lint failure" "lint-static failed during startup" "$(cat "$TMP/build-precheck.out")"
expect_eq "combined startup requests no build slot" "" "$(cat "$STUB_DIR/gate.calls" 2>/dev/null)"
reset_stub

echo "selected independent suites collect failures before codegen or Cargo"
for barrier_mode in normal early; do
    reset_stub
    echo 1 > "$STUB_DIR/lint-static.rc"
    echo 2 > "$STUB_DIR/codegen.rc"
    barrier_arg=""
    [ "$barrier_mode" != early ] || barrier_arg=--early
    hs start $barrier_arg --include-suite codegen > "$TMP/barrier.out" 2>&1
    expect_eq "$barrier_mode refuses failing selected independent suites" 1 "$?"
    expect_eq "$barrier_mode runs static lint" ran "$(cat "$STUB_DIR/lint-static.ran" 2>/dev/null)"
    expect_eq "$barrier_mode also runs codegen fixtures" ran "$(cat "$STUB_DIR/codegen.ran" 2>/dev/null)"
    expect_eq "$barrier_mode queues no compilation after selected failures" "" "$(cat "$STUB_DIR/gate.calls" 2>/dev/null)"
    if [ -f "$STUB_DIR/codegen-step.ran" ] || [ -f "$STUB_DIR/engine.ran" ]; then
        fail "$barrier_mode compiled after selected independent failure"
    else
        pass "$barrier_mode compiled nothing after selected independent failure"
    fi
done
reset_stub

echo "a safe-path docs fix cannot reuse a cheap-gate pass"
reset_stub
hs start > "$TMP/docs-gates.out" 2>&1
hs wait --budget 20 > /dev/null
commit_file docs/plans/cheap-check.md "a review fix"
echo 1 > "$STUB_DIR/cheap.rc"
hs verdict > "$TMP/docs-gates.out" 2>&1
expect_eq "a cheap failure after safe-path docs refuses certification" 1 "$?"
expect_has "verdict names the changed cheap-gate inputs" "cheap" "$(cat "$TMP/docs-gates.out")"
reset_stub

echo "runner static lint consumes the successful independent knowhow barrier"
reset_stub
mkdir -p "$TMP/static-bin"
cat > "$TMP/static-bin/make" <<'STATIC_MAKE'
#!/bin/sh
printf '%s\n' "$*" > "$STATIC_CALLS"
exit 1
STATIC_MAKE
chmod +x "$TMP/static-bin/make"
export STATIC_CALLS="$TMP/static-calls"
HS_STUB_CMD='' HS_BUILD_PREREQUISITES_CMD=/usr/bin/true PATH="$TMP/static-bin:$PATH" hs start > "$TMP/static.out" 2>&1
expect_eq "a real static command failure refuses startup" 1 "$?"
expect_lacks "runner retains knowhow coverage" "LINT_STATIC_TARGETS=" "$(cat "$STATIC_CALLS" 2>/dev/null)"
reset_stub

echo "start runs suites when a macOS seatbelt cannot nest"
PREFLIGHT_STUBS="$TMP/preflight-bin"
mkdir -p "$PREFLIGHT_STUBS"
printf '#!/bin/bash\necho Darwin\n' > "$PREFLIGHT_STUBS/uname"
printf '#!/bin/bash\nexit 71\n' > "$PREFLIGHT_STUBS/sandbox-exec"
chmod +x "$PREFLIGHT_STUBS/uname" "$PREFLIGHT_STUBS/sandbox-exec"
PATH="$PREFLIGHT_STUBS:$PATH" hs start > "$TMP/out" 2>&1
expect_eq "a refused seatbelt never refuses start" 0 "$?"
out="$(hs wait --budget 20)"
expect_eq "suites complete after the refused seatbelt" 0 "$?"
expect_has "the engine suite ran" "engine PASS" "$out"
expect_has "the TypeScript suite ran" "ts PASS" "$out"
reset_stub

echo "precheck: Rust diff runs cargo check with CARGO_INCREMENTAL=0"
reset_stub
cat > "$STUB_DIR/precheck.sh" << 'PRECHECK'
#!/bin/bash
d=$(dirname "$0")
printf '%s\n' "$*" > "$d/precheck.args"
printf '%s\n' "${CARGO_INCREMENTAL:-unset}" > "$d/precheck.incremental"
exit "$(cat "$d/precheck.rc" 2>/dev/null || echo 0)"
PRECHECK
chmod +x "$STUB_DIR/precheck.sh"
HS_PRECHECK_CMD="$STUB_DIR/precheck.sh" hs precheck > "$TMP/out" 2>&1
expect_eq "precheck exits 0 on Rust diff" 0 "$?"
expect_eq "precheck scopes to touched crate" "-p lucidos-engine" "$(cat "$STUB_DIR/precheck.args")"
expect_eq "precheck exports CARGO_INCREMENTAL=0" "0" "$(cat "$STUB_DIR/precheck.incremental")"
rm -f "$STUB_DIR/precheck.args" "$STUB_DIR/precheck.incremental"

echo "early run defers Cargo suites and codegen-step, then normal start carries non-Cargo suites"
reset_stub
hs start --early > "$TMP/out" 2>&1
expect_eq "early start exits 0 once non-Cargo suites ran" 0 "$?"
expect_has "early selects lint, engine and ts" "Suites (early): lint-static lint-rust engine ts" "$(cat "$TMP/out")"
out="$(hs wait --budget 20)"
rc=$?
expect_eq "early wait with deferred Cargo suites asks for RERUN" 2 "$rc"
expect_has "early defers lint-rust" "lint-rust VOID deferred in early mode" "$out"
expect_has "early defers engine" "engine VOID deferred in early mode" "$out"
expect_has "early defers ts (codegen reader)" "ts VOID deferred in early mode" "$out"
expect_has "early runs lint-static" "lint-static PASS" "$out"
if [ -f "$STUB_DIR/lint-rust.ran" ]; then fail "early ran lint-rust"; else pass "early skipped lint-rust"; fi
if [ -f "$STUB_DIR/engine.ran" ]; then fail "early ran engine"; else pass "early skipped engine"; fi
if [ -f "$STUB_DIR/ts.ran" ]; then fail "early ran ts before codegen-step"; else pass "early skipped ts"; fi
if [ -f "$STUB_DIR/codegen-step.ran" ]; then fail "early ran codegen-step"; else pass "early skipped codegen-step"; fi
if [ -s "$STUB_DIR/gate.calls" ]; then fail "early called memory gate"; else pass "early skipped memory gate"; fi

rm -f "$STUB_DIR/lint-static.ran" "$STUB_DIR/ts.ran" "$STUB_DIR/knowhow-generated.ran"
hs start > "$TMP/out" 2>&1
expect_eq "follow-up normal start exits 0" 0 "$?"
out="$(hs wait --budget 20)"
rc=$?
expect_eq "follow-up normal wait passes" 0 "$rc"
expect_has "follow-up carries lint-static" "lint-static PASS carried from" "$out"
expect_has "follow-up runs lint-rust" "lint-rust PASS" "$out"
expect_has "follow-up runs engine" "engine PASS" "$out"
expect_has "follow-up runs ts after codegen-step" "ts PASS" "$out"
if [ -f "$STUB_DIR/lint-static.ran" ]; then fail "follow-up re-ran carried lint-static"; else pass "follow-up skipped carried lint-static"; fi
expect_eq "cargo lane exports CARGO_INCREMENTAL=0" "0" "$(cat "$STUB_DIR/engine.incremental")"
expect_eq "lint-rust exports CARGO_INCREMENTAL=0" "0" "$(cat "$STUB_DIR/lint-rust.incremental")"

echo "early run skips build prerequisites and preserves retry state"
reset_stub
printf 'engine\n' > "$REPO/.lucidos/harden-retry"
git -C "$REPO" rev-parse HEAD > "$REPO/.lucidos/harden-retry-base"
HS_BUILD_PREREQUISITES_CMD=/usr/bin/false hs start --early > "$TMP/out" 2>&1
expect_eq "early start ignores failing build prerequisites" 0 "$?"
out="$(hs wait --budget 20)"
expect_eq "early retry wait asks for RERUN" 2 "$?"
if [ -f "$REPO/.lucidos/harden-retry" ]; then pass "early wait preserved harden-retry"; else fail "early wait deleted harden-retry"; fi
if [ -f "$REPO/.lucidos/harden-retry-base" ]; then pass "early wait preserved harden-retry-base"; else fail "early wait deleted harden-retry-base"; fi
printf 'lint-static\n' > "$REPO/.lucidos/harden-retry"
HS_BUILD_PREREQUISITES_CMD=/usr/bin/false hs start --early > "$TMP/out" 2>&1
expect_eq "early non-cargo retry start ignores failing build prerequisites" 0 "$?"
out="$(hs wait --budget 20)"
expect_eq "early non-cargo retry wait still asks for RERUN" 2 "$?"
if [ -f "$REPO/.lucidos/harden-retry" ]; then pass "early non-cargo retry preserved harden-retry"; else fail "early non-cargo retry deleted harden-retry"; fi
if [ -f "$REPO/.lucidos/harden-retry-base" ]; then pass "early non-cargo retry preserved harden-retry-base"; else fail "early non-cargo retry deleted harden-retry-base"; fi
rm -f "$REPO/.lucidos/harden-retry" "$REPO/.lucidos/harden-retry-base"

echo "normal run, clean"
reset_stub
hs start > "$TMP/out" 2>&1
expect_eq "start exits 0 once its suites ran" 0 "$?"
expect_has "selects lint, engine and ts" "Suites (normal): lint-static lint-rust engine ts" "$(cat "$TMP/out")"
out="$(hs wait --budget 20)"
rc=$?
expect_eq "wait exit" 0 "$rc"
expect_eq "no coverage answer records off" off "$(cat "$REPO/.lucidos/harden-suites/main-check-setting")"
expect_has "engine passes" "engine PASS" "$out"
expect_has "ts passes" "ts PASS" "$out"
expect_eq "run shares the caller's process group" "$(ps -o pgid= -p $$ | tr -d ' ')" "$(cat "$STUB_DIR/engine.pgid")"

expect_eq "the gate was asked before the codegen step and each cargo suite only" \
    "the /harden codegen step
the /harden lint-rust suite
the /harden engine suite" "$(cat "$STUB_DIR/gate.calls")"

# Overlap check on the stub's event log: a cargo-lane entry starts only after
# the previous one ended, and a codegen reader starts only after the step ended.
lane_overlaps() { # <events-file>
    awk '
        { kind = $1; s = $2 }
        s == "codegen-step" || s == "lint-rust" || s == "engine" || s == "driver" || s == "gateway" {
            if (kind == "start") { if (open != "") print open " overlaps " s; open = s }
            else if (open == s) open = ""
        }
        kind == "end" && s == "codegen-step" { codegen_done = 1 }
        kind == "start" && (s == "ts" || s == "vitest" || s == "knowhow-generated") && !codegen_done {
            print s " started before the codegen step ended"
        }
    ' "$1"
}
expect_eq "the codegen step ran once" "1" "$(grep -c -x 'start codegen-step' "$STUB_DIR/events")"
expect_eq "no lane entry overlaps another, and readers start after codegen" "" "$(lane_overlaps "$STUB_DIR/events")"
expect_eq "the codegen step leads the lane" "start codegen-step" "$(grep -E '^start (codegen-step|engine)$' "$STUB_DIR/events" | head -1)"

echo "main check coverage fails closed and records the round's decision"
coverage_state="$REPO/.lucidos/harden-suites"
coverage_here='{"mode":"here","reason":"verified"}'
coverage_off='{"mode":"off","reason":"probe-unreadable"}'
timed_coverage() { hs timings | jq -c '.main_check_coverage'; }
for bad_answer in '' 'here' '{broken' \
    '{"mode":"here","reason":"probe-private-fixture"}' \
    '{"mode":"here","reason":"git-push-refused"}' \
    '{"mode":"here","reason":"verified","extra":"probe-private-fixture"}' \
    '{"mode":"off","mode":"here","reason":"verified"}' \
    "$coverage_here$coverage_here" nonzero missing; do
    reset_stub
    probe_cmd="$HS_MAIN_CHECK_COVERAGE_CMD"
    case "$bad_answer" in
        nonzero) echo "$coverage_here" > "$STUB_DIR/coverage.answer"; echo 1 > "$STUB_DIR/coverage.rc" ;;
        missing) probe_cmd="$STUB_DIR/no-python" ;;
        *) printf '%s\n' "$bad_answer" > "$STUB_DIR/coverage.answer" ;;
    esac
    HS_MAIN_CHECK_COVERAGE_CMD="$probe_cmd" hs start > "$TMP/coverage.out" 2>&1
    expect_eq "unreadable probe still starts ($bad_answer)" 0 "$?"
    out="$(cat "$TMP/coverage.out")"
    expect_has "unreadable probe explains the fallback" 'Main check coverage: off (probe-unreadable): full local suites run' "$out"
    expect_lacks "probe details stay private" 'probe-private-fixture' "$out"
    expect_has "unreadable probe keeps the full suite selection" 'Suites (normal): lint-static lint-rust engine ts' "$out"
    expect_eq "timings carry only the fallback decision" "$coverage_off" "$(timed_coverage)"
done

reset_stub
printf '%s\n' "$coverage_here" > "$STUB_DIR/coverage.answer"
: > "$STUB_DIR/coverage.calls"
printf 'running 1 test\ntest guard_tests::example ... ok\n' > "$STUB_DIR/engine-touched.say"
hs start --include-suite agents > "$TMP/coverage.out" 2>&1
expect_eq "verified start accepts an explicit agents request" 0 "$?"
expect_has "start prints the verified decision" 'Main check coverage: here (verified)' "$(cat "$TMP/coverage.out")"
expect_eq "start records the reason" verified "$(cat "$coverage_state/main-check-reason" 2>/dev/null)"
printf '%s\n' '{"mode":"off","reason":"git-push-refused"}' > "$STUB_DIR/coverage.answer"
out="$(hs wait --budget 20)"
expect_eq "verdict still selects with the recorded mode" 0 "$?"
expect_has "verified coverage selects the narrower engine suite" 'engine-touched PASS' "$out"
expect_has "verified coverage still runs the explicit agents suite" 'agents PASS' "$out"
expect_eq "timings export the exact start decision" "$coverage_here" "$(timed_coverage)"
expect_eq "only start calls the probe, in JSON mode" '--json' "$(cat "$STUB_DIR/coverage.calls")"
rm -f "$coverage_state/main-check-reason"
out="$(hs verdict)"
expect_eq "an older covered round still selects using the recorded mode" 0 "$?"
expect_eq "timings omit coverage for an older round" false "$(hs timings | jq 'has("main_check_coverage")')"

reset_stub
coverage_delegated='{"mode":"another-host","reason":"landing-another-host"}'
printf '%s\n' "$coverage_delegated" > "$STUB_DIR/coverage.answer"
printf 'running 1 test\ntest guard_tests::example ... ok\n' > "$STUB_DIR/engine-touched.say"
hs start > "$TMP/coverage.out" 2>&1
expect_eq "delegated coverage still starts" 0 "$?"
expect_has "delegation prints its reason" 'Main check coverage: another-host (landing-another-host)' "$(cat "$TMP/coverage.out")"
expect_has "delegation keeps the covered suite selection" 'engine-touched' "$(cat "$coverage_state/suites")"
expect_eq "timings report delegated coverage" "$coverage_delegated" "$(timed_coverage)"

printf '%s\n' '{"mode":"off","reason":"git-push-refused"}' > "$STUB_DIR/coverage.answer"
hs start > "$TMP/coverage.out" 2>&1
expect_eq "a valid off decision still starts" 0 "$?"
expect_has "off prints its specific reason" 'Main check coverage: off (git-push-refused): full local suites run' "$(cat "$TMP/coverage.out")"
expect_eq "timings report the specific reason for fallback" '{"mode":"off","reason":"git-push-refused"}' "$(timed_coverage)"

echo "explicit suites add coverage and survive retry and full rounds"
reset_stub
printf '%s\n' "$coverage_here" > "$STUB_DIR/coverage.answer"
printf '%s\n' 'running 1 test' 'test guard_tests::fixture ... ok' > "$STUB_DIR/engine-touched.say"
echo 1 > "$STUB_DIR/gateway.rc"
hs start --include-suite gateway --include-suite gateway > "$TMP/out" 2>&1
rc=$?
[ "$rc" -eq 0 ] || cat "$TMP/out"
expect_eq "repeatable includes are accepted" 0 "$rc"
expect_eq "included cargo suite executes once" 1 "$(cat "$STUB_DIR/gateway.ran" 2>/dev/null | wc -l | tr -d ' ')"
expect_eq "included cargo work shares the serial lane" "" "$(lane_overlaps "$STUB_DIR/events")"
expect_has "automatic suites remain selected" lint-rust "$(cat "$REPO/.lucidos/harden-suites/suites")"
expect_eq "request evidence is deduplicated" gateway "$(cat "$REPO/.lucidos/harden-suites/included-suites" 2>/dev/null)"
out="$(hs wait --budget 20)"
expect_eq "an included failure fails the verdict" 1 "$?"
expect_has "included suite has its own verdict" 'gateway FAIL' "$out"
rm -f "$STUB_DIR/gateway.rc"
commit_file crates/lucidos-engine/src/include_source.rs 'fn included() {}'
hs start > /dev/null 2>&1
out="$(hs wait --budget 20)"
expect_eq "source changes after included failure require a full round" 2 "$?"
expect_has "retry retains requests" gateway "$(cat "$REPO/.lucidos/harden-suites/included-suites" 2>/dev/null)"
hs start > /dev/null 2>&1
out="$(hs wait --budget 20)"
expect_eq "ordinary full start retains required coverage and passes" 0 "$?"
expect_has "included suite still runs with a covering main check" 'gateway PASS' "$out"
before="$(cat "$REPO/.lucidos/harden-suites/start-sha")"
echo retained > "$REPO/.lucidos/harden-suites/evidence-sentinel"
hs start --include-suite nonexistent > "$TMP/out" 2>&1
expect_eq "unknown suite refused even with command stubs" 1 "$?"
expect_has "invalid name is explained" 'unknown suite' "$(cat "$TMP/out")"
expect_eq "invalid request leaves evidence intact" "$before" "$(cat "$REPO/.lucidos/harden-suites/start-sha")"
expect_eq "invalid request never replaces the run directory" retained "$(cat "$REPO/.lucidos/harden-suites/evidence-sentinel")"
hs start --include-suite > /dev/null 2>&1
expect_eq "missing include argument is refused" 1 "$?"
rm -f "$STUB_DIR/coverage.answer"
hs start --include-suite gateway > /dev/null 2>&1
expect_eq "uncovered selection also runs the include once per start" 4 "$(wc -l < "$STUB_DIR/gateway.ran" | tr -d ' ')"
hs wait --budget 20 > /dev/null
expect_eq "uncovered include verdict passes" 0 "$?"
HARDEN_TIER=fast hs start --include-suite gateway > /dev/null 2>&1
expect_has "fast tier preserves explicit cargo coverage" gateway "$(cat "$REPO/.lucidos/harden-suites/suites")"
HARDEN_TIER=fast hs wait --budget 20 > /dev/null
expect_eq "fast include verdict passes" 0 "$?"
echo gateway > "$REPO/.lucidos/harden-retry"
hs start --include-suite cli --include-suite gateway > "$TMP/out" 2>&1
expect_lacks "a new include replaces retry selection with a full round" 'a retry of what failed' "$(cat "$TMP/out")"
expect_has "distinct include requests both survive" cli "$(cat "$REPO/.lucidos/harden-suites/included-suites")"
out="$(hs wait --budget 20)"
expect_eq "new requirements pass only after the full round" 0 "$?"
expect_has "the newly included suite ran" 'cli PASS' "$out"
rm -f "$STUB_DIR/ts.ran" "$STUB_DIR/driver.ran"
hs start --include-suite ts --include-suite driver > /dev/null 2>&1
hs wait --budget 20 > /dev/null
expect_eq "automatic and explicit requests execute once" ran "$(cat "$STUB_DIR/ts.ran")"
expect_eq "an explicit driver executes once after the lane" ran "$(cat "$STUB_DIR/driver.ran")"
git -C "$REPO" reset -q --hard HEAD~1
rm -f "$REPO/.lucidos/harden-suites/included-suites"

echo "an include of an owed suite keeps the retry and its baseline"
reset_stub
state="$REPO/.lucidos/harden-suites"
retry="$REPO/.lucidos/harden-retry"
retry_base="$REPO/.lucidos/harden-retry-base"
include_file="$REPO/.lucidos/harden-included-suites"
echo 1 > "$STUB_DIR/ts.rc"
hs start --include-suite e2e-touched > "$TMP/out" 2>&1
expect_eq "first include starts" 0 "$?"
expect_lacks "first include is not called owed" 'Already owed' "$(cat "$TMP/out")"
expect_lacks "first include is not called new" 'New requirement' "$(cat "$TMP/out")"
expect_eq "first include has no decision in timings" false "$(hs timings | jq 'has("include_decision")')"
out="$(hs wait --budget 20)"
expect_eq "the original full round fails" 1 "$?"
expect_eq "only ts is owed" ts "$(cat "$retry")"
expect_has "FAIL names the owed suites" 'The next start retries only: ts.' "$out"
expect_has "FAIL explains retry completion" 'only standalone tests change' "$out"
expect_has "FAIL discourages duplicate includes" '--include-suite adds nothing' "$out"
cp "$retry_base" "$TMP/saved-base"
cp -R "$state" "$TMP/saved-run"
for request in ts cli; do
    echo 1 > "$STUB_DIR/cheap.rc"
    hs start --include-suite "$request" > "$TMP/out" 2>&1
    expect_eq "gates refuse startup for $request" 1 "$?"
    expect_eq "refused $request leaves the retry record" ts "$(cat "$retry")"
    expect_eq "refused $request leaves the baseline" 0 "$(cmp -s "$retry_base" "$TMP/saved-base"; echo $?)"
    expect_eq "refused $request leaves the persisted include" e2e-touched "$(cat "$include_file")"
    expect_eq "refused $request leaves the previous run directory untouched" '' "$(diff -r "$TMP/saved-run" "$state")"
done
rm -f "$STUB_DIR/cheap.rc" "$STUB_DIR/ts.rc"
hs start --include-suite ts > "$TMP/out" 2>&1
expect_eq "an owed include starts" 0 "$?"
expect_has "the duplicate keeps the retry" 'Suites (normal, a retry of what failed): ts' "$(cat "$TMP/out")"
expect_has "the duplicate is explained" 'Already owed by the retry: ts.' "$(cat "$TMP/out")"
expect_eq "the retry selects only ts" ts "$(cat "$state/suites")"
expect_eq "the owed include preserves the record" ts "$(cat "$retry" 2>/dev/null)"
expect_eq "the owed include preserves the baseline" 0 "$(cmp -s "$retry_base" "$TMP/saved-base"; echo $?)"
expect_eq "timings carry the owed decision" '{"owed":["ts"],"new":[]}' "$(hs timings | jq -c '.include_decision')"
expect_eq "the duplicate persists with the earlier include" $'e2e-touched\nts' "$(cat "$include_file")"
expect_eq "the retry records both includes" $'e2e-touched\nts' "$(cat "$state/included-suites")"
out="$(hs wait --budget 20)"
expect_eq "the owed-include retry passes" 0 "$?"
expect_has "the retry classifies no commits" 'no commits (test-only)' "$out"
git -C "$REPO" rev-parse HEAD > "$REPO/.lucidos/harden-review-head"
out="$(HS_FACTORY_EVIDENCE_CMD=/usr/bin/true hs certify 2>&1)"
expect_eq "a passing owed-include retry cannot certify" 1 "$?"
expect_has "certify explains that exact coverage is missing" 'No domain certificate' "$out"
hs start > /dev/null 2>&1
hs wait --budget 20 > /dev/null
expect_eq "the later full round passes" 0 "$?"
expect_eq "the later full round records both includes" $'e2e-touched\nts' "$(cat "$state/included-suites")"
expect_eq "the later full round selects both includes" $'e2e-touched\nts' "$(grep -x -e e2e-touched -e ts "$state/suites" | sort)"
expect_eq "decision evidence does not leak to the next round" false "$(hs timings | jq 'has("include_decision")')"

echo "an owed include keeps named tests and unfinished siblings"
reset_stub
printf '%s\n' 'engine-touched guard_tests::failed' crates ts > "$retry"
git -C "$REPO" rev-parse HEAD > "$retry_base"
echo 'running 1 test' > "$STUB_DIR/engine-touched.say"
echo 1 > "$STUB_DIR/ts.rc"
hs start --include-suite engine-touched --include-suite ts > "$TMP/out" 2>&1
expect_eq "all three obligations run" $'engine-touched\ncrates\nts' "$(cat "$state/suites")"
expect_eq "the test name remains exact" guard_tests::failed "$(cat "$state/engine-touched.retry" 2>/dev/null)"
expect_eq "the named retry does not run whole" no "$([ ! -e "$state/engine-touched.whole-retry" ] && echo no)"
out="$(hs wait --budget 20)"
expect_eq "an owed suite that still fails cannot pass" 1 "$?"
expect_eq "only the remaining failure is recorded" ts "$(cat "$retry")"
rm -f "$STUB_DIR/ts.rc"
hs start --include-suite ts > "$TMP/out" 2>&1
expect_has "an unchanged include still keeps a retry" 'a retry of what failed' "$(cat "$TMP/out")"
expect_eq "an unchanged include emits no decision" false "$(hs timings | jq 'has("include_decision")')"
hs wait --budget 20 > /dev/null

echo "a new include discards the entire retry plan"
reset_stub
printf '%s\n' 'engine-touched guard_tests::failed' ts > "$retry"
printf 'running 1 test\ntest guard_tests::example ... ok\n' > "$STUB_DIR/engine-touched.say"
hs start --include-suite ts --include-suite cli --include-suite engine-touched > "$TMP/out" 2>&1
expect_lacks "a mixed include starts a full round" 'a retry of what failed' "$(cat "$TMP/out")"
expect_has "new include explains the cost" 'New requirement: cli.' "$(cat "$TMP/out")"
expect_has "new include announces the full set" 'runs the full set' "$(cat "$TMP/out")"
expect_eq "timings distinguish both kinds of include" '{"owed":["engine-touched","ts"],"new":["cli"]}' \
    "$(hs timings | jq -c '.include_decision')"
expect_eq "no retry filters survive promotion" '' "$(find "$state" -name '*.retry' -o -name '*.whole-retry')"
expect_lacks "the full engine command does not narrow to the failed test" 'guard_tests::failed' \
    "$(HS_STUB_CMD='' hs_suite_command engine-touched normal "$state")"
hs wait --budget 20 > /dev/null
expect_eq "the mixed include passes the full set" 0 "$?"

echo "owed includes do not relax the passing retry rule"
for baseline_case in source missing; do
    reset_stub
    echo ts > "$retry"
    if [ "$baseline_case" = source ]; then
        git -C "$REPO" rev-parse HEAD > "$retry_base"
        commit_file crates/lucidos-engine/src/owed_include_source.rs 'fn changed() {}'
        reason=crates/lucidos-engine/src/owed_include_source.rs
    else
        reason='unverifiable baseline'
    fi
    hs start --include-suite ts > "$TMP/out" 2>&1
    expect_has "$baseline_case case starts a retry" 'a retry of what failed' "$(cat "$TMP/out")"
    out="$(hs wait --budget 20)"
    expect_eq "$baseline_case case still requires a full round" 2 "$?"
    expect_has "$baseline_case case explains the rerun" "$reason" "$out"
    if [ "$baseline_case" = source ]; then git -C "$REPO" reset -q --hard HEAD~1; fi
done

echo "a slow codegen step holds its readers and the lane"
reset_stub
echo 2 > "$STUB_DIR/codegen-step.sleep"
echo 1 > "$STUB_DIR/engine.sleep"
hs start > /dev/null 2>&1
hs wait --budget 20 > /dev/null
expect_eq "a slow step still passes" 0 "$?"
expect_eq "no lane entry overlaps another, and readers start after codegen" "" "$(lane_overlaps "$STUB_DIR/events")"

echo "a failed codegen step fails its readers"
reset_stub
echo 1 > "$STUB_DIR/codegen-step.rc"
hs start > /dev/null 2>&1
out="$(hs wait --budget 20)"
expect_eq "a failed step fails the run" 1 "$?"
expect_has "ts fails" "ts FAIL" "$out"
expect_has "freshness fails" "knowhow-generated FAIL" "$out"
expect_has "engine still runs" "engine PASS" "$out"
expect_has "the reader's log points at the step's log" "codegen-step.log" "$(cat "$REPO/.lucidos/harden-suites/ts.log")"
if [ -f "$STUB_DIR/ts.ran" ]; then fail "ts ran on a failed codegen step"; else pass "ts never ran"; fi
rm -f "$REPO/.lucidos/harden-retry"

echo "a lane killed mid-codegen releases its readers"
reset_stub
touch "$STUB_DIR/codegen-step.killlane"
hs start > /dev/null 2>&1
out="$(hs wait --budget 20)"
expect_eq "a killed lane asks for a rerun" 2 "$?"
expect_has "the reader is missing, not running" "ts MISSING" "$out"
if [ -f "$STUB_DIR/ts.ran" ]; then fail "ts ran without a codegen step"; else pass "ts never ran"; fi

echo "a refused memory gate starts no cargo suite"
reset_stub
echo 72 > "$STUB_DIR/gate.rc"
hs start > /dev/null 2>&1
out="$(hs wait --budget 20)"
rc=$?
expect_eq "a refused suite asks for a rerun" 2 "$rc"
expect_has "names the gate" "engine VOID refused by the build memory gate" "$out"
expect_has "a refused codegen step voids its readers" "ts VOID refused by the build memory gate" "$out"
if [ -f "$STUB_DIR/engine.ran" ]; then fail "the engine suite ran on a refused gate"; else pass "the engine suite never ran"; fi
if [ -f "$STUB_DIR/codegen-step.ran" ]; then fail "codegen ran on a refused gate"; else pass "codegen never ran"; fi
expect_has "a refused codegen step voids first-paint" "first-paint VOID refused by the build memory gate" "$out"
if [ -f "$STUB_DIR/lint-static.ran" ]; then pass "a non-cargo suite still ran"; else fail "the lint-static suite did not run"; fi
rm -f "$STUB_DIR/gate.rc"
hs start > /dev/null 2>&1
hs wait --budget 20 > /dev/null
expect_eq "a fresh run after recovery passes" 0 "$?"

echo "a gate refused inside make reads VOID, not FAIL"
reset_stub
echo 2 > "$STUB_DIR/engine.rc"
echo "ERROR: build refused on host memory: engine tests did not start" > "$STUB_DIR/engine.say"
hs start > /dev/null 2>&1
out="$(hs wait --budget 20)"
expect_eq "a nested refusal asks for a rerun" 2 "$?"
expect_has "names the gate" "engine VOID refused by the build memory gate" "$out"
reset_stub
hs start > /dev/null 2>&1
hs wait --budget 20 > /dev/null
expect_eq "the clean run the next cases build on passes" 0 "$?"

echo "allowlisted changes keep the result"
commit_file docs/plans/p.md plan
commit_file docs/code-review-priors.md prior
hs verdict > /dev/null
expect_eq "allowlisted commits: PASS" 0 "$?"
echo "draft" > "$REPO/docs/temporary-measures.md"
hs verdict > /dev/null
expect_eq "allowlisted untracked file: PASS" 0 "$?"
rm "$REPO/docs/temporary-measures.md"

echo "other changes void it"
echo "fn a() { 2; }" > "$REPO/crates/lucidos-engine/src/a.rs"
out="$(hs verdict)"
rc=$?
expect_eq "unstaged edit: RERUN" 2 "$rc"
expect_has "names the path" "VOID crates/lucidos-engine/src/a.rs" "$out"
git -C "$REPO" add -A
hs verdict > /dev/null
expect_eq "staged edit: RERUN" 2 "$?"
git -C "$REPO" reset -q --hard
mkdir -p "$REPO/system-knowhow" && echo new > "$REPO/system-knowhow/n.md"
hs verdict > /dev/null
expect_eq "untracked file: RERUN" 2 "$?"
rm -rf "$REPO/system-knowhow"

echo "an untracked file deleted since the start voids it"
reset_stub
echo "draft" > "$REPO/crates/lucidos-engine/src/stray.rs"
hs start > /dev/null 2>&1
rm "$REPO/crates/lucidos-engine/src/stray.rs"
out="$(hs wait --budget 20)"
expect_eq "deleted untracked file: RERUN" 2 "$?"
expect_has "names it" "VOID crates/lucidos-engine/src/stray.rs" "$out"
commit_file crates/lucidos-engine/src/b.rs "fn b() {}"
hs verdict > /dev/null
expect_eq "committed fix: RERUN" 2 "$?"

echo "an edit made mid-run and undone still voids"
reset_stub
echo 3 > "$STUB_DIR/engine.sleep"
hs start > /dev/null 2>&1 &
BG=$!
# The edit waits for the engine suite to start: an earlier edit fails the start.
await_file "$STUB_DIR/engine.ran"
cp "$REPO/crates/lucidos-engine/src/a.rs" "$TMP/a.rs.bak"
echo "fn a() { 3; }" > "$REPO/crates/lucidos-engine/src/a.rs"
wait $BG
cp "$TMP/a.rs.bak" "$REPO/crates/lucidos-engine/src/a.rs"
out="$(hs wait --budget 20)"
rc=$?
expect_eq "mid-run edit: RERUN" 2 "$rc"
expect_has "engine voided by its exit stamp" "engine VOID crates/lucidos-engine/src/a.rs" "$out"
if [ -f "$STUB_DIR/driver.ran" ]; then fail "driver skipped after a void"; else pass "driver skipped after a void"; fi

echo "a failing suite"
reset_stub
echo 1 > "$STUB_DIR/ts.rc"
hs start > /dev/null 2>&1
out="$(hs wait --budget 20)"
expect_eq "failing ts: FAIL" 1 "$?"
expect_has "names ts" "ts FAIL" "$out"

echo "a failing suite is reported while a slow one still runs"
reset_stub
printf '%s\n' "$coverage_here" > "$STUB_DIR/coverage.answer"
printf 'running 1 test\ntest guard_tests::example ... ok\n' > "$STUB_DIR/engine-touched.say"
echo 1 > "$STUB_DIR/ts.rc"
echo 30 > "$STUB_DIR/engine-touched.sleep"
hs start > /dev/null 2>&1 &
BG=$!
await_file "$STUB_DIR/engine-touched.ran"
started=$SECONDS
out="$(hs wait --budget 25)"
rc=$?
expect_eq "the early failure: FAIL" 1 "$rc"
if [ $((SECONDS - started)) -lt 20 ]; then pass "wait returned before the slow suite ended"; else fail "wait waited for the slow suite"; fi
expect_has "names ts" "ts FAIL" "$out"
expect_has "names the suite still running" "engine-touched RUNNING" "$out"
expect_has "says how to stop the rest" "harden-suites.sh stop" "$out"
expect_has "the unfinished suite remains owed whole" "engine-touched" "$(cat "$REPO/.lucidos/harden-retry")"
expect_eq "the full-round baseline survives unfinished work" "$(cat "$REPO/.lucidos/harden-suites/start-sha")" \
    "$(cat "$REPO/.lucidos/harden-retry-base" 2>/dev/null)"
hs stop > /dev/null
wait "$BG" 2> /dev/null
commit_file crates/lucidos-app/src/interrupted.test.ts "test('fixed', () => {});"
rm -f "$STUB_DIR/ts.rc" "$STUB_DIR/engine-touched.ran"
hs start > /dev/null 2>&1 &
BG=$!
await_file "$STUB_DIR/engine-touched.ran"
await_file "$REPO/.lucidos/harden-suites/ts.exit"
out="$(hs verdict)"
expect_eq "passing ts with engine-touched still running cannot certify" 3 "$?"
expect_has "ts has completed in the retry" "ts PASS" "$out"
if [ -f "$REPO/.lucidos/harden-suites/engine-touched.retry" ]; then
    fail "unfinished engine-touched must rerun whole"
else
    pass "unfinished engine-touched must rerun whole"
fi
hs stop > /dev/null
wait "$BG" 2> /dev/null
hs verdict > /dev/null
expect_eq "the stopped retry still owes engine-touched" 2 "$?"
rm -f "$STUB_DIR/engine-touched.sleep"
echo 1 > "$STUB_DIR/engine-touched.rc"
hs start > /dev/null 2>&1
out="$(hs wait --budget 20)"
expect_eq "passing ts cannot discharge the interrupted engine-touched" 1 "$?"
expect_has "the engine-touched actually reran" "engine-touched FAIL" "$out"
expect_eq "only the unfinished engine-touched is still owed" "engine-touched" "$(cat "$REPO/.lucidos/harden-retry")"
rm -f "$STUB_DIR/engine-touched.rc"
hs start > /dev/null 2>&1
hs wait --budget 20 > /dev/null
expect_eq "finishing all obligations certifies the test-only fix" 0 "$?"
expect_eq "completed lint is retained across repeated retries" 1 "$(wc -l < "$STUB_DIR/lint-static.ran" | tr -d ' ')"

rm -f "$STUB_DIR/coverage.answer"

echo "missing coverage without a failed suite remains owed"
reset_stub
hs start > /dev/null 2>&1
rm "$REPO/.lucidos/harden-suites/engine.exit"
hs verdict > /dev/null
expect_eq "missing exit requires a rerun" 2 "$?"
expect_eq "missing exit is recorded as a whole-suite obligation" engine "$(cat "$REPO/.lucidos/harden-retry" 2>/dev/null)"
hs start > /dev/null 2>&1
hs wait --budget 20 > /dev/null
expect_eq "the missing suite can complete the original round" 0 "$?"
expect_eq "missing-only recovery retains completed lint" 1 "$(wc -l < "$STUB_DIR/lint-static.ran" | tr -d ' ')"

echo "a confinement run that did not happen reads FAIL"
reset_stub
echo 75 > "$STUB_DIR/confinement.rc"
commit_file crates/lucidos-runtime/src/runtime/python.rs "fn python() {}"
hs start > "$TMP/out" 2>&1
expect_has "selects the confinement suite" "confinement" "$(grep 'Suites (normal)' "$TMP/out")"
out="$(hs wait --budget 20)"
expect_eq "the not-run exit: FAIL" 1 "$?"
expect_has "names confinement" "confinement FAIL" "$out"
# The later rounds expect the branch without that commit.
git -C "$REPO" reset -q --hard HEAD~1

echo "a failed round reruns what failed first, then the full set"
reset_stub
printf '%s\n' "     Running unittests src/lib.rs (target/debug/deps/lucidos_engine-0a1b2c3d4e5f6789)" \
    "test engine::a::tests::x ... FAILED" "" "failures:" "    engine::a::tests::x" "" \
    "test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out" > "$STUB_DIR/engine.say"
echo 101 > "$STUB_DIR/engine.rc"
echo 1 > "$STUB_DIR/ts.rc"
hs start > /dev/null 2>&1
hs wait --budget 20 > /dev/null
expect_eq "the first round fails" 1 "$?"
expect_eq "the record names the engine test, and ts whole" "engine engine::a::tests::x
ts" "$(cat "$REPO/.lucidos/harden-retry")"
timings="$(hs timings)"
expect_has "timings say the round" '"round": "full", "mode": "normal"' "$timings"
expect_has "timings carry each suite's exit" '"exit": 101}' "$timings"
if printf '%s' "$timings" | python3 -c 'import json, sys; json.load(sys.stdin)' 2>/dev/null; then
    pass "timings are JSON"
else
    fail "timings are JSON: $timings"
fi
timing_check="$(printf '%s' "$timings" | python3 -c '
import json, sys
t = json.load(sys.stdin)
ts, step = t["suites"]["ts"], t["codegen_step"]
print("ts queued" if ts["queued"] <= ts["start"] else "ts queued after start")
print("step ran" if step["queued"] <= step["start"] <= step["end"] and step["exit"] == 0 else "step %s" % step)
print("ts after step" if ts["start"] >= step["end"] else "ts before step")
' 2>&1)"
expect_eq "timings carry queued, and the codegen step the readers waited for" "ts queued
step ran
ts after step" "$timing_check"
rm -f "$STUB_DIR/engine.rc" "$STUB_DIR/ts.ran" "$STUB_DIR/engine.ran"
echo "running 1 test" > "$STUB_DIR/engine.say"
hs start > "$TMP/out" 2>&1
expect_has "the next start is a retry" "Suites (normal, a retry of what failed): engine ts" "$(cat "$TMP/out")"
expect_eq "the retry keeps the engine test's name" "engine::a::tests::x" "$(cat "$REPO/.lucidos/harden-suites/engine.retry")"
out="$(hs wait --budget 20)"
expect_eq "ts still fails, so the retry fails" 1 "$?"
expect_eq "the record keeps only what still fails" "ts" "$(cat "$REPO/.lucidos/harden-retry")"
expect_has "timings say it was a retry" '"round": "retry"' "$(hs timings)"
rm -f "$STUB_DIR/ts.rc"
hs start > "$TMP/out" 2>&1
expect_has "the retry runs only ts" "Suites (normal, a retry of what failed): ts" "$(cat "$TMP/out")"
out="$(hs wait --budget 20)"
expect_eq "no-commit retry completes the harden" 0 "$?"
expect_has "records the no-commit classification" "no commits (test-only)" "$out"
if [ -f "$REPO/.lucidos/harden-retry" ]; then fail "a passing retry clears the record"; else pass "a passing retry clears the record"; fi
for kind in test source; do
    reset_stub
    echo 1 > "$STUB_DIR/ts.rc"
    hs start > /dev/null 2>&1
    baseline="$(cat "$REPO/.lucidos/harden-suites/start-sha")"
    hs wait --budget 20 > /dev/null
    expect_eq "$kind initial failure" 1 "$?"
    if [ "$kind" = test ]; then
        commit_file crates/lucidos-app/src/example.test.ts "test('example', () => {});"
        expected=0
    else
        commit_file crates/lucidos-engine/src/retry_source.rs "fn changed() {}"
        expected=2
    fi
    rm -f "$STUB_DIR/ts.rc"
    hs start > /dev/null 2>&1
    out="$(hs wait --budget 20)"
    expect_eq "$kind commit retry verdict" "$expected" "$?"
    expect_has "$kind verdict records baseline range" "retry range: $baseline.." "$out"
done

hs start > "$TMP/out" 2>&1
expect_has "then the full set runs" "Suites (normal): lint-static lint-rust engine ts" "$(cat "$TMP/out")"
hs wait --budget 20 > /dev/null
expect_eq "and passes" 0 "$?"
rm -f "$STUB_DIR/engine.say"
echo engine > "$REPO/.lucidos/harden-retry"
hs start > "$TMP/out" 2>&1
expect_has "a retry of engine alone" "a retry of what failed): engine" "$(cat "$TMP/out")"
expect_has "no reader, so no codegen step in the timings" '"codegen_step": null' "$(hs timings)"
hs wait --budget 20 > /dev/null

echo "an early run of a retry round has no driver step"
reset_stub
echo "engine engine::a::tests::x" > "$REPO/.lucidos/harden-retry"
echo "running 1 test" > "$STUB_DIR/engine.say"
hs start --early > /dev/null 2>&1
out="$(hs wait --budget 20)"
expect_eq "the early retry passes to a rerun" 2 "$?"
if [ -f "$STUB_DIR/driver.ran" ]; then fail "a retry round ran the driver"; else pass "a retry round runs no driver"; fi

echo "a retried driver run runs alone after engine retry finishes"
reset_stub
printf '%s\n' "engine engine::a::tests::x" "driver codex::driver_tests::y" > "$REPO/.lucidos/harden-retry"
echo "running 1 test" > "$STUB_DIR/engine.say"
hs start > "$TMP/out" 2>&1
expect_has "the retry names the driver" "a retry of what failed): engine driver" "$(cat "$TMP/out")"
if [ -f "$STUB_DIR/driver.ran" ]; then fail "start held the driver back"; else pass "start held the driver back"; fi
out="$(hs wait --budget 20)"
expect_eq "the retry passes to a rerun" 2 "$?"
expect_eq "the retried driver ran once" "ran" "$(cat "$STUB_DIR/driver.ran")"
rm -f "$STUB_DIR/engine.say"

echo "a retried driver run alone still starts"
reset_stub
echo "driver codex::driver_tests::y" > "$REPO/.lucidos/harden-retry"
hs start > /dev/null 2>&1
out="$(hs wait --budget 20)"
expect_eq "a driver-only retry passes to a rerun" 2 "$?"
expect_eq "the driver ran once" "ran" "$(cat "$STUB_DIR/driver.ran")"

echo "a retried engine run that matched no test"
reset_stub
echo "engine engine::gone::tests::x" > "$REPO/.lucidos/harden-retry"
hs start > /dev/null 2>&1
out="$(hs wait --budget 20)"
expect_eq "zero retried tests: FAIL" 1 "$?"
expect_has "says so" "engine FAIL ran no tests" "$out"

echo "a driver run with no tests"
reset_stub
touch "$STUB_DIR/driver.notests"
hs start --include-suite driver > /dev/null 2>&1
out="$(hs wait --budget 20)"
expect_eq "no driver tests: FAIL" 1 "$?"
expect_has "says so" "driver FAIL ran no tests" "$out"

echo "the driver runs in the background and wait joins it"
reset_stub
touch "$STUB_DIR/driver.hold"
hs start --include-suite driver > /dev/null 2>&1
out="$(hs wait --budget 1)"
expect_eq "a driver run past the budget: still running" 3 "$?"
expect_has "says the driver is what it waits on" "Codex driver tests are still running" "$out"
# It runs in the background, so give it a moment to write its first line.
for _ in $(seq 1 300); do [ -s "$STUB_DIR/driver.ran" ] && break; sleep 0.1; done
if [ -s "$STUB_DIR/driver.ran" ]; then pass "the driver started"; else fail "the driver started"; fi
out="$(hs verdict)"
expect_eq "a running driver is never a verdict" 3 "$?"
expect_has "says so" "driver RUNNING" "$out"
hs start > /dev/null 2>&1
expect_eq "a running driver refuses a new start" 1 "$?"
rm -f "$STUB_DIR/driver.hold"
out="$(hs wait --budget 30)"
expect_eq "the next wait joins the driver" 0 "$?"
expect_has "driver passes" "driver PASS" "$out"
expect_eq "the driver ran once" "ran" "$(cat "$STUB_DIR/driver.ran")"
reset_stub
touch "$STUB_DIR/driver.hold"
hs start --include-suite driver > /dev/null 2>&1
hs wait --budget 1 > /dev/null
hs stop > /dev/null
out="$(hs verdict)"
expect_eq "a stopped driver: RERUN" 2 "$?"
expect_has "says stopped" "driver VOID stopped" "$out"
rm -f "$REPO/.lucidos/harden-included-suites"

echo "the default wait budget"
# A pin, since a shell value has no import: the budget must return inside the
# Claude Code cache lifetime of 5 minutes, with margin for the next request.
if [ "$HS_WAIT_BUDGET" -le 230 ]; then pass "the default budget fits a cache window"; else fail "budget $HS_WAIT_BUDGET over 230 s"; fi
expect_has "the usage names the default" "default $HS_WAIT_BUDGET)" "$(bash "$CLI" --help)"

echo "a normal run has no driver step"
reset_stub
hs start > /dev/null 2>&1
out="$(hs wait --budget 20)"
expect_eq "normal run: PASS" 0 "$?"
case "$out" in
    *driver*) fail "no driver line in a normal run" ;;
    *) pass "no driver line in a normal run" ;;
esac

echo "a fast-tier run (an integrated sub-thread)"
reset_stub
HARDEN_TIER=fast hs start > "$TMP/out" 2>&1
expect_has "says the tier and runs the lint in place of the engine suite" \
    "Suites (normal, fast tier): lint-static lint-rust ts" "$(cat "$TMP/out")"
out="$(HARDEN_TIER=fast hs wait --budget 20)"
expect_eq "fast run: PASS" 0 "$?"
expect_has "the lint passes" "lint-rust PASS" "$out"
case "$out" in
    *driver* | *"engine "*) fail "a fast run runs no engine suite" ;;
    *) pass "a fast run runs no engine suite" ;;
esac
echo full > "$STUB_DIR/lucidos.answer"
HARDEN_TIER=fast hs wait --budget 20 > "$TMP/out"
expect_eq "a full marker cannot reuse a fast PASS at the same HEAD" 2 "$?"
expect_has "the changed tier requires a rerun" 'RERUN' "$(cat "$TMP/out")"
echo fast > "$STUB_DIR/lucidos.answer"
echo 1 > "$STUB_DIR/ts.rc"
hs start > /dev/null 2>&1
hs wait --budget 20 > /dev/null
expect_eq "a fast failure records a retry" 1 "$?"
rm "$STUB_DIR/ts.rc"
echo full > "$STUB_DIR/lucidos.answer"
hs start > /dev/null 2>&1
hs wait --budget 20 > "$TMP/out"
expect_eq "a passing retry cannot promote the fast baseline to full" 2 "$?"

echo "the engine's tier wins over HARDEN_TIER"
reset_stub
echo full > "$STUB_DIR/lucidos.answer"
HARDEN_TIER=fast hs start > "$TMP/out" 2>&1
expect_has "a full branch keeps its suites whatever HARDEN_TIER says" \
    "Suites (normal): lint-static lint-rust engine ts" "$(cat "$TMP/out")"
hs wait --budget 20 > /dev/null
rm -f "$STUB_DIR/lucidos.answer"
expect_eq "engine fast" fast "$(hs_resolve_tier fast full)"
expect_eq "engine full beats HARDEN_TIER=fast" full "$(hs_resolve_tier full fast)"
expect_eq "an unknown answer is full" full "$(hs_resolve_tier maybe fast)"
expect_eq "no answer takes HARDEN_TIER" fast "$(hs_resolve_tier "" fast)"
expect_eq "no answer and no HARDEN_TIER is full" full "$(hs_resolve_tier "" "")"

echo "start refusals and stop"
reset_stub
echo "dirty" >> "$REPO/crates/lucidos-engine/src/a.rs"
hs start > /dev/null 2>&1
expect_eq "dirty tree refused" 1 "$?"
git -C "$REPO" checkout -q -- crates/lucidos-engine/src/a.rs
echo 30 > "$STUB_DIR/engine.sleep"
touch "$STUB_DIR/engine.child"
hs start > /dev/null 2>&1 &
BG=$!
await_engine_child
hs start > /dev/null 2>&1
expect_eq "second start refused" 1 "$?"
child="$(cat "$STUB_DIR/engine.childpid")"
hs stop > /dev/null
wait $BG 2> /dev/null
if kill -0 "$child" 2> /dev/null; then fail "stop reached the grandchild"; kill "$child"; else pass "stop reached the grandchild"; fi
if kill -0 "$BG" 2> /dev/null; then fail "stop ended the runner"; else pass "stop ended the runner"; fi
out="$(hs verdict)"
expect_eq "stopped run: RERUN" 2 "$?"
expect_has "says stopped" "engine VOID stopped" "$out"
hs start > /dev/null 2>&1 &
BG=$!
sleep 0.5
hs stop > /dev/null
wait $BG 2> /dev/null

echo "the dep-info check"
reset_stub
mkdir -p "$REPO/target/debug/deps"
# rustc's own form for an include_str! input: workspace-relative, with `..`.
echo "$ROOT/target/debug/x: crates/lucidos-engine/src/../../../docs/adr/0001-x.md" \
    > "$REPO/target/debug/deps/x.d"
hs start > /dev/null 2>&1
commit_file docs/adr/0001-x.md adr
out="$(hs wait --budget 20)"
expect_eq "allowlisted compile input: RERUN" 2 "$?"
expect_has "names it" "VOID docs/adr/0001-x.md" "$out"
printf '# env-dep:X=y\n%s\n' "$ROOT/target/debug/x: $ROOT/docs/adr/0002-y.md" > "$REPO/target/debug/deps/x.d"
expect_eq "a missing compile-inputs file voids a safe path" "docs/adr/x.md" \
    "$(echo docs/adr/x.md | hs_unsafe_paths "$TMP/no-such-file" 0)"
expect_eq "an absolute dep-info input normalises, comment lines drop" "docs/adr/0002-y.md target/debug/x" \
    "$(hs_compile_inputs "$ROOT" | tr '\n' ' ' | sed 's/ $//')"
rm -rf "$REPO/target"

echo "the read check"
reset_stub
READ_SRC='let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/plans/x.md");'
commit_file crates/lucidos-engine/src/reads.rs "$READ_SRC"
out="$(hs start 2>&1)"
expect_has "start says the allowlist is off" "allowlist disabled" "$out"
commit_file docs/plans/q.md plan
out="$(hs wait --budget 20)"
expect_eq "allowlist off: RERUN on a plan edit" 2 "$?"
expect_has "the VOID names what turned the allowlist off" \
    "VOID docs/plans/q.md changed since the start commit (the safe-path allowlist is off: crates/lucidos-engine/src/reads.rs may read a safe path)" "$out"
git -C "$REPO" rm -q crates/lucidos-engine/src/reads.rs && git -C "$REPO" commit -qm rm

read_hits() { hs_read_check "$ROOT" | tr '\n' ' ' | sed 's/ $//'; }
commit_file crates/x/src/a.rs '// docs/plans/x.md read via CARGO_MANIFEST_DIR'
expect_eq "comment lines never count" "" "$(read_hits)"
commit_file crates/x/src/b.rs 'let msg = "see docs/plans/x.md";'
expect_eq "a plain mention without an anchor is not a read" "" "$(read_hits)"
commit_file crates/x/src/c.rs 'fs::read_to_string("../../docs/adr/1.md")'
expect_eq "a relative path is a read" "crates/x/src/c.rs 1" "$(read_hits)"
git -C "$REPO" rm -q crates/x/src/c.rs && git -C "$REPO" commit -qm rm
PINNED=crates/lucidos-engine-boot/src/engine/frontend_refresh.rs
commit_file "$PINNED" "$(printf 'include_str!("x");\n"see docs/plans/y.md"')"
expect_eq "a pinned file at its count passes" "" "$(read_hits)"
commit_file "$PINNED" "$(printf 'include_str!("x");\n"see docs/plans/y.md"\n"and docs/adr/z.md"')"
expect_eq "a pinned file over its count trips" "$PINNED 2" "$(read_hits)"

echo "a docs-only diff selects freshness"
reset_stub
git -C "$REPO" checkout -q -b docs-only main
commit_file docs/readme-extra.md words
rm -f "$STUB_DIR/precheck.args"
HS_PRECHECK_CMD="$STUB_DIR/precheck.sh" hs precheck > "$TMP/out" 2>&1
expect_eq "precheck skips non-Rust diff" 0 "$?"
if [ -f "$STUB_DIR/precheck.args" ]; then fail "precheck ran on docs-only diff"; else pass "precheck skipped docs-only diff"; fi
out="$(hs start 2>&1)"
expect_has "docs still select freshness" "knowhow-generated" "$out"
hs verdict > /dev/null
expect_eq "docs freshness: PASS" 0 "$?"
commit_file crates/lucidos-engine/src/fix.rs "fn fix() {}"
out="$(hs verdict)"
expect_eq "a fix that widens the selection: RERUN" 2 "$?"
expect_has "names the new selection" "selection VOID the diff now selects: lint-static lint-rust engine" "$out"

echo "an edit to a compiled-in file selects Rust with no build"
reset_stub
git -C "$REPO" checkout -q main
mkdir -p "$REPO/crates/lucidos-engine/src/engine"
commit_file crates/lucidos-engine/Cargo.toml ""
commit_file crates/lucidos-engine/src/engine/changelog.rs 'const C: &str = include_str!("../../../../CHANGELOG.md");'
commit_file CHANGELOG.md "v1"
git -C "$REPO" checkout -q -b changelog-only
commit_file CHANGELOG.md "v2"
out="$(hs start --early 2>&1)"
expect_has "the changelog edit selects engine" "Suites (early): lint-static lint-rust engine" "$out"
hs stop > /dev/null

echo "touched browser specs, through the CLI"
# A second repo, so the runs above keep their state. It carries an app with one
# spec, and a branch that renames a label the spec names.
REPO2="$TMP/repo2"
git init -q -b main "$REPO2"
git -C "$REPO2" config user.email "t@t"
git -C "$REPO2" config user.name "t"
printf '.lucidos/\n' > "$REPO2/.gitignore"
mkdir -p "$REPO2/crates/lucidos-app/src" "$REPO2/crates/lucidos-app/e2e" "$REPO2/crates/lucidos-engine/src"
echo 'export const label = "Open board";' > "$REPO2/crates/lucidos-app/src/a.ts"
echo 'test("t", async ({ page }) => { await page.getByText("Open board").click(); });' > "$REPO2/crates/lucidos-app/e2e/board.spec.ts"
echo "fn a() {}" > "$REPO2/crates/lucidos-engine/src/a.rs"
git -C "$REPO2" add -A && git -C "$REPO2" commit -qm base
git -C "$REPO2" checkout -q -b feature
# Browser fixtures have no generation step. Model the fingerprint and make
# a render attempt observable without ever invoking the real generator.
cat > "$STUB_DIR/browser-codegen.sh" <<'CODEGEN'
#!/bin/sh
if [ "${1:-}" = --fingerprint ]; then
    printf '%s\n' "${HS_BROWSER_CODEGEN_FP:-fixture-fingerprint}"
    exit 0
fi
touch "$(dirname "$0")/browser-codegen.ran"
exit 1
CODEGEN
chmod +x "$STUB_DIR/browser-codegen.sh"
hs2() { (cd "$REPO2" && HS_CODEGEN="$STUB_DIR/browser-codegen.sh" bash "$CLI" "$@"); }
echo "fn a() { 1; }" > "$REPO2/crates/lucidos-engine/src/a.rs"
git -C "$REPO2" commit -qam backend
reset_stub
hs2 start > "$TMP/out" 2>&1
expect_has "a backend-only branch selects no e2e" "Suites (normal): lint-static lint-rust engine" "$(cat "$TMP/out")"
if grep -q e2e-touched "$TMP/out"; then fail "a backend-only branch selected e2e"; else pass "a backend-only branch selected no e2e"; fi
echo 'export const label = "Open canvas";' > "$REPO2/crates/lucidos-app/src/a.ts"
git -C "$REPO2" commit -qam rename
reset_stub
echo 1 > "$STUB_DIR/e2e-touched.rc"
hs2 start > "$TMP/out" 2>&1
expect_has "the rename selects the spec's suite" "e2e-touched" "$(cat "$TMP/out")"
expect_eq "the spec is recorded" "board.spec.ts" "$(cat "$REPO2/.lucidos/harden-suites/touched-specs")"
out="$(hs2 wait --budget 20)"
expect_eq "a failing touched spec fails the verdict" 1 "$?"
expect_has "the row names the failure" "e2e-touched FAIL" "$out"
expect_has "the suite log says there is no coverage map yet" "coverage map: none yet" \
    "$(cat "$REPO2/.lucidos/harden-suites/e2e-touched.log")"
reset_stub
hs2 start > /dev/null 2>&1
out="$(hs2 wait --budget 20)"
expect_eq "a passing touched spec passes" 0 "$?"
expect_has "the row passes" "e2e-touched PASS" "$out"
out="$(HS_BROWSER_CODEGEN_FP=changed hs2 verdict)"
expect_eq "changed codegen inputs require a new startup" 2 "$?"
expect_has "the verdict asks for startup checks" "reselect generated outputs under the startup checks" "$out"
if [ -f "$STUB_DIR/browser-codegen.ran" ]; then fail "the verdict invoked codegen"; else pass "the verdict invoked no codegen"; fi
reset_stub
echo "$E2E_LOCK_BUSY_EXIT" > "$STUB_DIR/e2e-touched.rc"
hs2 start > /dev/null 2>&1
out="$(hs2 wait --budget 20)"
expect_eq "a busy e2e lock passes the verdict (ADR 0541)" 0 "$?"
expect_has "the row says it skipped, and why" "e2e-touched SKIP every e2e slot was busy" "$out"
review="$REPO2/.lucidos/harden-review-head"
git -C "$REPO2" rev-parse HEAD > "$review"
cat > "$STUB_DIR/review-coverage.sh" <<'COVERAGE'
#!/bin/sh
cat "$(dirname "$0")/review.json"
COVERAGE
cat > "$STUB_DIR/emit.sh" <<'EMIT'
#!/bin/sh
[ "$1 $2 $3 $4" = 'events emit HardeningPassed --payload' ] || exit 1
printf '%s\n' "$5" >> "$(dirname "$0")/factory-evidence.log"
printf '%s\n' '{"success":true,"event_id":"00000000-0000-4000-8000-000000000001"}'
EMIT
cat > "$STUB_DIR/factory-evidence.sh" <<'EVIDENCE'
#!/bin/sh
if [ -n "${MOVE_HEAD:-}" ]; then
    git commit -qm 'moved during certification' --allow-empty || exit 1
fi
export HS_LUCIDOS_CMD="$(dirname "$0")/emit.sh"
export LUCIDOS_AGENT_ORIGIN_TOKEN=fixture LUCIDOS_THREAD_ID=fixture
exec python3 "$EVIDENCE_SCRIPT" "$@"
EVIDENCE
chmod +x "$STUB_DIR/factory-evidence.sh" "$STUB_DIR/emit.sh" "$STUB_DIR/review-coverage.sh"
review_event=00000000-0000-4000-8000-000000000002
review_answer() {
    local sha covered=null links='[]'
    sha=$(git -C "$REPO2" rev-parse "${2:-HEAD}")
    if [ "$1" = covered ]; then
        covered="\"$sha\""
        links="[{\"rule\":\"verdict\",\"sha\":\"$sha\",\"event_id\":\"$review_event\"}]"
    fi
    printf '{"state":"%s","head_sha":"%s","covered_head":%s,"reason":"fixture","links":%s}\n' \
        "$1" "$sha" "$covered" "$links" > "$STUB_DIR/review.json"
}
certify2() {
    HS_COVERAGE_CMD="${1:-$STUB_DIR/review-coverage.sh}" EVIDENCE_SCRIPT="$SCRIPT_DIR/factory_evidence.py" \
        HS_FACTORY_EVIDENCE_CMD="$STUB_DIR/factory-evidence.sh" hs2 certify
}
review_answer covered
certify2 > /dev/null 2>&1
expect_eq "a skipped suite cannot emit a certificate" 1 "$?"
expect_eq "the skipped run emits nothing" '' "$(cat "$STUB_DIR/factory-evidence.log" 2>/dev/null)"
reset_stub
rm -rf "$REPO2/.lucidos/harden-carried" "$REPO2/.lucidos/harden-carried.untracked"
hs2 start > /dev/null 2>&1
hs2 wait --budget 20 > /dev/null
review_answer uncovered
certify2 > /dev/null 2>&1
expect_eq "S1 local review head cannot certify uncovered work" 1 "$?"
review_answer unknown
out=$(certify2 2>&1)
expect_eq "S4 unknown coverage refuses" 1 "$?"
expect_has "S4 explains unknown coverage" 'coverage' "$out"
out=$(certify2 "$STUB_DIR/missing-command" 2>&1)
expect_eq "S4 missing coverage command refuses" 1 "$?"
expect_has "S4 explains missing coverage" 'coverage' "$out"
expect_eq "refusals emitted nothing" '' "$(cat "$STUB_DIR/factory-evidence.log" 2>/dev/null)"
review_answer covered
certify2 > /dev/null 2>&1
expect_eq "T1c exact review after passing suites emits without a rerun" 0 "$?"
python3 - "$STUB_DIR/factory-evidence.log" "$(cat "$review")" "$review_event" <<'PY'
import json, sys
with open(sys.argv[1]) as stream:
    event = json.loads(stream.readlines()[-1])
assert event['branch_name'] == 'feature' and event['tier'] == 'full'
assert event['commit_sha'] == event['reviewed_head'] == sys.argv[2]
assert event['suites'] and set(event['suites'].values()) == {'pass'}
assert event.get('review_event_ids') == [sys.argv[3]], event.get('review_event_ids')
PY
expect_eq "S2 certificate binds branch, head, tier, suites and review_event_ids" 0 "$?"
MOVE_HEAD=1 certify2 > /dev/null 2>&1
expect_eq "S3 a commit before emit invalidates coverage" 1 "$?"
expect_eq "S3 the fixture moved HEAD" "$(cat "$review")" "$(git -C "$REPO2" rev-parse HEAD^)"
git -C "$REPO2" update-ref HEAD "$(cat "$review")" "$(git -C "$REPO2" rev-parse HEAD)"
git -C "$REPO2" rev-parse HEAD^ > "$review"
review_answer covered HEAD^
certify2 > /dev/null 2>&1
expect_eq "a stale review cannot emit a certificate" 1 "$?"
review_answer covered
reset_stub
echo "$E2E_LOCK_BUSY_EXIT" > "$STUB_DIR/engine.rc"
hs2 start > /dev/null 2>&1
out="$(hs2 wait --budget 20)"
expect_eq "the busy exit from a non-e2e suite still fails" 1 "$?"
expect_has "and reads FAIL" "engine FAIL" "$out"
git -C "$REPO2" rev-parse HEAD > "$review"
certify2 > /dev/null 2>&1
expect_eq "a failed suite cannot emit a certificate" 1 "$?"
expect_eq "only the verified pass emitted" 1 "$(wc -l < "$STUB_DIR/factory-evidence.log" | tr -d ' ')"
reset_stub
echo 'export const label = "Open canvas now";' > "$REPO2/crates/lucidos-app/src/a.ts"
git -C "$REPO2" commit -qam again
hs2 verdict > /dev/null
expect_eq "a later frontend edit voids it" 2 "$?"

echo "a slow touched-spec selection"
# The selector stub waits for release or select.sleep, then prints select.out.
# select.fail simulates a failed selection.
cat > "$STUB_DIR/select.sh" << 'EOF4'
#!/bin/bash
d=$(dirname "$0")
deadline=$((SECONDS + 120))
while [ -f "$d/select.hold" ]; do
    if [ "$SECONDS" -ge "$deadline" ]; then
        echo 'selector fixture was not released' >&2
        exit 1
    fi
    sleep 0.1
done
[ -f "$d/select.sleep" ] && sleep "$(cat "$d/select.sleep")"
[ -f "$d/select.fail" ] && exit 1
cat "$d/select.out" 2> /dev/null
exit 0
EOF4
chmod +x "$STUB_DIR/select.sh"
export HS_TOUCHED_SPECS_CMD="$STUB_DIR/select.sh"
STATE2="$REPO2/.lucidos/harden-suites"
reset_stub
echo board.spec.ts > "$STUB_DIR/select.out"
touch "$STUB_DIR/select.hold"
hs2 start --include-suite gateway --include-suite e2e-touched > "$TMP/out" 2>&1 &
BG=$!
for _ in $(seq 1 300); do [ -f "$STUB_DIR/engine.ran" ] && break; sleep 0.1; done
if [ -f "$STUB_DIR/engine.ran" ]; then pass "a cargo suite starts while the selection runs"; else fail "a cargo suite starts while the selection runs"; fi
if [ -f "$STUB_DIR/e2e-touched.ran" ]; then fail "e2e-touched waits for the selection"; else pass "e2e-touched waits for the selection"; fi
if [ -f "$STATE2/suites" ]; then fail "the suites file waits for the selection"; else pass "the suites file waits for the selection"; fi
out="$(hs2 verdict)"
expect_eq "a run still selecting is never a verdict" 3 "$?"
expect_has "says it is setting up" "the run is still setting up" "$out"
rm "$STUB_DIR/select.hold"
wait $BG
expect_has "the full selection is announced" "Suites (normal): lint-static lint-rust engine ts first-paint e2e-touched" "$(cat "$TMP/out")"
if [ -f "$STUB_DIR/e2e-touched.ran" ]; then pass "e2e-touched starts once the specs are selected"; else fail "e2e-touched starts once the specs are selected"; fi
expect_eq "the specs are recorded" "board.spec.ts" "$(cat "$STATE2/touched-specs")"
expect_eq "each suite ran once" "ran" "$(cat "$STUB_DIR/engine.ran")"
expect_eq "the included Cargo suite ran once across both selection passes" ran "$(cat "$STUB_DIR/gateway.ran")"
expect_eq "slow spec selection never starts another Cargo lane" "" "$(lane_overlaps "$STUB_DIR/events")"
out="$(hs2 wait --budget 20)"
expect_eq "the verdict passes" 0 "$?"
expect_has "e2e-touched passes" "e2e-touched PASS" "$out"

echo "browser retries use the current selection"
reset_stub
echo board.spec.ts > "$STUB_DIR/select.out"
touch "$REPO2/crates/lucidos-app/e2e/obsolete-all.spec.ts"
echo 'e2e-touched-webkit obsolete-all.spec.ts' > "$REPO2/.lucidos/harden-retry"
hs2 start > "$TMP/out" 2>&1
expect_has "an obsolete browser retry starts the full current set" "Suites (normal): lint-static lint-rust engine ts first-paint e2e-touched" "$(cat "$TMP/out")"
expect_lacks "an obsolete retry is not a retry round" "a retry of what failed" "$(cat "$TMP/out")"
hs2 wait --budget 20 > /dev/null
expect_eq "only the complete current run can pass" 0 "$?"
rm "$REPO2/crates/lucidos-app/e2e/obsolete-all.spec.ts"
reset_stub
echo board.spec.ts > "$STUB_DIR/select.out"
echo 'e2e-touched board.spec.ts' > "$REPO2/.lucidos/harden-retry"
hs2 start > "$TMP/out" 2>&1
expect_has "a selected browser failure still retries first" "a retry of what failed): e2e-touched" "$(cat "$TMP/out")"
hs2 wait --budget 20 > /dev/null
expect_eq "a passing browser retry still owes the full set" 2 "$?"
reset_stub
echo 'e2e-touched board.spec.ts' > "$REPO2/.lucidos/harden-retry"
touch "$STUB_DIR/select.fail"
previous_suites="$(cat "$STATE2/suites")"
hs2 start > "$TMP/out" 2>&1
expect_eq "a retry selector error fails start" 1 "$?"
expect_eq "a selector error preserves the retry record" 'e2e-touched board.spec.ts' "$(cat "$REPO2/.lucidos/harden-retry")"
expect_eq "a retry selector error preserves previous suite evidence" "$previous_suites" "$(cat "$STATE2/suites")"
hs2 verdict > /dev/null
expect_eq "a retry selector error cannot expose the previous verdict" 1 "$?"

echo "new include requirements survive failed startup"
reset_stub
echo gateway > "$REPO2/.lucidos/harden-retry"
touch "$STUB_DIR/select.fail"
hs2 start --include-suite cli > "$TMP/out" 2>&1
expect_eq "selection failure refuses the new full round" 1 "$?"
rm -f "$STUB_DIR/select.fail"
hs2 start > "$TMP/out" 2>&1
expect_lacks "failed startup cannot restore the old retry subset" 'a retry of what failed' "$(cat "$TMP/out")"
expect_has "the new suite remains required after failed startup" cli "$(cat "$STATE2/suites")"
hs2 wait --budget 20 > /dev/null
expect_eq "the full round after failed startup passes" 0 "$?"

echo "a provisional suite list cannot support a retry-only pass"
reset_stub
mkdir -p "$REPO2/scripts"
echo '#!/bin/bash' > "$REPO2/scripts/fixture.sh"
git -C "$REPO2" add scripts/fixture.sh && git -C "$REPO2" commit -qm 'add a script to select static lint'
echo board.spec.ts > "$STUB_DIR/select.out"
echo 1 > "$STUB_DIR/lint-static.rc"
hs2 start --include-suite e2e-touched > "$TMP/out" 2>&1
expect_eq "the independent failure stops the full round" 1 "$?"
expect_lacks "the provisional suite list omits the browser requirement" e2e-touched "$(cat "$STATE2/suites")"
hs2 wait --budget 20 > /dev/null
expect_eq "the provisional round reports failure" 1 "$?"
expect_has "the unfinished frontend suite is owed" ts "$(cat "$REPO2/.lucidos/harden-retry")"
rm -f "$STUB_DIR/lint-static.rc"
hs2 start --include-suite ts > "$TMP/out" 2>&1
expect_has "the added frontend include still retries the recorded obligations" 'a retry of what failed' "$(cat "$TMP/out")"
out="$(hs2 wait --budget 20)"
expect_eq "the passing retry still needs a full round" 2 "$?"
expect_has "the retry lacks a complete baseline" 'unverifiable baseline' "$out"
hs2 start > "$TMP/out" 2>&1
expect_eq "the next start selects the originally requested spec" board.spec.ts "$(cat "$STATE2/e2e-touched.specs" 2>/dev/null)"
out="$(hs2 wait --budget 20)"
expect_eq "the full round passes" 0 "$?"
expect_has "the full verdict includes browser coverage" 'e2e-touched PASS' "$out"
git -C "$REPO2" reset -q --hard HEAD~1

echo "new browser requirements are not owed just because they are now selected"
reset_stub
browser_base="$(git -C "$REPO2" rev-parse HEAD)"
echo 1 > "$STUB_DIR/ts.rc"
hs2 start > /dev/null 2>&1
hs2 wait --budget 20 > /dev/null
expect_eq "the original round owes ts only" ts "$(cat "$REPO2/.lucidos/harden-retry")"
expect_lacks "the original round never selected e2e" e2e-touched "$(cat "$STATE2/suites")"
rm -f "$STUB_DIR/ts.rc"
echo 'test("new spec", () => {});' > "$REPO2/crates/lucidos-app/e2e/added.spec.ts"
git -C "$REPO2" add . && git -C "$REPO2" commit -qm 'add standalone spec'
echo added.spec.ts > "$STUB_DIR/select.out"
hs2 start --include-suite e2e-touched > "$TMP/out" 2>&1
expect_has "a currently selected but unowed suite is new" 'New requirement: e2e-touched.' "$(cat "$TMP/out")"
expect_lacks "the unowed suite forces full coverage" 'a retry of what failed' "$(cat "$TMP/out")"
expect_eq "the full round runs the newly selected spec" added.spec.ts "$(cat "$STATE2/e2e-touched.specs" 2>/dev/null)"
hs2 wait --budget 20 > /dev/null
expect_eq "coverage includes the added spec" 0 "$?"
git -C "$REPO2" reset -q --hard "$browser_base"

echo "a browser include is new if any recorded spec is gone"
for drop in whole partial; do
    reset_stub
    echo board.spec.ts > "$STUB_DIR/select.out"
    count=1
    if [ "$drop" = partial ]; then
        echo 'test("stable spec", () => {});' > "$REPO2/crates/lucidos-app/e2e/stable.spec.ts"
        git -C "$REPO2" add . && git -C "$REPO2" commit -qm 'add stable spec'
        echo stable.spec.ts >> "$STUB_DIR/select.out"
        count=2
    fi
    echo 1 > "$STUB_DIR/ts.rc"
    echo 1 > "$STUB_DIR/e2e-touched.rc"
    printf '  %s failed\n' "$count" > "$STUB_DIR/e2e-touched.say"
    while read -r spec; do
        printf '    [chromium] › e2e/%s:1:1 › example\n' "$spec" >> "$STUB_DIR/e2e-touched.say"
    done < "$STUB_DIR/select.out"
    hs2 start > /dev/null 2>&1
    hs2 wait --budget 20 > /dev/null
    expect_eq "$drop browser fixture records named failures" "$count" \
        "$(grep -c '^e2e-touched ' "$REPO2/.lucidos/harden-retry")"
    git -C "$REPO2" mv crates/lucidos-app/e2e/board.spec.ts crates/lucidos-app/e2e/renamed.spec.ts
    git -C "$REPO2" commit -qm 'rename failed spec'
    grep -v -x board.spec.ts "$STUB_DIR/select.out" > "$TMP/renamed-specs"
    echo renamed.spec.ts >> "$TMP/renamed-specs"
    cp "$TMP/renamed-specs" "$STUB_DIR/select.out"
    rm -f "$STUB_DIR/ts.rc" "$STUB_DIR/e2e-touched.rc" "$STUB_DIR/e2e-touched.say"
    hs2 start --include-suite e2e-touched > "$TMP/out" 2>&1
    expect_has "$drop browser drop is reported as new" 'New requirement: e2e-touched.' "$(cat "$TMP/out")"
    expect_lacks "$drop browser drop runs full" 'a retry of what failed' "$(cat "$TMP/out")"
    expect_eq "$drop browser drop runs the current specs" "$(sort "$TMP/renamed-specs")" \
        "$(sort "$STATE2/e2e-touched.specs" 2>/dev/null)"
    hs2 wait --budget 20 > /dev/null
    expect_eq "$drop browser drop passes after the full round" 0 "$?"
    git -C "$REPO2" reset -q --hard "$browser_base"
done

echo "on every host the WebKit suite starts beside the local touched specs"
# Remote WebKit dispatch must not wait for local slots.
# A failing WebKit suite still fails the verdict, on either OS.
printf '%s\n' board.spec.ts nav-mobile.spec.ts > "$STUB_DIR/select.out.both"
for os in Darwin Linux; do
    reset_stub
    cp "$STUB_DIR/select.out.both" "$STUB_DIR/select.out"
    echo 2 > "$STUB_DIR/e2e-touched.sleep"
    echo 1 > "$STUB_DIR/e2e-touched-webkit.rc"
    PATH="$TMP/host-$os:$PATH" hs2 start > "$TMP/out" 2>&1
    out="$(PATH="$TMP/host-$os:$PATH" hs2 wait --budget 30)"
    expect_has "$os: both touched-spec suites are selected" "e2e-touched e2e-touched-webkit" "$(cat "$TMP/out")"
    expect_has "$os: a failing WebKit suite fails the verdict" "e2e-touched-webkit FAIL" "$out"
    expect_eq "$os: the local suite passed" 1 "$(printf '%s\n' "$out" | grep -c 'e2e-touched PASS')"
    first_end="$(grep -n -x 'end e2e-touched' "$STUB_DIR/events" | cut -d: -f1)"
    web_start="$(grep -n -x 'start e2e-touched-webkit' "$STUB_DIR/events" | cut -d: -f1)"
    if [ -n "$web_start" ] && [ -n "$first_end" ] && [ "$web_start" -lt "$first_end" ]; then
        pass "$os: the WebKit suite runs beside e2e-touched"
    else
        fail "$os: the WebKit suite runs beside e2e-touched (end line $first_end, start line $web_start)"
    fi
done
rm -f "$STUB_DIR/select.out" "$STUB_DIR/select.out.both"

echo "carried verdicts, through the CLI"
reset_stub
echo board.spec.ts > "$STUB_DIR/select.out"
CARRY2="$REPO2/.lucidos/harden-carried"
hs2 start > /dev/null 2>&1
out="$(hs2 wait --budget 20)"
expect_eq "the first round passes" 0 "$?"
expect_eq "a pass records its spec at the start commit" "e2e-touched board.spec.ts $(git -C "$REPO2" rev-parse HEAD)" "$(cat "$CARRY2")"
START_SHA="$(git -C "$REPO2" rev-parse HEAD)"
mkdir -p "$REPO2/docs"
echo notes > "$REPO2/docs/notes.md"
git -C "$REPO2" add -A && git -C "$REPO2" commit -qm docs
rm -f "$STUB_DIR/e2e-touched.ran"
hs2 start > /dev/null 2>&1
out="$(hs2 wait --budget 20)"
expect_eq "a docs-only round passes" 0 "$?"
expect_has "the row says it carried" "e2e-touched PASS carried from ${START_SHA:0:10}" "$out"
if [ -f "$STUB_DIR/e2e-touched.ran" ]; then fail "a carried suite runs nothing"; else pass "a carried suite runs nothing"; fi
expect_eq "the record is unchanged by a carried round" "e2e-touched board.spec.ts $START_SHA" "$(cat "$CARRY2")"
echo 'export const label = "Open canvas again";' > "$REPO2/crates/lucidos-app/src/a.ts"
git -C "$REPO2" commit -qam "source change"
hs2 start > /dev/null 2>&1
out="$(hs2 wait --budget 20)"
expect_eq "a source commit runs the spec again" 0 "$?"
if [ -f "$STUB_DIR/e2e-touched.ran" ]; then pass "a source commit runs the spec again"; else fail "a source commit runs the spec again"; fi
expect_has "and the row is a plain pass" "e2e-touched PASS" "$out"
expect_eq "the new pass moves the record to the new commit" "e2e-touched board.spec.ts $(git -C "$REPO2" rev-parse HEAD)" "$(cat "$CARRY2")"
reset_stub
echo board.spec.ts > "$STUB_DIR/select.out"
echo 1 > "$STUB_DIR/e2e-touched.rc"
hs2 start > /dev/null 2>&1
out="$(hs2 wait --budget 20)"
expect_eq "a failing spec still fails" 1 "$?"
if [ -s "$CARRY2" ]; then fail "a FAIL records no carry"; else pass "a FAIL records no carry"; fi
reset_stub
echo board.spec.ts > "$STUB_DIR/select.out"
echo "$E2E_LOCK_BUSY_EXIT" > "$STUB_DIR/e2e-touched.rc"
hs2 start > /dev/null 2>&1
hs2 wait --budget 20 > /dev/null
if [ -s "$CARRY2" ]; then fail "a SKIP records no carry"; else pass "a SKIP records no carry"; fi
reset_stub

echo "a failing touched-spec selection"
reset_stub
touch "$STUB_DIR/select.hold" "$STUB_DIR/select.fail" "$STUB_DIR/engine.child"
echo 30 > "$STUB_DIR/engine.sleep"
hs2 start > "$TMP/out" 2>&1 &
BG=$!
for _ in $(seq 1 300); do [ -s "$STUB_DIR/engine.childpid" ] && break; sleep 0.1; done
rm "$STUB_DIR/select.hold"
wait $BG
expect_eq "start exits 1" 1 "$?"
expect_has "says what failed" "Could not select the touched browser specs" "$(cat "$TMP/out")"
if [ -s "$STUB_DIR/engine.childpid" ]; then
    child="$(cat "$STUB_DIR/engine.childpid")"
    # A killed child can remain visible while the OS reaps it.
    for _ in $(seq 1 50); do
        state="$(ps -o stat= -p "$child")"
        case "$state" in "" | Z*) break ;; esac
        sleep 0.1
    done
    case "$state" in
        "" | Z*) pass "no launched suite outlived the failed start" ;;
        *) fail "a launched suite outlived the failed start"; kill "$child" ;;
    esac
else
    fail "the suite never wrote its child pid"
fi
if [ -f "$STATE2/suites" ]; then fail "no suites file is written"; else pass "no suites file is written"; fi
hs2 verdict > /dev/null
expect_eq "a failed start leaves no verdict to trust" 2 "$?"

echo "a stop during the touched-spec selection"
reset_stub
echo 5 > "$STUB_DIR/select.sleep"
touch "$STUB_DIR/engine.child"
echo 30 > "$STUB_DIR/engine.sleep"
hs2 start > /dev/null 2>&1 &
BG=$!
await_engine_child
hs2 stop > /dev/null
wait $BG 2> /dev/null
child="$(cat "$STUB_DIR/engine.childpid")"
if kill -0 "$child" 2> /dev/null; then fail "stop reached the suite started before the selection ended"; kill "$child"; else pass "stop reached the suite started before the selection ended"; fi
if kill -0 "$BG" 2> /dev/null; then fail "stop ended the runner"; else pass "stop ended the runner"; fi
hs2 verdict > /dev/null
expect_eq "a stopped selection leaves no verdict to trust" 2 "$?"
unset HS_TOUCHED_SPECS_CMD

echo "a filtered engine run that matched no test"
reset_stub
git -C "$REPO" checkout -q -b knowhow main
commit_file system-knowhow/a.md words
cat > "$STUB_DIR/stub.sh" << 'EOF'
#!/bin/bash
echo "running 0 tests"
EOF
hs start > /dev/null 2>&1
out="$(hs verdict)"
expect_eq "zero filtered tests: FAIL" 1 "$?"
expect_has "says so" "engine-filtered FAIL ran no tests" "$out"

echo "a run still setting up is never a verdict"
sleep 120 &
FAKE=$!
sleep 0.2
rm -f "$REPO/.lucidos/harden-suites/suites"
echo "$FAKE" > "$REPO/.lucidos/harden-suites/pid"
ps -o lstart= -p "$FAKE" | sed 's/^ *//; s/ *$//' > "$REPO/.lucidos/harden-suites/pid-started"
hs verdict > /dev/null
expect_eq "no suites file yet: running" 3 "$?"
hs wait --budget 1 > /dev/null
expect_eq "wait keeps waiting" 3 "$?"
kill "$FAKE" 2> /dev/null
wait "$FAKE" 2> /dev/null
hs verdict > /dev/null
expect_eq "no suites file and no runner: RERUN" 2 "$?"
sleep 5 &
OTHER=$!
echo "$OTHER" > "$REPO/.lucidos/harden-suites/pid"
echo "Thu Jan  1 00:00:00 1970" > "$REPO/.lucidos/harden-suites/pid-started"
out="$(hs stop)"
expect_has "a recycled pid is not the runner" "No suite run is going" "$out"
if kill -0 "$OTHER" 2> /dev/null; then pass "stop left the recycled pid alone"; else fail "stop left the recycled pid alone"; fi
kill "$OTHER" 2> /dev/null
wait "$OTHER" 2> /dev/null

echo "the tree walk"
# shellcheck source=scripts/lib/proc_tree.sh
source "$SCRIPT_DIR/proc_tree.sh"
expect_eq "root, children, grandchildren" "10 11 12 13" \
    "$(printf '11 10\n12 10\n13 11\n99 1\n' | proc_tree_walk 10 | tr '\n' ' ' | sed 's/ $//')"
expect_eq "a cycle ends" "10 11" "$(printf '11 10\n10 11\n' | proc_tree_walk 10 | tr '\n' ' ' | sed 's/ $//')"

echo "a first lane harden selects suites from its members' resolutions"
LANE="$TMP/lane-batch"
LANE_CLI="$TMP/lane-cli"
mkdir -p "$LANE" "$LANE_CLI"
lg() { git -C "$LANE" -c user.name=t -c user.email=t@example.com -c commit.gpgsign=false "$@" >/dev/null 2>&1; }
lane_commit() { printf '%s\n' "$2" > "$LANE/$1" && lg add "$1" && lg commit -m "$1"; }
lg init -q -b main
lane_commit index.txt base
for member in one two; do
    lg checkout -q -b "member-$member" main
    lane_commit "$member.txt" "$member"
    lane_commit index.txt "$member"
done
lg checkout -q -b lane/batch main
lg merge -q --no-ff --no-edit member-one
lg merge -q --no-ff --no-edit member-two
printf 'one\ntwo\n' > "$LANE/index.txt"
lg add index.txt && lg commit --no-edit
# The stub answers `hardened <sub>` from a file named for the subcommand. A
# missing file is a failed call, as from an engine that cannot answer.
cat > "$LANE_CLI/lucidos.sh" << 'LANECLI'
#!/bin/bash
cat "$(dirname "$0")/$2" 2>/dev/null
LANECLI
chmod +x "$LANE_CLI/lucidos.sh"
git -C "$LANE" rev-parse member-one member-two > "$LANE_CLI/reviewed-heads"
cat > "$LANE_CLI/scope.sh" << 'LANESCOPE'
#!/bin/bash
[ "$1" = --reviewed-heads ] || exit 1
cat "$(dirname "$0")/reviewed-heads" 2>/dev/null
LANESCOPE
chmod +x "$LANE_CLI/scope.sh"
lane_paths() { HS_LUCIDOS_CMD="$LANE_CLI/lucidos.sh" HS_REVIEWED_HEADS_CMD="$LANE_CLI/scope.sh" \
    HS_MAIN_CHECK_COVERED="$1" hs_branch_paths "$LANE" "$SCRIPT_DIR/../harden-scope.sh" \
    | sort -u | tr '\n' ' ' | sed 's/ $//'; }
expect_eq "covered: only the resolution" "index.txt" "$(lane_paths 1)"
expect_eq "uncovered: the whole branch diff" "index.txt one.txt two.txt" "$(lane_paths "")"
git -C "$LANE" rev-parse member-one > "$LANE_CLI/reviewed-heads"
expect_eq "an uncertified member: the whole branch diff" "index.txt one.txt two.txt" "$(lane_paths 1)"
rm "$LANE_CLI/reviewed-heads"
expect_eq "no engine answer: the whole branch diff" "index.txt one.txt two.txt" "$(lane_paths 1)"
git -C "$LANE" rev-parse member-one member-two > "$LANE_CLI/reviewed-heads"
git -C "$LANE" rev-parse HEAD > "$LANE_CLI/sha"
echo full > "$LANE_CLI/tier"
expect_eq "its own marker: ADR 0758's catch-up rule, not the members'" "index.txt one.txt two.txt" "$(lane_paths 1)"
rm "$LANE_CLI/sha" "$LANE_CLI/tier"
echo dirty >> "$LANE/index.txt"
expect_eq "an uncommitted edit: the whole branch diff" "index.txt one.txt two.txt" "$(lane_paths 1)"

echo
echo "harden_suites_test: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]

#!/usr/bin/env bash
#
# Run the confinement tests: the tests that apply the real agent sandbox and
# prove what it denies. Each one carries an #[ignore] naming this script, so
# the ordinary suites never meet them, and each fails when the sandbox cannot
# apply rather than skipping.
#
# These tests need a sandbox of their own, which a coding-agent session inside
# the agent sandbox cannot give them. A seatbelt never nests on macOS. On Linux
# only the outermost start gets a supervisor for its connects. A real check
# picks the route, never LUCIDOS_AGENT_SANDBOXED:
#   - Outside a sandbox: run here. That is Linux with no supervisor above, or a
#     macOS trial that applies. A Linux kernel without Landlock routes to
#     GitHub Linux through e2e GitHub mode. An unavailable route or missing
#     verdict exits 75, never a pass.
#   - Inside one, in a coding-agent thread: ask the engine to run this script
#     outside the session sandbox, under the owner's run-confinement-tests
#     permission (`lucidos confinement-tests run`). With --hold-secs 0, a
#     passing run at the clean HEAD of this thread stands in for the permission.
#   - Inside one, anywhere else: fail and say why.
#
# Usage:
#   ./scripts/confinement-tests.sh                 # pick the route by the trial
#   ./scripts/confinement-tests.sh --here          # run here, whatever the trial says
#   ./scripts/confinement-tests.sh --here --revision SHA
#                                                  # run here, failing unless the tree
#                                                  # stays at SHA with nothing uncommitted
#   ./scripts/confinement-tests.sh --commit SHA    # pin the GitHub leg
#   ./scripts/confinement-tests.sh --hold-secs N   # on the engine route, hold the
#                                                  # owner's card N s (0: ask nobody)
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

# Each confinement test panics with this phrase when the sandbox's own probe
# says this host cannot apply it, as on a Linux kernel without Landlock.
UNAVAILABLE="the real sandbox is unavailable"

run_tests() {
    local slot=("$ROOT/scripts/with-build-slot.sh" --label "confinement tests" --) status=0
    "${slot[@]}" cargo test --locked --no-fail-fast -p lucidos-agent-sandbox -p lucidos-engine-bin \
        --lib --test docker_ports --test enforced --test launcher_filter --test placed_folders --test login_shell -- --ignored || status=$?
    "$ROOT/scripts/test-engine.sh" --full --tests-only -- -- --ignored \
            codex_runs_its_own_sandbox_only_while_lucidos_runs_none \
            inside_the_lucidos_sandbox_codex_asks_for_every_command \
            both_coding_backends_record_the_accepted_saved_input \
            both_saved_coding_backends_recover_after_the_accepting_process_exits \
            saved_coding_followups_preserve_live_backend_routing_and_identity \
            _commits_and_wipes_in_one_turn \
            batched_background_task_waits_in_one_turn_skip_blocking \
            a_lane_turn_that_never_reached_the_model_waits_and_counts_once \
            codex_side_question_records_its_resolved_model_and_cost \
            a_session_learns_its_repository_id_only_when_the_name_is_shared \
            engine::frontend_preview::tests::a_live_group_is_read_from_the_real_ps \
            engine::frontend_refresh::tests::the_watch_state_follows_the_recorded_leader_beside_the_served_dist \
            runtime::python::sandbox_regression_tests core::history_copy::tests::confined_ core::history_copy::replay:: core::agent_sandbox::tests:: runtime::agent_sandbox_boundary_tests:: \
            runtime::agent_sandbox_startup_tests:: \
            runtime::browser::session::tests::the_agent_browser_ \
            engine::source_run_tests:: \
            engine::agent_permission::tests::live_session_uses_spawn_policy_after_preference_changes \
            claude_code::build_command_tests::migrated_profile_survives_confined_auth_and_turn_launches \
            core::git::sandbox_tests:: git_sandbox_tests:: tests::git_sandbox_confines_ \
            engine::worktree_provision::tests::confined_ \
            runtime::compile_mode::tests::confined_ runtime::compile_server::tests::confined_ \
            ::confined_clone_ \
            core::backup::pending_bundles::tests::a_confined_backup_ \
            engine::change_ops::tests::confined_ engine::source_trust::tests::confined_ || status=$?
    return "$status"
}

REPLAY_LIST="crates/lucidos-store/src/core/history_copy/replay/commands.jsonl"

# Whether log $1 shows a replay of every command in the list. A filter that
# matches no test passes, so the count is what proves the replay ran.
replay_ran_whole() {
    local listed ran
    listed="$(grep -c '^{"layout"' "$ROOT/$REPLAY_LIST")" || return 1
    ran="$(sed -n 's/^.*\[replay\] ran \([0-9][0-9]*\) commands on .*$/\1/p' "$1" | tail -n 1)"
    if [ "$ran" != "$listed" ]; then
        echo "[confinement] the replay ran ${ran:-0} of the $listed commands in $REPLAY_LIST" >&2
        return 1
    fi
}
# Tests that must run on every system. A renamed module would leave the filters
# above with nothing to run, and still pass.
REQUIRED_TESTS=(runtime::agent_sandbox_startup_tests::docker::)

# Exits 75 when the sandbox could not apply here: nothing was tested.
run_here() {
    local log scratch parent shortest="" required status=0
    SANDBOX_UNAVAILABLE=""
    # Unix socket fixtures need room for their suffix even in deep worktrees.
    for parent in "${TMPDIR:-}" "${HOME:-}" "$ROOT"; do
        [ -d "$parent" ] && [ -w "$parent" ] || continue
        parent="$(cd -- "$parent" && pwd -P)" || return 1
        case "$parent/" in
            /tmp/*|/var/tmp/*|/private/tmp/*|/private/var/tmp/*) continue ;;
        esac
        if [ -z "$shortest" ] || [ "${#parent}" -lt "${#shortest}" ]; then
            shortest="$parent"
        fi
    done
    if [ -z "$shortest" ]; then
        echo 'Set TMPDIR outside shared temporary storage for confinement tests.' >&2
        return 1
    fi
    scratch="$(mktemp -d "$shortest/.lc.XXXXXXXX")" || return 1
    log="$scratch/run.log"
    TMPDIR="$scratch" TMP="$scratch" TEMP="$scratch" run_tests 2>&1 | tee "$log" || status=$?
    if [ "$status" -ne 0 ] && grep -q "$UNAVAILABLE" "$log"; then
        echo "[confinement] the agent sandbox cannot apply on this host, so no confinement test ran" >&2
        status=75
        SANDBOX_UNAVAILABLE=1
    fi
    if [ "$status" -eq 0 ]; then
        for required in "${REQUIRED_TESTS[@]}"; do
            grep -q "^test $required.* ok$" "$log" && continue
            echo "[confinement] no test named $required ran" >&2
            status=1
        done
        replay_ran_whole "$log" || status=1
    fi
    rm -rf "$scratch"
    return "$status"
}

# Whether the tree is at commit $1 with nothing uncommitted or untracked.
# The flags override any git config that would hide a change.
tree_at() {
    [ "$(git rev-parse HEAD)" = "$1" ] &&
        [ -z "$(git -c core.fsmonitor=false status --porcelain --untracked-files=all --ignore-submodules=none)" ]
}

# Runs here for a run the engine may credit to commit $1. A tree that leaves
# that commit fails the run, since the tests then built something else.
run_here_at() {
    local status=0
    if ! tree_at "$1"; then
        echo "[confinement] the tree is not at commit $1 with nothing uncommitted, so nothing ran" >&2
        return 1
    fi
    run_here || status=$?
    if [ "$status" -eq 0 ] && ! tree_at "$1"; then
        echo "[confinement] the tree left commit $1 while the tests ran, so this run proves nothing. Commit, then run again." >&2
        status=1
    fi
    return "$status"
}

# Whether this process may apply a seatbelt of its own.
seatbelt_applies() {
    sandbox-exec -p '(version 1)(allow default)' /usr/bin/true > /dev/null 2>&1
}

# Whether the sandbox's supervisor runs above this process on Linux. It keeps
# this name in every release (NAME in the sandbox crate's helper).
supervisor_above() {
    local pid=$$ parent name
    while [ "${pid:-0}" -gt 1 ]; do
        read -r parent name < <(ps -o ppid= -o comm= -p "$pid") || return 1
        [ "$name" != "lucidos-confine" ] || return 0
        pid="$parent"
    done
    return 1
}

# Runs the tests outside the session's sandbox, for a reason that $1 names.
run_outside() {
    if [ -z "${LUCIDOS_THREAD_ID:-}" ]; then
        echo "[confinement] $1, and no Lucidos thread can run the tests outside it" >&2
        exit 1
    fi
    echo "[confinement] $1, so the engine runs the tests outside the session sandbox"
    exec lucidos confinement-tests run ${CLI_ARGS[@]+"${CLI_ARGS[@]}"}
}

usage() {
    echo "usage: $0 [--here [--revision SHA]] [--hold-secs N] [--commit SHA]" >&2
    exit 2
}

# Passed to the CLI on the engine route only. Running here asks nobody.
CLI_ARGS=()
GITHUB_ARGS=()
HERE=""
REVISION=""
while [ $# -gt 0 ]; do
    case "$1" in
        --here) HERE=1 ;;
        --revision)
            [ $# -ge 2 ] && [ -n "$2" ] || usage
            REVISION="$2"
            shift
            ;;
        --hold-secs)
            [ $# -ge 2 ] && [ -n "$2" ] || usage
            CLI_ARGS=(--hold-secs "$2")
            shift
            ;;
        --commit)
            [ $# -ge 2 ] && [ -n "$2" ] || usage
            GITHUB_ARGS=(--commit "$2")
            shift
            ;;
        *) usage ;;
    esac
    shift
done
if [ -n "$REVISION" ] && [ -z "$HERE" ]; then
    usage
fi
if [ -n "$HERE" ]; then
    if [ -n "$REVISION" ]; then
        run_here_at "$REVISION"
    else
        run_here
    fi
    exit
fi

run_github() {
    local status=0
    echo "[confinement] trying the Linux sandbox on a GitHub runner"
    "$ROOT/scripts/e2e-github.sh" confinement ${GITHUB_ARGS[@]+"${GITHUB_ARGS[@]}"} || status=$?
    case "$status" in
        0) return 0 ;;
        75 | 76)
            echo "[confinement] GitHub produced no confinement verdict (exit $status); see the reason above" >&2
            return 75
            ;;
        *) return 1 ;;
    esac
}

case "$(uname -s)" in
    Linux)
        if supervisor_above; then
            run_outside "this process runs inside an agent sandbox, whose supervisor would answer for the tests' own"
        fi
        status=0
        run_here || status=$?
        if [ -n "$SANDBOX_UNAVAILABLE" ]; then
            run_github
        else
            exit "$status"
        fi
        ;;
    Darwin)
        if seatbelt_applies; then
            run_here
        else
            run_outside "this process cannot apply a seatbelt, since it already runs inside one"
        fi
        ;;
    *)
        echo "[confinement] the agent sandbox has no backend on $(uname -s)" >&2
        exit 1
        ;;
esac

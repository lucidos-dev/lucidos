#!/usr/bin/env bash
# e2e-github.sh: run e2e suites on GitHub's runners (ADR 0382).
#
#   ./scripts/e2e-github.sh <all|api|browser|wasm|embedder|confinement|confinement-macos> [--commit <sha>] [the suite's own flags]
#   ./scripts/e2e-github.sh main-check --commit <sha> [--attach <run-url> --branch <branch>]
#   ./scripts/e2e-github.sh main-check --commit <sha> --dispatch-only [--branch <branch>]
#
# The e2e scripts hand over here unless the run must stay local (ADR 0386),
# so call it as `./scripts/e2e.sh` and friends. Flags mean what they mean locally:
#   all      --no-webkit
#   api      -f <filter>, and anything else is passed to cargo test
#   browser  -f <spec>, --webkit, --no-webkit, -- <playwright args>
#            (a *.spec.ts among the Playwright args narrows both legs to it)
#
# --commit tests that commit instead of HEAD.
# confinement tests the Linux sandbox and confinement-macos the macOS one.
# main-check also runs the engine, crates, script and frontend suites.
# --attach picks up a main check run an earlier driver left going: it waits
# for that run, reports it and cleans up, and pushes nothing.
# --dispatch-only leaves the run and branch for a later settlement. A caller
# can reserve a branch before dispatch so it can recover a lost run link.
#
# SIGTERM cancels the run and deletes its branch. SIGUSR2 detaches once the run
# is found: the driver exits and leaves both for a later --attach.
#
# Specs with a test tagged @real-claude-code run here, as the local leg, in
# parallel with the remote run. Under --commit they do not run: the local leg
# could test only this checkout's files. Everything else runs on GitHub, where
# the browser shards answer Claude Code with the fake. The report and exit
# code match a local run; 76 means the run produced no verdict.

set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_DIR="$(dirname "$SCRIPT_DIR")"

suite="${1:-}"
shift || true
case "$suite" in
    all | api | browser | wasm | embedder | confinement | confinement-macos | main-check) ;;
    *)
        echo "usage: $0 <all|api|browser|wasm|embedder|confinement|confinement-macos|main-check> [--commit <sha>] [flags]" >&2
        exit 1
        ;;
esac

# The release libs are maintainer-only, so the preflight below names what is
# missing rather than failing on the source line.
if [ -f "$SCRIPT_DIR/lib/release_tree.sh" ]; then
    # shellcheck source=scripts/lib/release_tree.sh
    source "$SCRIPT_DIR/lib/release_tree.sh"
fi
# shellcheck source=scripts/lib/e2e.sh
source "$SCRIPT_DIR/lib/e2e.sh"
# shellcheck source=scripts/lib/e2e_github.sh
source "$SCRIPT_DIR/lib/e2e_github.sh"
# shellcheck source=scripts/lib/github_auth.sh
source "$SCRIPT_DIR/lib/github_auth.sh"
# shellcheck source=scripts/lib/prune_old_entries.sh
source "$SCRIPT_DIR/lib/prune_old_entries.sh"

suites=()
api_args=()
browser_files=()
use_webkit=""
skip_webkit=""
pw_args=()

refuse() {
    echo "e2e-github.sh: $1 is not available in GitHub mode. Run with --local instead." >&2
    exit 1
}

e2e_answer_help "${BASH_SOURCE[0]}" "$suite" "$@"
for arg in "$@"; do
    [ "$arg" != -- ] || break
    [[ " ${E2E_GITHUB_LOCAL_ONLY_FLAGS[*]} " != *" $arg "* ]] || refuse "$arg"
done

# --commit belongs to the driver, so it comes out before a suite reads its flags.
commit=""
commit_given=""
attach=""
attach_branch=""
dispatch_only=""
suite_args=()
while [ $# -gt 0 ]; do
    case "$1" in
        --) suite_args+=("$@"); break ;;
        --commit) commit_given=1; commit="${2:-}"; shift ;;
        --commit=*) commit_given=1; commit="${1#--commit=}" ;;
        --attach) attach="${2:-}"; shift ;;
        --branch) attach_branch="${2:-}"; shift ;;
        --dispatch-only) dispatch_only=1 ;;
        *) suite_args+=("$1") ;;
    esac
    shift
done
set -- ${suite_args[@]+"${suite_args[@]}"}
if [ -n "$commit_given" ] && [ -z "$commit" ]; then
    echo "e2e-github.sh: --commit needs a commit" >&2
    exit 1
fi

# The main check has no local fallback and no local leg: whatever stops it
# short of a GitHub verdict is no verdict (scripts/main-check.sh). This is the
# exit for whatever stops a run before it reaches GitHub. Confinement uses
# 75 for this case: nothing was tested.
pre_run_exit=1
local_fallback=""
case "$suite" in
    confinement | confinement-macos) pre_run_exit=75 local_fallback=no-local ;;
    main-check) local_fallback=no-local ;;
esac
if [ -n "$attach$attach_branch" ] && [ "$suite" != main-check ]; then
    echo "e2e-github.sh: --attach and --branch pick up a main check run; they need main-check" >&2
    exit 1
fi
if [ -n "$dispatch_only" ] && { [ "$suite" != main-check ] || [ -n "$attach" ]; }; then
    echo "e2e-github.sh: --dispatch-only needs main-check and cannot be combined with --attach" >&2
    exit 1
fi
attach_run=""

case "$suite" in
    all)
        suites=(api wasm embedder browser)
        while [ $# -gt 0 ]; do
            case "$1" in
                --no-webkit) skip_webkit=1 ;;
                *) echo "e2e-github.sh: unknown flag for e2e.sh: $1" >&2; exit 1 ;;
            esac
            shift
        done
        ;;
    api)
        suites=(api)
        while [ $# -gt 0 ]; do
            case "$1" in
                --) shift; api_args+=("$@"); break ;;
                *) api_args+=("$1") ;;
            esac
            shift
        done
        ;;
    browser)
        suites=(browser)
        while [ $# -gt 0 ]; do
            case "$1" in
                -f) browser_files+=("${2:-}"); shift ;;
                --webkit) use_webkit=1 ;;
                --no-webkit) skip_webkit=1 ;;
                --) shift; pw_args+=("$@"); break ;;
                *) pw_args+=("$1") ;;
            esac
            shift
        done
        ;;
    wasm | embedder | confinement | confinement-macos)
        suites=("$suite")
        [ $# -eq 0 ] || refuse "an argument to $suite"
        ;;
    main-check)
        suites=("${E2E_GITHUB_MAIN_CHECK_SUITES[@]}")
        [ $# -eq 0 ] || refuse "an argument to main-check"
        [ -n "$commit" ] || { echo "e2e-github.sh: main-check tests a named commit; pass --commit <sha>" >&2; exit 1; }
        pre_run_exit="$E2E_GITHUB_NO_VERDICT_EXIT"
        if [ -n "$dispatch_only" ]; then
            pre_run_exit="$E2E_GITHUB_PRE_PUSH_EXIT"
            if [ -n "$attach_branch" ] && ! e2e_github_is_run_branch "$attach_branch"; then
                echo "e2e-github.sh: --branch needs an e2e/<run-id> branch" >&2
                exit "$pre_run_exit"
            fi
        elif [ -n "$attach$attach_branch" ]; then
            attach_run="${attach##*/}"
            if ! [[ "$attach_run" =~ ^[0-9]+$ ]] || ! e2e_github_is_run_branch "$attach_branch"; then
                echo "e2e-github.sh: --attach needs a run URL, and --branch the run's e2e/<run-id> branch" >&2
                exit "$pre_run_exit"
            fi
        fi
        ;;
esac

spec_args=()
if [ "${#pw_args[@]}" -gt 0 ]; then
    rest=()
    prev=""
    for arg in "${pw_args[@]}"; do
        if e2e_github_is_spec_arg "$prev" "$arg"; then
            [[ " ${spec_args[*]-} " == *" $(basename "$arg") "* ]] || spec_args+=("$(basename "$arg")")
        else
            rest+=("$arg")
        fi
        prev="$arg"
    done
    pw_args=(${rest[@]+"${rest[@]}"})
fi
for browser_file in ${browser_files[@]+"${browser_files[@]}"}; do
    [[ " ${spec_args[*]-} " == *" $(basename "$browser_file") "* ]] || spec_args+=("$(basename "$browser_file")")
done

if [ -n "$use_webkit" ] && [ -n "$skip_webkit" ]; then
    echo "e2e-github.sh: --webkit and --no-webkit contradict each other" >&2
    exit 1
fi
for arg in ${pw_args[@]+"${pw_args[@]}"}; do
    case "$arg" in
        --project | --project=*) refuse "--project (use --webkit or --no-webkit)" ;;
    esac
done

e2e_github_preflight "$PROJECT_DIR" "$commit" "$local_fallback" || exit "$pre_run_exit"
# Every gh call below needs a named account, and nothing is pushed without one.
if [ -n "$dispatch_only" ]; then
    main_check_git_credentials || exit "$pre_run_exit"
else
    github_auth || exit "$pre_run_exit"
fi

# ── Split the browser selection into the remote and local legs ──────────
projects=()
remote_specs=()
local_specs=()
if [ -z "$attach_run" ] && [[ " ${suites[*]} " == *" browser "* ]]; then
    project_set=""
    [ -z "$skip_webkit" ] || project_set=--no-webkit
    [ -z "$use_webkit" ] || project_set=--webkit
    # shellcheck disable=SC2046 # one project name per word
    while IFS= read -r p; do projects+=("$p"); done <<EOF
$(e2e_github_commit_projects "$PROJECT_DIR" "$commit" $(e2e_browser_projects $project_set))
EOF
    # Under --commit the specs come from that commit, never the working tree.
    routes="$(e2e_github_split_specs "$PROJECT_DIR" "$commit" ${spec_args[@]+"${spec_args[@]}"})" || exit "$pre_run_exit"
    while read -r leg name; do
        case "$leg" in
            local) local_specs+=("$name") ;;
            remote) remote_specs+=("$name") ;;
        esac
    done <<EOF
$routes
EOF
    if [ -n "$commit" ] && [ "${#local_specs[@]}" -gt 0 ]; then
        echo "[e2e-github] testing $commit: ${#local_specs[@]} Claude Code spec(s) need this host and do not run"
        local_specs=()
    fi
fi

if [ -n "$attach_branch" ]; then
    branch="$attach_branch"
    run_id="${branch#"$E2E_GITHUB_BRANCH_PREFIX"}"
else
    run_id="$(e2e_github_run_id)"
    branch="$(e2e_github_branch "$run_id")"
fi
dispatch_dir=""
tmp_objects=""
if [ -n "$dispatch_only" ]; then
    dispatch_dir="$(mktemp -d "${TMPDIR:-/tmp}/lucidos-e2e-dispatch.XXXXXX")" || exit "$pre_run_exit"
    trap 'rm -rf "$dispatch_dir"' EXIT
    out_dir="$dispatch_dir"
else
    results_dir="$PROJECT_DIR/test-results/github"
    out_dir="$results_dir/$run_id"
    mkdir -p "$results_dir"
    # Reattaching can reuse an old directory without adding a directory entry.
    # Refresh an existing directory immediately so a sweep already holding the
    # exclusive lock sees the new mtime before removing it, then coordinate under
    # the shared lock while ensuring the directory exists.
    if [ -d "$out_dir" ] && [ ! -L "$out_dir" ]; then
        touch -cm "$out_dir" 2>/dev/null || true
    fi
    if [ ! -L "$results_dir" ]; then
        (
            flock_open 9 "$(prune_old_entries_lock_path "$results_dir")" sh >/dev/null 2>&1 || true
            mkdir -p "$out_dir"
            if [ ! -L "$out_dir" ]; then touch -cm "$out_dir"; fi
        )
    else
        mkdir -p "$out_dir"
        if [ ! -L "$out_dir" ]; then touch -cm "$out_dir"; fi
    fi
fi
request="$out_dir/e2e-request.json"

before_push_exit="$E2E_GITHUB_NO_VERDICT_EXIT"
[ -z "$dispatch_only" ] || before_push_exit="$pre_run_exit"
remote_suites=()
for s in "${suites[@]}"; do
    if [ "$s" = browser ] && [ "${#remote_specs[@]}" -eq 0 ]; then
        continue
    fi
    remote_suites+=("$s")
done
if [ -z "$attach_run" ] && [ "${#remote_suites[@]}" -eq 0 ] && [ "${#local_specs[@]}" -eq 0 ]; then
    echo "ERROR: nothing to run: every selected spec needs this host, and --commit runs no local leg." >&2
    exit "$before_push_exit"
fi

# The main check records coverage, and builds /harden's map from it. Any other
# run records it under LUCIDOS_E2E_COVERAGE, into its output only.
coverage=false
if [ "$suite" = main-check ] || [ -n "${LUCIDOS_E2E_COVERAGE:-}" ]; then coverage=true; fi
python3 - "$request" "$run_id" "${remote_suites[*]-}" "${projects[*]-}" "${remote_specs[*]-}" "$coverage" \
    -- ${api_args[@]+"${api_args[@]}"} --pw-- ${pw_args[@]+"${pw_args[@]}"} <<'PY'
import json, sys
path, run_id, suites, projects, specs, coverage = sys.argv[1:7]
rest = sys.argv[8:]
split = rest.index("--pw--")
json.dump({
    "run_id": run_id,
    "coverage": coverage == "true",
    "suites": suites.split(),
    "api_args": rest[:split],
    "browser": {"projects": projects.split(), "specs": specs.split(), "pw_args": rest[split + 1:]},
}, open(path, "w"), indent=2)
PY
[ -n "$dispatch_only" ] || prune_old_entries "$results_dir" "$run_id" d "$E2E_GITHUB_RUN_ID_PATTERN"

echo "[e2e-github] run $run_id: remote ${remote_suites[*]:-nothing}; local Claude Code specs: ${#local_specs[@]}"

# ── Cleanup holds on every exit path ─────────────────────────────────────
run_db_id=""
run_done=""
pushed=""
detached=""
local_pid=""
# shellcheck disable=SC2329 # called by the EXIT trap below
cleanup() {
    local unfinished=""
    [ -n "$run_done" ] || unfinished="$run_db_id"
    e2e_github_stop_run "$PROJECT_DIR" "$branch" "$unfinished" "$pushed" "$detached"
    if [ -n "$local_pid" ] && kill -0 "$local_pid" 2>/dev/null; then
        kill -TERM "$local_pid" 2>/dev/null
        wait "$local_pid" 2>/dev/null
    fi
    [ -z "$tmp_objects" ] || rm -rf "$tmp_objects"
    [ -z "$dispatch_dir" ] || rm -rf "$dispatch_dir"
}
trap cleanup EXIT
trap 'exit 130' INT TERM
e2e_github_trap_detach

# Dispatch has a trigger deadline. Stale branches can wait for an interactive run.
[ -n "$dispatch_only" ] || e2e_github_sweep "$PROJECT_DIR"

# ── The local leg ────────────────────────────────────────────────────────
local_log="$out_dir/local-claude-code.log"

# The local leg never waits for this host's e2e lock (ADR 0541). A busy lock
# is no verdict, and the log carries the refusal.
# shellcheck disable=SC2329 # run in the background below
run_local_leg() {
    local child rc
    trap '[ -z "${child:-}" ] || kill -TERM "$child" 2>/dev/null; exit 143' TERM
    export LUCIDOS_E2E_LOCAL=1
    "$SCRIPT_DIR/e2e-browser.sh" ${local_flags[@]+"${local_flags[@]}"} \
        "${local_selection[@]}" ${pw_args[@]+"${pw_args[@]}"} >"$local_log" 2>&1 &
    child=$!
    wait "$child"
    rc=$?
    child=""
    if [ "$rc" -eq "$E2E_LOCK_BUSY_EXIT" ]; then
        echo "[e2e-github] the local leg did not run: every e2e slot is busy, see $local_log"
        return "$E2E_GITHUB_NO_VERDICT_EXIT"
    fi
    return "$rc"
}
if [ "${#local_specs[@]}" -gt 0 ]; then
    # A single spec goes through -f, so projects that ignore it are skipped
    # exactly as in a local run.
    local_selection=()
    if [ "${#browser_files[@]}" -gt 0 ] && [ "${#spec_args[@]}" -eq 1 ]; then
        local_selection=(-f "${spec_args[0]}" --)
    else
        local_selection=(--)
        for s in "${local_specs[@]}"; do local_selection+=("$(playwright_file_filter "$s")"); done
    fi
    local_flags=()
    [ -z "$use_webkit" ] || local_flags+=(--webkit)
    [ -z "$skip_webkit" ] || local_flags+=(--no-webkit)
    echo "[e2e-github] local leg: ${#local_specs[@]} Claude Code spec(s) on this host, log at $local_log"
    run_local_leg &
    local_pid=$!
fi

# ── The remote leg ───────────────────────────────────────────────────────
remote_rc=0
if [ -n "$attach_run" ] || [ "${#remote_suites[@]}" -gt 0 ]; then
    if [ -n "$attach_run" ]; then
        pushed=1
        run_db_id="$attach_run"
        pushed_at="$(e2e_github_branch_started "$branch")"
    else
        # Keep ephemeral e2e commit objects out of the repo's .git/objects so
        # sandboxed triggers with read-only repo access can build and push.
        repo_objects="${GIT_OBJECT_DIRECTORY:-$(git -C "$PROJECT_DIR" rev-parse --path-format=absolute --git-path objects 2>/dev/null || true)}"
        alt_objects=""
        if [ -n "$repo_objects" ]; then
            tmp_objects="$(mktemp -d "${TMPDIR:-/tmp}/lucidos-e2e-objects.XXXXXX")" || exit "$before_push_exit"
            if [[ "$repo_objects" == *[:\"\\]* ]]; then
                quoted_repo_objects="${repo_objects//\\/\\\\}"
                quoted_repo_objects="\"${quoted_repo_objects//\"/\\\"}\""
            else
                quoted_repo_objects="$repo_objects"
            fi
            alt_objects="$quoted_repo_objects${GIT_ALTERNATE_OBJECT_DIRECTORIES:+:$GIT_ALTERNATE_OBJECT_DIRECTORIES}"
        fi
        run_with_tmp_objects() {
            if [ -n "$tmp_objects" ]; then
                GIT_OBJECT_DIRECTORY="$tmp_objects" \
                GIT_ALTERNATE_OBJECT_DIRECTORIES="$alt_objects" \
                "$@"
            else
                "$@"
            fi
        }
        pushed_commit="$(run_with_tmp_objects e2e_github_build_commit "$PROJECT_DIR" "$request" "$run_id" "${commit:-HEAD}")" || {
            rc=$?
            echo "ERROR: nothing was pushed." >&2
            if [ -n "$dispatch_only" ] && [ "$rc" -eq "$E2E_GITHUB_SCAN_EXIT" ]; then
                exit "$rc"
            fi
            exit "$before_push_exit"
        }
        pushed_at="$(e2e_github_now)"
        # Keep a possibly accepted push recoverable even if the reply was lost.
        [ -z "$dispatch_only" ] || detached=1
        run_with_tmp_objects e2e_github_push "$PROJECT_DIR" "$pushed_commit" "$branch" || {
            rc=$?
            if [ -n "$dispatch_only" ] && { [ "$rc" -eq "$E2E_GITHUB_SCAN_EXIT" ] || [ "$rc" -eq "$E2E_GITHUB_PRE_PUSH_EXIT" ]; }; then
                exit "$rc"
            fi
            echo "ERROR: the push to $E2E_GITHUB_REMOTE/$branch was refused." >&2
            exit "$E2E_GITHUB_NO_VERDICT_EXIT"
        }
        if [ -n "$tmp_objects" ]; then
            rm -rf "$tmp_objects"
            tmp_objects=""
        fi
        pushed=1
        if [ -n "$dispatch_only" ]; then
            run_db_id="$(E2E_GITHUB_START_WAIT_SECS=15 e2e_github_find_run "$branch" "$pushed_commit")" ||
                exit "$E2E_GITHUB_NO_VERDICT_EXIT"
        else
            run_db_id="$(e2e_github_find_run "$branch" "$pushed_commit")" || exit "$E2E_GITHUB_NO_VERDICT_EXIT"
        fi
    fi
    echo "$E2E_GITHUB_LINKED_MARK$(e2e_github_run_url "$run_db_id") $branch"
    [ -z "$dispatch_only" ] || exit 0
    # A wait that gave up exits here, and the EXIT trap then cancels the run.
    e2e_github_settle_run "$run_db_id" "$out_dir" || exit "$E2E_GITHUB_NO_VERDICT_EXIT"
    run_done=1
    run_state="$E2E_GITHUB_RUN_STATE"
    remote_rc="$E2E_GITHUB_SETTLE_RC"
    e2e_github_record_settlement "$PROJECT_DIR" "$out_dir" "$run_db_id" "$suite" "$commit" \
        "$pushed_at" "$remote_rc" "$run_state" "$E2E_GITHUB_SETTLE_DOWNLOADED"
fi

# ── Merge the local leg ──────────────────────────────────────────────────
overall="$remote_rc"
if [ -n "$local_pid" ]; then
    wait "$local_pid"
    local_rc=$?
    local_pid=""
    echo ""
    echo "══ browser: Claude Code specs (local leg) ══"
    cat "$local_log"
    echo "── local leg exit code: $local_rc ──"
    overall="$(e2e_github_worse_rc "$overall" "$local_rc")"
fi

echo ""
echo "[e2e-github] output kept under ${out_dir#"$PROJECT_DIR"/}"
exit "$overall"

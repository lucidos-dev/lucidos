#!/bin/bash
# Tests for e2e GitHub mode: scripts/lib/e2e_github.sh, the plan half of
# scripts/e2e-github-shard.sh, and its fake Claude Code install (ADR 0382).
# Also the driver's --commit selection and the main check's (ADR 0464).
#
# Hermetic. A throwaway git repo, an invented denylist, and stubbed
# release_tree_push, release_tree_delete_ref and `gh`, so nothing here reaches a
# remote, the network or a real token.
#
# Run: ./scripts/lib/e2e_github_test.sh
set -u

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SANDBOX="$(mktemp -d)"
trap 'rm -rf "$SANDBOX"' EXIT

PASS=0
FAIL=0
pass() { echo "  ok:   $*"; PASS=$((PASS + 1)); }
fail() { echo "  FAIL: $*"; FAIL=$((FAIL + 1)); }

stub_gh_token() {
    [ "$1 ${2:-}" = "auth token" ] || return 1
    echo e2e-github-test-token
}

unset LUCIDOS_E2E_LOCAL
# A fixture account and stubbed token lookup isolate the caller's GitHub setup.
export GH_TOKEN=e2e-github-test-token
export GH_ACCOUNT_GITHUB_COM=fixture-account
export E2E_WORKSPACE="$SANDBOX/e2e-test"
mkdir -p "$E2E_WORKSPACE/.lucidos/worktrees"
# The public mirror does not ship the release libraries, so the commit tests
# run only in the maintainer checkout.
HAVE_RELEASE_TREE=""
if [ -f "$SCRIPT_DIR/release_tree.sh" ]; then
    # shellcheck source=scripts/lib/release_tree.sh
    source "$SCRIPT_DIR/release_tree.sh"
    HAVE_RELEASE_TREE=1
fi
# shellcheck source=scripts/lib/e2e.sh
source "$SCRIPT_DIR/e2e.sh"
# shellcheck source=scripts/lib/e2e_github.sh
source "$SCRIPT_DIR/e2e_github.sh"
# A screenshot switch or debug knob in the caller's shell must not steer the hand-off.
while stray="$(e2e_github_local_only_env)" && [ -n "$stray" ]; do unset "$stray"; done

REPO="$SANDBOX/repo"
git init -q "$REPO"
git -C "$REPO" config user.email "dev@example.com"
git -C "$REPO" config user.name "A Developer"
mkdir -p "$REPO/docs/plans" "$REPO/src"
echo "plan notes" >"$REPO/docs/plans/a-plan.md"
echo "machine notes" >"$REPO/WORKSPACES.md"
echo "fn main() {}" >"$REPO/src/main.rs"
git -C "$REPO" add -A
git -C "$REPO" commit -qm "a private commit subject"

DENYLIST="$SANDBOX/denylist.md"
cat >"$DENYLIST" <<'FIXTURE'
<!-- BEGIN private-data-denylist -->
```
# an invented internal project name
widget-pipeline
```
<!-- END private-data-denylist -->

<!-- BEGIN private-data-exceptions -->
```
# no carve-outs
```
<!-- END private-data-exceptions -->
FIXTURE
export PRIVATE_DATA_DENYLIST_SOURCE="$DENYLIST"

REQUEST="$SANDBOX/request.json"
echo '{"run_id": "20261007-120000-ab12", "suites": ["wasm"]}' >"$REQUEST"

test_the_pushed_commit_is_stripped_parentless_and_generic() {
    echo "test: the commit GitHub mode pushes is stripped, parentless and carries no private identity"
    local commit
    commit="$(e2e_github_build_commit "$REPO" "$REQUEST" 20261007-120000-ab12 2>/dev/null)"
    if [ -z "$commit" ]; then
        fail "no commit was built"
        return
    fi
    if [ "$(git -C "$REPO" rev-list --parents -n1 "$commit")" = "$commit" ]; then
        pass "the commit has no parent"
    else
        fail "the commit has a parent: $(git -C "$REPO" rev-list --parents -n1 "$commit")"
    fi
    local ident
    ident="$(git -C "$REPO" show -s --format='%an <%ae> / %cn <%ce> / %s' "$commit")"
    if [ "$ident" = "Lucidos e2e <lucidos-e2e@users.noreply.github.com> / Lucidos e2e <lucidos-e2e@users.noreply.github.com> / e2e run 20261007-120000-ab12" ]; then
        pass "author, committer and message are generic"
    else
        fail "identity leaked: $ident"
    fi
    if git -C "$REPO" cat-file -e "$commit:docs/plans/a-plan.md" 2>/dev/null; then
        fail "docs/plans survived the strip"
    else
        pass "docs/plans is stripped"
    fi
    if [ "$(git -C "$REPO" show "$commit:WORKSPACES.md")" = "$(release_tree_workspaces_stub)" ]; then
        pass "WORKSPACES.md is the public stub"
    else
        fail "WORKSPACES.md was not stubbed"
    fi
    if [ "$(git -C "$REPO" show "$commit:.github/e2e-request.json")" = "$(cat "$REQUEST")" ]; then
        pass "the request rides in the tree"
    else
        fail "the request is missing from the tree"
    fi
}

test_the_scan_refuses_a_planted_token() {
    echo "test: a denylisted token anywhere in the tree, or in the request, stops the commit"
    echo "see widget-pipeline" >"$REPO/src/leak.txt"
    git -C "$REPO" add -A && git -C "$REPO" commit -qm "plant"
    local out
    out="$(e2e_github_build_commit "$REPO" "$REQUEST" 20261007-120000-ab12 2>/dev/null)"
    if [ -z "$out" ]; then pass "a planted token in the tree refuses"; else fail "built $out over a planted token"; fi
    git -C "$REPO" rm -q src/leak.txt && git -C "$REPO" commit -qm "unplant"

    local leaky="$SANDBOX/leaky-request.json"
    echo '{"run_id": "x", "api_args": ["widget-pipeline"]}' >"$leaky"
    out="$(e2e_github_build_commit "$REPO" "$leaky" 20261007-120000-ab12 2>/dev/null)"
    if [ -z "$out" ]; then pass "a planted token in the request refuses"; else fail "built $out over a leaky request"; fi
}

test_an_unloadable_denylist_refuses() {
    echo "test: a denylist that will not load refuses rather than reading clean"
    local broken="$SANDBOX/broken.md" out
    echo "no markers here" >"$broken"
    out="$(PRIVATE_DATA_DENYLIST_SOURCE="$broken" e2e_github_build_commit "$REPO" "$REQUEST" 20261007-120000-ab12 2>/dev/null)"
    if [ -z "$out" ]; then pass "an unloadable denylist refuses"; else fail "built $out with no denylist"; fi
}

test_a_named_commit_is_what_gets_stripped() {
    echo "test: --commit strips the commit it names, not HEAD"
    local named commit
    named="$(git -C "$REPO" rev-parse HEAD)"
    echo "fn later() {}" >"$REPO/src/later.rs"
    git -C "$REPO" add -A && git -C "$REPO" commit -qm "a later commit"
    commit="$(e2e_github_build_commit "$REPO" "$REQUEST" 20261007-120000-ab12 "$named" 2>/dev/null)"
    if [ -n "$commit" ] && git -C "$REPO" cat-file -e "$commit:src/main.rs" 2>/dev/null \
        && ! git -C "$REPO" cat-file -e "$commit:src/later.rs" 2>/dev/null; then
        pass "the named commit's tree was pushed, without HEAD's later file"
    else
        fail "the named commit was not what got built ($commit)"
    fi
    commit="$(e2e_github_build_commit "$REPO" "$REQUEST" 20261007-120000-ab12 2>/dev/null)"
    if [ -n "$commit" ] && git -C "$REPO" cat-file -e "$commit:src/later.rs" 2>/dev/null; then
        pass "with no commit named, HEAD is built"
    else
        fail "HEAD was not built by default ($commit)"
    fi
    git -C "$REPO" rm -q src/later.rs && git -C "$REPO" commit -qm "drop the later file"
}

test_only_run_branches_qualify() {
    echo "test: only e2e/<run-id> names an e2e run branch"
    local b ok=1
    for b in e2e/20261007-120000-ab12 e2e/20261007-120000-0f; do
        e2e_github_is_run_branch "$b" || { ok=""; fail "rejected $b"; }
    done
    for b in main rc/0.30.0 e2e/feature e2e/ refs/heads/e2e/20261007-120000-ab12 e2e/20261007-120000-ab12/x v1.0.0; do
        if e2e_github_is_run_branch "$b"; then ok=""; fail "accepted $b"; fi
    done
    [ -z "$ok" ] || pass "e2e run branches accepted, every other ref refused"
}

# shellcheck disable=SC2317 # the stub is called by the function under test
test_delete_refuses_anything_but_a_run_branch() {
    echo "test: e2e_github_delete_branch never deletes a ref outside e2e/"
    local calls="$SANDBOX/delete-calls"
    : >"$calls"
    (
        # The mirror's one door, stubbed: release_tree_push_test.sh drives the
        # real one against a local bare repo.
        release_tree_delete_ref() { echo "$*" >>"$calls"; }
        e2e_github_delete_branch "$REPO" main 2>/dev/null
        e2e_github_delete_branch "$REPO" rc/0.30.0 2>/dev/null
        e2e_github_delete_branch "$REPO" e2e/20261007-120000-ab12
    )
    if [ "$(cat "$calls")" = "$REPO $E2E_GITHUB_REMOTE refs/heads/e2e/20261007-120000-ab12" ]; then
        pass "only the e2e run branch reached the mirror's door"
    else
        fail "delete calls were: $(cat "$calls")"
    fi
}

# shellcheck disable=SC2317,SC2329 # gh and the door are stubbed for the function under test
test_stopping_a_run_survives_a_broken_stderr() {
    echo "test: e2e_github_stop_run cancels the run and deletes its branch even when stderr is a broken pipe"
    local calls="$SANDBOX/stop-calls" fifo="$SANDBOX/stop-fifo"
    : >"$calls"
    mkfifo "$fifo"
    (
        gh() { stub_gh_token "$@" && return 0; echo "gh $*" >>"$calls"; }
        release_tree_delete_ref() { echo "delete $3" >>"$calls"; }
        # A pipe whose only reader has gone, as the main check's log reader
        # does when engine shutdown signals its whole process group.
        exec 4<>"$fifo"
        exec 5>"$fifo"
        exec 4<&-
        e2e_github_stop_run "$REPO" e2e/20261007-120000-ab12 4242 1 2>&5
    ) 2>/dev/null
    if grep -q "^gh run cancel 4242 " "$calls" && grep -q "^delete refs/heads/e2e/20261007-120000-ab12$" "$calls"; then
        pass "both calls ran after the first write hit the broken pipe"
    else
        fail "calls were: $(cat "$calls")"
    fi
    : >"$calls"
    (
        gh() { stub_gh_token "$@" && return 0; echo "gh $*" >>"$calls"; }
        release_tree_delete_ref() { echo "delete $3" >>"$calls"; }
        e2e_github_stop_run "$REPO" e2e/20261007-120000-ab12 "" "" 2>/dev/null
    )
    if [ ! -s "$calls" ]; then
        pass "a finished, unpushed run needs neither call"
    else
        fail "calls were: $(cat "$calls")"
    fi
    : >"$calls"
    (
        gh() { stub_gh_token "$@" && return 0; echo "gh $*" >>"$calls"; }
        release_tree_delete_ref() { echo "delete $3" >>"$calls"; }
        e2e_github_stop_run "$REPO" e2e/20261007-120000-ab12 4242 1 1 2>/dev/null
    )
    if [ ! -s "$calls" ]; then
        pass "a detached driver neither cancels the run nor deletes its branch"
    else
        fail "calls were: $(cat "$calls")"
    fi
}

# shellcheck disable=SC2317 # the stub is called by the function under test
test_the_push_goes_through_the_mirror_door() {
    echo "test: e2e_github_push hands only a run branch to release_tree_push"
    local calls="$SANDBOX/push-calls" out
    : >"$calls"
    (
        release_tree_push() { echo "$*" >>"$calls"; }
        e2e_github_push "$REPO" abc123 main 2>/dev/null
        e2e_github_push "$REPO" abc123 e2e/20261007-120000-ab12
    )
    if [ "$(cat "$calls")" = "$REPO $E2E_GITHUB_REMOTE abc123 refs/heads/e2e/20261007-120000-ab12" ]; then
        pass "only the e2e run branch reached the mirror's door"
    else
        fail "push calls were: $(cat "$calls")"
    fi
    if out="$(
        release_tree_push() { echo "mirror push refused (scan): planted" >&2; return 1; }
        e2e_github_push "$REPO" abc123 e2e/20261007-120000-ab12 2>&1
    )"; then
        fail "a refused push reported success"
    elif [[ "$out" == *"mirror push refused (scan)"* ]]; then
        pass "a refusal fails the push and surfaces its reason"
    else
        fail "a refusal was swallowed: $out"
    fi
}

# shellcheck disable=SC2317 # the stubs are called by e2e_github_sweep
test_the_sweep_removes_only_old_finished_run_branches() {
    echo "test: the sweep deletes e2e run branches over a day old whose runs finished, and nothing else"
    local deletes="$SANDBOX/deletes"
    : >"$deletes"
    (
        e2e_github_now() { e2e_github_branch_started e2e/20261008-120000-ffff; }
        # shellcheck disable=SC2032 # a subshell stub, never reached through xargs
        git() {
            case "$*" in
                *ls-remote*)
                    printf 'a\trefs/heads/main\n'
                    printf 'b\trefs/heads/rc/0.30.0\n'
                    printf 'c\trefs/heads/e2e/20261006-090000-aaaa\n'
                    printf 'd\trefs/heads/e2e/20261006-100000-bbbb\n'
                    printf 'e\trefs/heads/e2e/20261008-110000-cccc\n'
                    printf 'f\trefs/heads/e2e/not-a-run\n'
                    ;;
            esac
        }
        release_tree_delete_ref() { echo "$*" >>"$deletes"; }
        gh() { stub_gh_token "$@" && return 0;
            case "$*" in
                *20261006-090000-aaaa*) echo 0 ;;
                *20261006-100000-bbbb*) echo 1 ;;
                *) echo "" ;;
            esac
        }
        e2e_github_sweep "$REPO" >/dev/null
    )
    if [ "$(grep -c . "$deletes")" = 1 ] && grep -q "e2e/20261006-090000-aaaa" "$deletes"; then
        pass "only the old, finished e2e run branch was deleted"
    else
        fail "deletes were: $(cat "$deletes")"
    fi
}

# handoff_outcome <unavailable-reason> <suite> [args]: run the hand-off with
# exec and the precondition check stubbed. Prints "github <suite> <args>" when
# it handed over, or "local <args> env=<LUCIDOS_E2E_LOCAL>" when it stayed.
# shellcheck disable=SC2317 # exec and the reason check are shadowed to observe the hand-off
handoff_outcome() {
    local stub_reason="$1"
    shift
    (
        exec() { shift; echo "github $*"; exit 0; }
        e2e_github_unavailable_reason() { printf '%s' "$stub_reason"; }
        e2e_github_handoff "$@"
        echo "local ${E2E_ARGS[*]-} env=${LUCIDOS_E2E_LOCAL:-}"
    ) 2>&1
}

expect_outcome() { # <what> <expected glob> <actual>
    # shellcheck disable=SC2053 # $2 is a glob on purpose
    if [[ "$3" == $2 ]]; then pass "$1"; else fail "$1: got '$3'"; fi
}

test_the_handoff_defaults_to_github() {
    echo "test: e2e_github_handoff hands over by default, keeping every other argument"
    expect_outcome "a bare run goes to GitHub" "*running on GitHub*github all" "$(handoff_outcome "" all)"
    expect_outcome "flags ride along" "*running on GitHub*github browser --no-webkit -- --workers 2" \
        "$(handoff_outcome "" browser --no-webkit -- --workers 2)"
    expect_outcome "--github is stripped" "*running on GitHub*github api -f health" "$(handoff_outcome "" api --github -f health)"
    expect_outcome "--local after -- belongs to Playwright" "*running on GitHub*github browser -- --local" \
        "$(handoff_outcome "" browser -- --local)"
}

test_help_starts_nothing() {
    echo "test: a help request prints the script's own header and starts no run, here or on GitHub"
    local suite out
    for suite in all api browser wasm embedder; do
        expect_outcome "$suite --help prints the header" "*e2e_github_test.sh*" "$(handoff_outcome "" "$suite" --help)"
        for out in "$(handoff_outcome "" "$suite" --help)" \
            "$(handoff_outcome "" "$suite" --local -f health --help)" \
            "$(LUCIDOS_E2E_LOCAL=1 handoff_outcome "" "$suite" --help)"; do
            [[ "$out" != *"running on"* && "$out" != *"github $suite"* && "$out" != *env=1* ]] ||
                fail "$suite --help started a run: $out"
        done
    done
    expect_outcome "api -h is a help request" "*e2e_github_test.sh*" "$(handoff_outcome "" api -h)"
    expect_outcome "browser -h still means headed" "*local --no-webkit -h -f a.spec.ts env=1" \
        "$(handoff_outcome "" browser -h -f a.spec.ts)"
    expect_outcome "--help after -- belongs to Playwright" "*running on GitHub*github browser -- --help" \
        "$(handoff_outcome "" browser -- --help)"

    # Copies outside any repository, with every tool a run needs stubbed: a
    # script that ignores --help fails here instead of starting a real run.
    local tree="$SANDBOX/help-tree" script tool rc
    mkdir -p "$tree/bin" "$tree/home"
    cp -R "$SCRIPT_DIR/.." "$tree/scripts"
    for tool in git gh cargo docker node npm npx curl psql; do
        printf '#!/bin/sh\necho "stub ran: %s" >&2\nexit 97\n' "$tool" >"$tree/bin/$tool"
        chmod +x "$tree/bin/$tool"
    done
    for script in e2e.sh e2e-api.sh e2e-browser.sh e2e-wasm.sh e2e-embedder.sh "e2e-github.sh api" "e2e-github.sh confinement"; do
        rc=0
        # shellcheck disable=SC2086 # the suite is its own word on purpose
        out="$(HOME="$tree/home" PATH="$tree/bin:$PATH" "$tree/scripts/"$script --help 2>&1)" || rc=$?
        if [ "$rc" -eq 0 ] && [[ "$out" == *"./scripts/${script%% *}"* && "$out" != *"stub ran"* ]]; then
            pass "$script --help exits 0 with its usage"
        else
            fail "$script --help: exit $rc, '${out:0:160}'"
        fi
    done
}

# shellcheck disable=SC2030,SC2031 # each export is scoped to its own $(...) on purpose
test_the_handoff_stays_local_when_asked_or_inherited() {
    echo "test: --local, a local-only flag, or an inherited LUCIDOS_E2E_LOCAL keeps the run here"
    expect_outcome "--local stays, minus the flag, and exports the mark" "local -f health env=1" \
        "$(handoff_outcome "" api --local -f health)"
    local flag
    for flag in "${E2E_GITHUB_LOCAL_ONLY_FLAGS[@]}"; do
        expect_outcome "$flag stays local" "*local --no-webkit $flag -f chat.spec.ts env=1" \
            "$(handoff_outcome "" browser "$flag" -f chat.spec.ts)"
    done
    expect_outcome "cargo args to wasm stay local" "local -- --nocapture env=1" \
        "$(handoff_outcome "" wasm -- --nocapture)"
    expect_outcome "a bare embedder run goes to GitHub" "*running on GitHub*github embedder" \
        "$(handoff_outcome "" embedder)"
    expect_outcome "LUCIDOS_E2E_PACKAGED stays local and says why" "*LUCIDOS_E2E_PACKAGED is set*local  env=1" \
        "$(export LUCIDOS_E2E_PACKAGED=1; handoff_outcome "" all)"
    expect_outcome "a screenshot switch stays local" "*THREAD_SHOTS is set*local --no-webkit -f thread-shots-all.spec.ts env=1" \
        "$(export THREAD_SHOTS=1; handoff_outcome "" browser -f thread-shots-all.spec.ts)"
    expect_outcome "a switch set to 0 is off" "*running on GitHub*github api" \
        "$(export LUCIDOS_E2E_DEBUG=0; handoff_outcome "" api)"
    expect_outcome "--github with a local-only variable is refused" "*contradict*" \
        "$(export LUCIDOS_E2E_PACKAGED=1; handoff_outcome "" all --github)"
    expect_outcome "an inherited mark wins even over --github" "local -f chat.spec.ts env=1" \
        "$(LUCIDOS_E2E_LOCAL=1 handoff_outcome "" browser --github -f chat.spec.ts)"
    expect_outcome "--github with --local is refused" "*contradict*" \
        "$(handoff_outcome "" browser --github --local)"
}

test_the_handoff_falls_back_only_without_github() {
    echo "test: an unmet precondition runs here and says why, unless --github insists"
    expect_outcome "the fallback names its reason" "*running on this host: the tree is dirty*local  env=1" \
        "$(handoff_outcome "the tree is dirty" api)"
    expect_outcome "--github hands over so the driver refuses loudly" "*running on GitHub*github api -f x" \
        "$(handoff_outcome "the tree is dirty" api --github -f x)"
}

# shellcheck disable=SC2030,SC2031 # each export is scoped to its own $(...) on purpose
test_an_agent_sandbox_runs_locally_like_any_host() {
    echo "test: inside an agent sandbox a local run stays local, as anywhere else"
    expect_outcome "--local runs here" "*local -f health*env=1" \
        "$(export LUCIDOS_AGENT_SANDBOXED=1; handoff_outcome "" api --local -f health)"
    expect_outcome "a fallback runs here and says why" "*running on this host: the tree is dirty*local  env=1" \
        "$(export LUCIDOS_AGENT_SANDBOXED=1; handoff_outcome "the tree is dirty" api)"
}

# lean_outcome <suite> [args]: the hand-off with exec stubbed and no engine
# profile chosen by the caller, unless LEAN_KEEP_DEBUG keeps LUCIDOS_E2E_DEBUG.
# LEAN_REASON stubs the precondition check. A filtered run needs it non-empty to
# stay here, since an eligible one runs its leg as a child. Prints "github
# <args>", or "local <args> debug=<LUCIDOS_E2E_DEBUG or unset>".
# shellcheck disable=SC2317,SC2031 # exec and the reason check are shadowed; each subshell owns its env
lean_outcome() {
    (
        unset RELEASE
        [ -n "${LEAN_KEEP_DEBUG:-}" ] || unset LUCIDOS_E2E_DEBUG
        exec() { shift; echo "github $*"; exit 0; }
        e2e_github_unavailable_reason() { printf '%s' "${LEAN_REASON:-}"; }
        e2e_github_handoff "$@"
        echo "local ${E2E_ARGS[*]-} debug=${LUCIDOS_E2E_DEBUG-unset}"
    ) 2>/dev/null
}

test_a_filtered_run_stays_here_and_runs_lean() {
    echo "test: a filtered run stays on this host, on a debug engine, without mobile-webkit"
    expect_outcome "-f stays, with --no-webkit and a debug engine" "local --no-webkit -f a.spec.ts debug=1" \
        "$(LEAN_REASON="no gh" lean_outcome browser -f a.spec.ts)"
    local tail
    for tail in "--grep x" "-g x" "--grep=x" "--grep-invert x" "chat"; do
        # shellcheck disable=SC2086 # the tail splits into its words on purpose
        expect_outcome "-- $tail is a filter" "local --no-webkit -- $tail debug=1" "$(LEAN_REASON="no gh" lean_outcome browser -- $tail)"
    done
    expect_outcome "a positional spec before -- is a filter" "local --no-webkit chat.spec.ts debug=1" \
        "$(LEAN_REASON="no gh" lean_outcome browser chat.spec.ts)"
    expect_outcome "--webkit keeps WebKit and the release engine" "local --webkit -f a-mobile.spec.ts debug=unset" \
        "$(LEAN_REASON="no gh" lean_outcome browser --webkit -f a-mobile.spec.ts)"
    expect_outcome "a --project keeps the release engine" "local -- --project mobile-webkit -g x debug=unset" \
        "$(LEAN_REASON="no gh" lean_outcome browser -- --project mobile-webkit -g x)"
    expect_outcome "a filtered API run stays, on a debug engine" "local -f health debug=1" \
        "$(LEAN_REASON="no gh" lean_outcome api -f health)"
    expect_outcome "an explicit LUCIDOS_E2E_DEBUG=0 keeps the release engine" "local --no-webkit -f a.spec.ts debug=0" \
        "$(LEAN_REASON="no gh" LEAN_KEEP_DEBUG=1 LUCIDOS_E2E_DEBUG=0 lean_outcome browser -f a.spec.ts)"
}

# busy_outcome <leg-exit> <unavailable-reason> <suite> [args]: the hand-off of an
# eligible run with the local leg and exec stubbed. The leg prints what it saw
# and exits <leg-exit>. The head moves while the leg runs. Prints the leg line,
# then "github <args>" if the run was handed over, "exit <rc>" if the hand-off
# ended the process with the leg's own verdict, or "local ..." if it returned.
# shellcheck disable=SC2317,SC2031 # the seams are shadowed; each subshell owns its env
busy_outcome() {
    local leg_rc="$1" stub_reason="$2"
    shift 2
    (
        unset RELEASE
        head_file="$SANDBOX/busy-head"
        echo "aaa111" >"$head_file"
        exec() { shift; echo "github $* debug=${LUCIDOS_E2E_DEBUG-unset}"; command exit 0; }
        exit() { echo "exit $1"; command exit "$1"; }
        e2e_github_unavailable_reason() { printf '%s' "$stub_reason"; }
        e2e_github_repo_head() { cat "$head_file"; }
        e2e_github_run_local_leg() {
            (
                while [ "$1" != -- ]; do export "${1?}"; shift; done
                shift
                echo "leg args=$* local=${LUCIDOS_E2E_LOCAL-} mem=${LUCIDOS_BUILD_MEMORY_WAIT_SECS-} load=${HOST_LOAD_MAX_WAIT_SECS-} resumes=${LUCIDOS_E2E_MEMORY_RESUMES-} debug=${LUCIDOS_E2E_DEBUG-unset}"
            )
            echo "bbb222" >"$head_file"
            return "$leg_rc"
        }
        e2e_github_handoff "$@"
        echo "local ${E2E_ARGS[*]-} env=${LUCIDOS_E2E_LOCAL:-}"
    ) 2>/dev/null
}

test_an_eligible_run_never_waits_on_a_busy_host() {
    echo "test: an eligible filtered run runs its local leg with every wait at zero"
    expect_outcome "the leg sees every zero-wait variable and the lean shape" \
        "leg args=--no-webkit -f a.spec.ts local=1 mem=0 load=0 resumes=0 debug=1*" \
        "$(busy_outcome 0 "" browser -f a.spec.ts)"
    expect_outcome "the GitHub leg never sees the local-only debug variable" "*debug=unset" \
        "$(busy_outcome "$HOST_MEMORY_STOP_EXIT" "" browser -f a.spec.ts)"
    local rc
    for rc in "$HOST_MEMORY_STOP_EXIT" "$HOST_MEMORY_BUILD_REFUSED_EXIT" "$HOST_LOAD_SATURATED_EXIT" "$E2E_LOCK_BUSY_EXIT"; do
        expect_outcome "exit $rc hands the same selection to GitHub at the recorded head" \
            "leg*github browser --commit aaa111 --no-webkit -f a.spec.ts debug=unset" \
            "$(busy_outcome "$rc" "" browser -f a.spec.ts)"
    done
    expect_outcome "a filtered API run hands over too, with no mobile flag" "leg*github api --commit aaa111 -f health debug=unset" \
        "$(busy_outcome "$HOST_MEMORY_STOP_EXIT" "" api -f health)"
    expect_outcome "a Playwright filter keeps its arguments after --" \
        "leg*github browser --commit aaa111 --no-webkit -- --grep x debug=unset" \
        "$(busy_outcome "$HOST_LOAD_SATURATED_EXIT" "" browser -- --grep x)"
    expect_outcome "the hand-off says why on one line" "*host busy (memory stop, exit $HOST_MEMORY_STOP_EXIT): sending this selection to GitHub at aaa111*" \
        "$( (
            unset RELEASE
            exec() { shift; command exit 0; }
            e2e_github_unavailable_reason() { :; }
            e2e_github_repo_head() { echo aaa111; }
            e2e_github_run_local_leg() { return "$HOST_MEMORY_STOP_EXIT"; }
            e2e_github_handoff browser -f a.spec.ts
        ) 2>&1 )"
}

test_a_real_verdict_is_never_retried_on_github() {
    echo "test: a pass or a failing test is the run's own verdict, never a GitHub rerun"
    expect_outcome "exit 0 passes through" "leg*exit 0" "$(busy_outcome 0 "" browser -f a.spec.ts)"
    expect_outcome "exit 1 fails through" "leg*exit 1" "$(busy_outcome 1 "" browser -f a.spec.ts)"
    expect_outcome "exit 76 (no verdict) is not a busy host" "leg*exit 76" "$(busy_outcome 76 "" browser -f a.spec.ts)"
    expect_outcome "exit 130 (interrupted) is not a busy host" "leg*exit 130" "$(busy_outcome 130 "" browser -f a.spec.ts)"
}

# shellcheck disable=SC2031 # each export is scoped to its own $(...) on purpose
test_a_pinned_run_keeps_its_waits() {
    echo "test: --local, a local-only flag or variable and an inherited mark run in-process, with today's waits"
    local out
    for out in "$(busy_outcome 71 "" browser --local -f a.spec.ts)" \
        "$(busy_outcome 71 "" browser --headed -f a.spec.ts)" \
        "$(export THREAD_SHOTS=1; busy_outcome 71 "" browser -f a.spec.ts)" \
        "$(export LUCIDOS_E2E_DEBUG=1; busy_outcome 71 "" api -f health)" \
        "$(LUCIDOS_E2E_LOCAL=1 busy_outcome 71 "" browser -f a.spec.ts)"; do
        expect_outcome "no child and no GitHub run" "local *env=1" "$out"
        [[ "$out" != *leg* && "$out" != *github* ]] || fail "a pinned run left the process: $out"
    done
}

test_a_project_pins_the_run_here() {
    echo "test: a Playwright --project keeps the run in-process, since GitHub mode refuses it"
    local out
    out="$(busy_outcome 71 "" browser -f a.spec.ts -- --project mobile)"
    expect_outcome "no child and no GitHub run" "local -f a.spec.ts -- --project mobile env=1" "$out"
    out="$(busy_outcome 71 "" browser -f a.spec.ts -- --project=mobile)"
    expect_outcome "the --project=name form too" "local -f a.spec.ts -- --project=mobile env=1" "$out"
}

test_the_local_leg_seam_reruns_the_script_with_the_leg_environment() {
    echo "test: the real seam execs this script with the NAME=value environment and the arguments intact"
    local fake="$SANDBOX/fake-e2e.sh" out rc
    # shellcheck disable=SC2016 # the fake script expands these when it runs
    printf '#!/bin/bash\necho "fake A=${A-} B=${B-} args=$#:$*"\nexit 75\n' >"$fake"
    chmod +x "$fake"
    out="$(E2E_LIB="$SCRIPT_DIR/e2e_github.sh" bash -c \
        'source "$E2E_LIB"; e2e_github_run_local_leg A=1 B=two -- -f "a b.spec.ts" -- --grep q' "$fake")"
    rc=$?
    expect_outcome "the leg sees its environment and every argument" "fake A=1 B=two args=5:-f a b.spec.ts -- --grep q" "$out"
    expect_outcome "the leg's exit code comes back" "75" "$rc"
}

test_an_unreachable_github_keeps_its_waits() {
    echo "test: a dirty tree or a missing remote cannot hand off, so the run waits as before"
    local out
    out="$(busy_outcome 71 "the tree is dirty" browser -f a.spec.ts)"
    expect_outcome "no child and no GitHub run" "local --no-webkit -f a.spec.ts env=1" "$out"
}

test_an_unfiltered_run_still_goes_to_github() {
    echo "test: a whole suite goes to GitHub, whatever flags it carries"
    local args
    for args in "browser" "browser --webkit" "browser --no-webkit" "browser -- --workers 2" \
        "browser -- --project mobile" "api -- --nocapture" "all --no-webkit"; do
        # shellcheck disable=SC2086 # the case splits into its words on purpose
        expect_outcome "$args goes to GitHub" "github $args" "$(lean_outcome $args)"
    done
    expect_outcome "--github sends a filtered run to GitHub" "github browser -f a.spec.ts" \
        "$(lean_outcome browser --github -f a.spec.ts)"
}

# shellcheck disable=SC2317,SC2329 # gh is shadowed so the check never depends on this host
test_the_unavailable_reason_names_each_precondition() {
    echo "test: e2e_github_unavailable_reason names each unmet precondition, and nothing when all hold"
    local repo="$SANDBOX/maintainer" out
    git init -q "$repo"
    mkdir -p "$repo/scripts/lib"
    echo "# stand-in" >"$repo/scripts/lib/release_tree.sh"
    git -C "$repo" add -A
    git -C "$repo" -c user.email=dev@example.com -c user.name=Dev commit -qm init
    gh() { stub_gh_token "$@" && return 0; :; }

    expect_outcome "a mirror checkout lacks the release libraries" "*release_tree.sh*" \
        "$(e2e_github_unavailable_reason "$REPO")"
    expect_outcome "a missing remote is named" "*'lucidos' remote*" "$(e2e_github_unavailable_reason "$repo")"
    git -C "$repo" remote add lucidos https://example.invalid/mirror.git
    out="$(e2e_github_unavailable_reason "$repo")"
    if [ -z "$out" ]; then pass "a clean maintainer checkout can use GitHub"; else fail "refused with: $out"; fi
    expect_outcome "a gh that names no account is named" "*GH_ACCOUNT_GITHUB_COM*" \
        "$(GH_TOKEN='' GH_ACCOUNT_GITHUB_COM='' e2e_github_unavailable_reason "$repo")"
    out="$(GH_TOKEN='' GH_ACCOUNT_GITHUB_COM=maintainer e2e_github_unavailable_reason "$repo")"
    if [ -z "$out" ]; then pass "a named account is enough"; else fail "refused with: $out"; fi
    echo "scratch" >"$repo/untracked.txt"
    expect_outcome "a dirty tree is named" "*uncommitted*" "$(e2e_github_unavailable_reason "$repo")"
    out="$(e2e_github_unavailable_reason "$repo" "$(git -C "$repo" rev-parse HEAD)")"
    if [ -z "$out" ]; then pass "a named commit ignores the dirty tree beside it"; else fail "refused with: $out"; fi
    expect_outcome "a commit that does not resolve is named" "*names no commit*" \
        "$(e2e_github_unavailable_reason "$repo" 0000000000000000000000000000000000000000)"
    unset -f gh
}

# shellcheck disable=SC2317,SC2329 # the reason is stubbed so only the advice is tested
test_the_preflight_offers_local_only_where_it_exists() {
    echo "test: a refused preflight offers --local only to a suite that has it"
    local out
    out="$(
        e2e_github_unavailable_reason() { echo "the gh CLI is not installed"; }
        e2e_github_preflight "$REPO" "" 2>&1
    )"
    expect_outcome "an ordinary suite is told about --local" "*run the suite with --local*" "$out"
    out="$(
        e2e_github_unavailable_reason() { echo "the gh CLI is not installed"; }
        e2e_github_preflight "$REPO" "" no-local 2>&1
    )"
    expect_outcome "a suite without a local run says so" "*has no local fallback*" "$out"
    case "$out" in
        *--local*) fail "a suite without a local run was told to pass --local" ;;
        *) pass "a suite without a local run is never told to pass --local" ;;
    esac
}

# Since the gh guard blocks a bare call, every main check reported "no run
# started" for a run that had started. The lookup must say what gh said.
test_the_run_lookup_reports_what_gh_said() {
    echo "test: a run lookup that gh refuses names gh's error, not a run that never started"
    local out
    out="$(
        gh() { stub_gh_token "$@" && return 0; echo "HTTP 401: Bad credentials" >&2; return 1; }
        sleep() { :; }
        E2E_GITHUB_START_WAIT_SECS=10 e2e_github_find_run e2e/20261031-000000-ab12 deadbeef 2>&1
    )"
    expect_outcome "the refusal carries gh's words" "*HTTP 401: Bad credentials*" "$out"
}

test_the_main_check_selection_has_no_fallback() {
    echo "test: main-check needs --commit, and an unmet precondition is no verdict"
    local driver="$SCRIPT_DIR/../e2e-github.sh" rc out
    out="$("$driver" main-check 2>&1)"; rc=$?
    if [ "$rc" = 1 ] && [[ "$out" == *"pass --commit"* ]]; then
        pass "main-check without --commit is a usage error"
    else
        fail "rc=$rc: $out"
    fi
    out="$("$driver" main-check --commit 2>&1)"; rc=$?
    if [ "$rc" = 1 ] && [[ "$out" == *"--commit needs a commit"* ]]; then
        pass "--commit with no value is a usage error"
    else
        fail "rc=$rc: $out"
    fi
    # A commit nobody has fails the preflight, before anything is built or pushed.
    out="$("$driver" main-check --commit 0000000000000000000000000000000000000000 2>&1)"; rc=$?
    if [ "$rc" = "$E2E_GITHUB_NO_VERDICT_EXIT" ] && [[ "$out" == *"GitHub mode cannot run"* ]]; then
        pass "an unmet precondition exits 76, with no local fallback"
    else
        fail "rc=$rc: $out"
    fi
    out="$("$driver" api --commit 0000000000000000000000000000000000000000 2>&1)"; rc=$?
    if [ "$rc" = 1 ]; then
        pass "any other selection keeps exit 1 for an unmet precondition"
    else
        fail "rc=$rc: $out"
    fi
}

test_attach_takes_a_run_and_its_branch_for_the_main_check_only() {
    echo "test: --attach needs main-check, a run URL and its run branch"
    local driver="$SCRIPT_DIR/../e2e-github.sh" rc out sha=0000000000000000000000000000000000000000
    local url="https://github.com/lucidos-dev/lucidos/actions/runs/4242"
    out="$("$driver" api --commit "$sha" --attach "$url" --branch e2e/20261007-120000-ab12 2>&1)"; rc=$?
    if [ "$rc" = 1 ] && [[ "$out" == *"they need main-check"* ]]; then
        pass "another selection refuses --attach"
    else
        fail "rc=$rc: $out"
    fi
    out="$("$driver" main-check --commit "$sha" --attach "$url" --branch main 2>&1)"; rc=$?
    if [ "$rc" = "$E2E_GITHUB_NO_VERDICT_EXIT" ] && [[ "$out" == *"e2e/<run-id> branch"* ]]; then
        pass "a branch that is not a run branch is no verdict"
    else
        fail "rc=$rc: $out"
    fi
    out="$("$driver" main-check --commit "$sha" --attach not-a-run --branch e2e/20261007-120000-ab12 2>&1)"; rc=$?
    if [ "$rc" = "$E2E_GITHUB_NO_VERDICT_EXIT" ] && [[ "$out" == *"needs a run URL"* ]]; then
        pass "a run that names no run id is no verdict"
    else
        fail "rc=$rc: $out"
    fi
}

test_dispatch_only_leaves_the_run_for_settlement() {
    echo "test: dispatch-only pushes and links a run without settling or deleting it"
    local box="$SANDBOX/dispatch" branch="e2e/20261007-120000-ab12" out rc
    mkdir -p "$box/scripts/lib/bin"
    cp "$SCRIPT_DIR/../e2e-github.sh" "$box/scripts/"
    cp "$SCRIPT_DIR/"*.sh "$box/scripts/lib/"
    cat >>"$box/scripts/lib/prune_old_entries.sh" <<'STUB'
github_auth() { return 0; }
e2e_github_preflight() { return 0; }
e2e_github_split_specs() { echo 'remote fixture.spec.ts'; }
e2e_github_build_commit() { echo 'stripped-source-commit'; }
e2e_github_sweep() { echo 'sweep ran'; }
e2e_github_push() { echo "push $2 $3" >&2; }
e2e_github_find_run() {
    [[ "$1" == "e2e/20261007-120000-ab12" && "$2" == stripped-source-commit ]] || return 1
    echo 4242
}
e2e_github_settle_run() { echo 'unexpected settle'; }
e2e_github_delete_branch() { echo 'unexpected delete'; }
STUB
    out="$(bash "$box/scripts/e2e-github.sh" main-check --commit HEAD --dispatch-only --branch "$branch" 2>&1)"
    rc=$?
    if [ "$rc" -eq 0 ] && [[ "$out" == *"push stripped-source-commit $branch"* ]] &&
        [[ "$out" == *"$E2E_GITHUB_LINKED_MARK$(e2e_github_run_url 4242) $branch"* ]] &&
        [[ "$out" != *unexpected* && "$out" != *"sweep ran"* ]]; then
        pass "the linked run and its branch survive dispatch"
    else
        fail "rc=$rc: $out"
    fi
    out="$(bash "$box/scripts/e2e-github.sh" main-check --commit HEAD --attach "$(e2e_github_run_url 4242)" --branch "$branch" 2>&1)"
    if [ "$(printf '%s\n' "$out" | grep -cx 'sweep ran')" -eq 1 ]; then
        pass "an interactive invocation still sweeps once"
    else
        fail "interactive sweep: $out"
    fi
}

test_dispatch_only_succeeds_in_a_read_only_repo() {
    echo "test: dispatch-only builds and pushes without writing to the repo or its .git/objects"
    local box="$SANDBOX/ro:dispatch" mirror="$SANDBOX/ro-mirror.git"
    local branch="e2e/20261007-120000-ab12" out rc
    mkdir -p "$box/scripts/lib/bin" "$box/docs/plans" "$box/src"
    git init -q "$box"
    git -C "$box" config user.email "dev@example.com"
    git -C "$box" config user.name "A Developer"
    git init -q --bare "$mirror"
    git -C "$box" remote add "$E2E_GITHUB_REMOTE" "$mirror"
    cp "$SCRIPT_DIR/../e2e-github.sh" "$box/scripts/"
    cp "$SCRIPT_DIR/"*.sh "$box/scripts/lib/"
    rm -f "$box/scripts/lib/"*_test.sh
    cat >>"$box/scripts/lib/prune_old_entries.sh" <<'STUB'
github_auth() { return 0; }
e2e_github_preflight() { return 0; }
e2e_github_split_specs() { echo 'remote fixture.spec.ts'; }
e2e_github_sweep() { :; }
e2e_github_find_run() { echo 4242; }
STUB
    echo "plan notes" >"$box/docs/plans/a-plan.md"
    echo "machine notes" >"$box/WORKSPACES.md"
    echo "fn main() {}" >"$box/src/main.rs"
    git -C "$box" add -A
    git -C "$box" commit -qm "initial commit"

    chmod -R a-w "$box"
    out="$(bash "$box/scripts/e2e-github.sh" main-check --commit HEAD --dispatch-only --branch "$branch" 2>&1)"
    rc=$?
    chmod -R u+w "$box"

    if [ "$rc" -ne 0 ] && ! git -C "$mirror" show-ref --verify --quiet "refs/heads/$branch"; then
        pass "an ungated read-only repo refuses to push instead of leaving the mirror ungated"
    else
        fail "ungated read-only repo should fail closed: rc=$rc: $out"
    fi

    release_mirror_gate "$box" "$E2E_GITHUB_REMOTE"
    chmod -R a-w "$box"
    out="$(bash "$box/scripts/e2e-github.sh" main-check --commit HEAD --dispatch-only --branch "$branch" 2>&1)"
    rc=$?
    chmod -R u+w "$box"

    if [ "$rc" -eq 0 ] &&
        [[ "$out" == *"$E2E_GITHUB_LINKED_MARK$(e2e_github_run_url 4242) $branch"* ]] &&
        [[ "$out" != *config.lock* ]] &&
        [[ "$out" != *"Permission denied"* ]] &&
        [[ "$out" != *"Operation not permitted"* ]] &&
        [ ! -e "$box/test-results" ] &&
        git -C "$mirror" cat-file -e "refs/heads/$branch:$E2E_GITHUB_REQUEST_PATH" 2>/dev/null &&
        ! git -C "$mirror" cat-file -e "refs/heads/$branch:docs/plans/a-plan.md" 2>/dev/null; then
        pass "gated read-only repo with colon path dispatched and pushed without touching .git or test-results"
    else
        fail "rc=$rc: $out"
    fi
}

# A fake download: the plan, then one directory per shard.
fake_shard() { # <dir> <id> <rc|-> <log text>
    mkdir -p "$1/e2e-out-$2"
    printf '%s\n' "$4" >"$1/e2e-out-$2/$2.log"
    [ "$3" = - ] || echo "$3" >"$1/e2e-out-$2/$2.rc"
}

PW_PASS_LOG="Running 3 tests using 1 worker
  3 passed (10s)"
PW_FAIL_LOG="Running 3 tests using 1 worker
  1 failed
  2 passed (10s)"

test_the_report_matches_the_local_tally_and_exit_codes() {
    echo "test: e2e_github_report tallies like a local run and returns the first failing phase"
    local d="$SANDBOX/report-green" out rc
    mkdir -p "$d/e2e-plan"
    printf '%s\n' "api api - 1 1" "chromium-1-2 browser chromium 1 2" "chromium-2-2 browser chromium 2 2" >"$d/e2e-plan/entries"
    fake_shard "$d" api 0 "test result: ok. 12 passed"
    fake_shard "$d" chromium-1-2 0 "$PW_PASS_LOG"
    fake_shard "$d" chromium-2-2 0 "$PW_PASS_LOG"
    out="$(e2e_github_report "$d" 2>&1)"; rc=$?
    if [ "$rc" = 0 ] && [[ "$out" == *"── chromium total: 6 tests over 2 invocation(s) ──"* ]]; then
        pass "a green run adds the shards up and exits 0"
    else
        fail "green run rc=$rc: $out"
    fi

    d="$SANDBOX/report-red"
    mkdir -p "$d/e2e-plan"
    printf '%s\n' "api api - 1 1" "chromium-1-1 browser chromium 1 1" >"$d/e2e-plan/entries"
    fake_shard "$d" api 0 "test result: ok"
    fake_shard "$d" chromium-1-1 1 "$PW_FAIL_LOG"
    e2e_github_report "$d" >/dev/null 2>&1; rc=$?
    if [ "$rc" = 1 ]; then pass "a failed shard fails the run with its code"; else fail "red run rc=$rc"; fi

    d="$SANDBOX/report-missing"
    mkdir -p "$d/e2e-plan"
    printf '%s\n' "wasm wasm - 1 1" "mobile-webkit-1-2 browser mobile-webkit 1 2" "mobile-webkit-2-2 browser mobile-webkit 2 2" >"$d/e2e-plan/entries"
    fake_shard "$d" wasm 0 "test result: ok"
    fake_shard "$d" mobile-webkit-1-2 0 "$PW_PASS_LOG"
    e2e_github_report "$d" >/dev/null 2>&1; rc=$?
    if [ "$rc" = "$E2E_GITHUB_NO_VERDICT_EXIT" ]; then
        pass "a shard with no output is no verdict, never green"
    else
        fail "missing shard rc=$rc"
    fi

    d="$SANDBOX/report-noplan"
    mkdir -p "$d"
    e2e_github_report "$d" >/dev/null 2>&1; rc=$?
    if [ "$rc" = "$E2E_GITHUB_NO_VERDICT_EXIT" ]; then pass "no plan is no verdict"; else fail "no plan rc=$rc"; fi
}

test_the_report_lists_every_shard_verdict_with_its_reason() {
    echo "test: a red run records both reported and missing verdicts on Linux and macOS"
    local d="$SANDBOX/report-mixed" out rc nv="$E2E_GITHUB_NO_VERDICT_EXIT" rows
    mkdir -p "$d/e2e-plan"
    printf '%s\n' 'engine engine - 1 1' 'engine-macos engine - 1 1' 'scripts scripts - 1 1' \
        'chromium-1-3 browser chromium 1 3' 'chromium-2-3 browser chromium 2 3' \
        'chromium-3-3 browser chromium 3 3' 'mobile-webkit-1-2 browser mobile-webkit 1 2' \
        'mobile-webkit-2-2 browser mobile-webkit 2 2' >"$d/e2e-plan/entries"
    fake_shard "$d" engine 0 'ERROR: warm-up task apt failed in a diagnostic fixture'
    fake_shard "$d" scripts - 'shard produced a log but no exit code'
    fake_shard "$d" chromium-1-3 1 "$PW_FAIL_LOG"
    fake_shard "$d" chromium-3-3 0 "$PW_PASS_LOG"
    fake_shard "$d" mobile-webkit-1-2 "$E2E_WARM_FAILED_EXIT" 'ERROR: warm-up task apt failed (exit 1).'
    fake_shard "$d" mobile-webkit-2-2 "$HOST_MEMORY_BUILD_REFUSED_EXIT" 'build refused'

    out="$(e2e_github_report "$d" 2>&1)"; rc=$?
    rows="$(printf '%s\n' "$out" | awk 'after; /^── Shard verdicts ──$/ { after = 1 }' | LC_ALL=C sort)"
    if [ "$rc" = 1 ] && [ "$rows" = "$(printf '  %s\n' \
        'chromium-1-3 browser chromium fail 1 -' \
        "chromium-2-3 browser chromium no-verdict $nv missing-artifact" \
        'chromium-3-3 browser chromium pass 0 -' \
        'engine engine - pass 0 -' \
        "engine-macos engine - no-verdict $nv missing-artifact" \
        "mobile-webkit-1-2 browser mobile-webkit no-verdict $nv setup-failed:apt" \
        "mobile-webkit-2-2 browser mobile-webkit no-verdict $nv build-refused" \
        "scripts scripts - no-verdict $nv no-exit-code")" ] \
        && [[ "$out" == *'── Per-project exit codes ──'*'── Shard verdicts ──'* ]] \
        && [[ "$out" == *'ERROR: the chromium-2-3 shard uploaded no artifact'* ]] \
        && [[ "$out" == *'ERROR: the scripts shard has no usable exit code'* ]]; then
        pass 'each shard has one verdict row and missing evidence is diagnosed'
    else
        fail "rc=$rc: $out"
    fi
}

test_the_report_counts_the_engine_suite() {
    echo "test: the engine suite reports first, and its failure fails the run"
    local d="$SANDBOX/report-engine" out rc
    mkdir -p "$d/e2e-plan"
    printf '%s\n' "engine engine - 1 1" "api api - 1 1" >"$d/e2e-plan/entries"
    fake_shard "$d" engine 101 "test result: FAILED. 1 failed"
    fake_shard "$d" api 0 "test result: ok"
    out="$(e2e_github_report "$d" 2>&1)"; rc=$?
    if [ "$rc" = 101 ] && [[ "$out" == *"── engine exit code: 101 ──"* ]] \
        && [ "$(printf '%s\n' "$out" | grep -n '══ engine' | cut -d: -f1)" -lt "$(printf '%s\n' "$out" | grep -n '══ api' | cut -d: -f1)" ]; then
        pass "engine reports before api and fails the run with its code"
    else
        fail "rc=$rc: $out"
    fi
}

test_the_report_counts_the_frontend_suite() {
    echo "test: the frontend shard prints its log and fails the report"
    local d="$SANDBOX/report-frontend" out rc=0
    mkdir -p "$d/e2e-plan"
    echo 'frontend frontend - 1 1' >"$d/e2e-plan/entries"
    fake_shard "$d" frontend 1 "frontend typecheck failed"
    out="$(e2e_github_report "$d" 2>&1)" || rc=$?
    if [ "$rc" = 1 ] && [[ "$out" == *"── frontend exit code: 1 ──"* ]] \
        && [[ "$out" == *"frontend typecheck failed"* ]]; then
        pass "the report includes the frontend log and exit code"
    else
        fail "rc=$rc: $out"
    fi
}

test_a_refused_build_is_no_verdict_and_a_failure_outranks_it() {
    echo "test: a shard whose build the memory gate refused is no verdict, and a real failure still wins"
    local d="$SANDBOX/report-refused" out rc
    mkdir -p "$d/e2e-plan"
    printf '%s\n' "engine engine - 1 1" "api api - 1 1" >"$d/e2e-plan/entries"
    fake_shard "$d" engine "$HOST_MEMORY_BUILD_REFUSED_EXIT" "[build-memory-gate] the build never started"
    fake_shard "$d" api 0 "test result: ok"
    out="$(e2e_github_report "$d" 2>&1)"; rc=$?
    if [ "$rc" = "$E2E_GITHUB_NO_VERDICT_EXIT" ] && [[ "$out" == *"ERROR: the engine shard's build never started"* ]]; then
        pass "a refused engine build is no verdict, and says why"
    else
        fail "rc=$rc: $out"
    fi

    d="$SANDBOX/report-refused-red"
    mkdir -p "$d/e2e-plan"
    printf '%s\n' "engine engine - 1 1" "api api - 1 1" "chromium-1-1 browser chromium 1 1" >"$d/e2e-plan/entries"
    fake_shard "$d" engine "$HOST_MEMORY_BUILD_REFUSED_EXIT" "[build-memory-gate] the build never started"
    fake_shard "$d" api 0 "test result: ok"
    fake_shard "$d" chromium-1-1 1 "$PW_FAIL_LOG"
    e2e_github_report "$d" >/dev/null 2>&1; rc=$?
    if [ "$rc" = 1 ]; then pass "a later red phase outranks an earlier no verdict"; else fail "rc=$rc"; fi
}

test_a_failed_setup_is_no_verdict_and_a_failure_outranks_it() {
    echo "test: a shard whose warm-up failed is no verdict, names the task, and a real failure still wins"
    local d="$SANDBOX/report-setup" out rc
    mkdir -p "$d/e2e-plan"
    printf '%s\n' "chromium-1-2 browser chromium 1 2" "chromium-2-2 browser chromium 2 2" >"$d/e2e-plan/entries"
    fake_shard "$d" chromium-1-2 "$E2E_WARM_FAILED_EXIT" "ERROR: warm-up task apt failed (exit 1). Its log ends:"
    fake_shard "$d" chromium-2-2 0 "$PW_PASS_LOG"
    out="$(e2e_github_report "$d" 2>&1)"; rc=$?
    if [ "$rc" = "$E2E_GITHUB_NO_VERDICT_EXIT" ] && [[ "$out" == *"ERROR: the chromium-1-2 shard's apt setup failed"* ]]; then
        pass "a setup failure is no verdict, and names the shard and the task"
    else
        fail "rc=$rc: $out"
    fi

    fake_shard "$d" chromium-2-2 1 "$PW_FAIL_LOG"
    e2e_github_report "$d" >/dev/null 2>&1; rc=$?
    if [ "$rc" = 1 ]; then pass "a failing test in another shard keeps the run red"; else fail "rc=$rc"; fi

    fake_shard "$d" chromium-1-2 "$E2E_WARM_FAILED_EXIT" "no task named"
    rc="$(e2e_github_shard_rc "$d" chromium-1-2 2>&1 >/dev/null)"
    if [[ "$rc" == *"shard's warm-up setup failed"* ]]; then pass "a log with no task line still gives a message"; else fail "message: $rc"; fi
}

# shellcheck disable=SC2317,SC2329 # the wait, download, report, rerun and sleep are stubbed
test_a_run_with_no_verdict_is_rerun_once() {
    echo "test: the driver reruns a run with no verdict once, and never after a test failure"
    local calls="$SANDBOX/settle-calls" out
    rm -f "$calls.reran"
    settle_stubs() {
        : >"$calls"
        e2e_github_wait() { echo wait >>"$calls"; echo '{"status": "completed", "conclusion": "cancelled", "run_attempt": 1}'; }
        e2e_github_download() { echo download >>"$calls"; }
        e2e_github_rerun_failed() { echo "rerun $1 $2" >>"$calls"; return "${RERUN_RC:-0}"; }
    }

    out="$(
        settle_stubs
        e2e_github_report() { echo report >>"$calls"; return "$E2E_GITHUB_NO_VERDICT_EXIT"; }
        e2e_github_settle_run 4242 "$SANDBOX/settle-out" >/dev/null 2>&1; echo "$?:$E2E_GITHUB_SETTLE_RC"
        tr '\n' ' ' <"$calls"
    )"
    if [ "$out" = "0:$E2E_GITHUB_NO_VERDICT_EXIT
wait download report rerun 4242 1 wait download report " ]; then
        pass "a first miss reruns once, and a second miss stays no verdict"
    else
        fail "$out"
    fi

    out="$(
        settle_stubs
        e2e_github_report() { echo report >>"$calls"; return 1; }
        e2e_github_settle_run 4242 "$SANDBOX/settle-out" >/dev/null 2>&1; echo "$?:$E2E_GITHUB_SETTLE_RC"
        tr '\n' ' ' <"$calls"
    )"
    if [ "$out" = "0:1
wait download report " ]; then pass "a failed test is never rerun"; else fail "$out"; fi

    out="$(
        settle_stubs
        e2e_github_report() { [ -e "$calls.reran" ] && return 0; touch "$calls.reran"; return "$E2E_GITHUB_NO_VERDICT_EXIT"; }
        e2e_github_settle_run 4242 "$SANDBOX/settle-out" >/dev/null 2>&1; echo "$?:$E2E_GITHUB_SETTLE_RC"
    )"
    if [ "$out" = "0:0" ]; then pass "the rerun's verdict is the run's verdict"; else fail "$out"; fi

    out="$(
        settle_stubs
        RERUN_RC=1
        e2e_github_report() { echo report >>"$calls"; return "$E2E_GITHUB_NO_VERDICT_EXIT"; }
        e2e_github_settle_run 4242 "$SANDBOX/settle-out" >/dev/null 2>&1; echo "$?:$E2E_GITHUB_SETTLE_RC"
        tr '\n' ' ' <"$calls"
    )"
    if [ "$out" = "0:$E2E_GITHUB_NO_VERDICT_EXIT
wait download report rerun 4242 1 " ]; then
        pass "a rerun that gh refuses leaves the first miss as the verdict"
    else
        fail "$out"
    fi

    out="$(
        settle_stubs
        RERUN_RC=2
        e2e_github_report() { return "$E2E_GITHUB_NO_VERDICT_EXIT"; }
        e2e_github_settle_run 4242 "$SANDBOX/settle-out" >/dev/null 2>&1; echo "$?"
    )"
    if [ "$out" = "$E2E_GITHUB_NO_VERDICT_EXIT" ]; then
        pass "a rerun that never shows returns no verdict, so the caller cancels it"
    else
        fail "$out"
    fi

    rm -f "$calls.reran"
    out="$(
        settle_stubs
        e2e_github_report() { return "$E2E_GITHUB_NO_VERDICT_EXIT"; }
        e2e_github_download() { [ -e "$calls.reran" ] && return 1; touch "$calls.reran"; }
        e2e_github_settle_run 4242 "$SANDBOX/settle-out" >/dev/null 2>&1; echo "$?:${E2E_GITHUB_SETTLE_DOWNLOADED:-none}"
    )"
    rm -f "$calls.reran"
    if [ "$out" = "0:none" ]; then
        pass "a download that fails after the rerun leaves the output marked not downloaded"
    else
        fail "$out"
    fi

    out="$(
        settle_stubs
        set -o pipefail
        e2e_github_wait() { return "$E2E_GITHUB_NO_VERDICT_EXIT"; }
        e2e_github_settle_run 4242 "$SANDBOX/settle-out" >/dev/null 2>&1; echo "$?"
    )"
    if [ "$out" = "$E2E_GITHUB_NO_VERDICT_EXIT" ]; then pass "a wait that gave up is no verdict, with no rerun"; else fail "$out"; fi
}

# shellcheck disable=SC2317,SC2329 # gh, the run state and sleep are stubbed
test_a_rerun_starts_a_new_attempt_before_the_driver_waits() {
    echo "test: a rerun waits for the new attempt, so the old completed state is never read as the verdict"
    local calls="$SANDBOX/rerun-calls" polls="$SANDBOX/rerun-polls" rc
    : >"$calls"
    : >"$polls"
    (
        gh() { stub_gh_token "$@" && return 0; echo "gh $*" >>"$calls"; }
        e2e_github_run_state() {
            echo poll >>"$polls"
            if [ "$(wc -l <"$polls" | tr -d ' ')" -lt 3 ]; then
                echo '{"status": "completed", "run_attempt": 1}'
            else
                echo '{"status": "queued", "run_attempt": 2}'
            fi
        }
        sleep() { :; }
        e2e_github_rerun_failed 4242 1
    ) >/dev/null 2>&1
    rc=$?
    if [ "$rc" = 0 ] && grep -q -- "gh run rerun 4242 --failed --repo $E2E_GITHUB_REPO" "$calls" \
        && [ "$(wc -l <"$polls" | tr -d ' ')" = 3 ]; then
        pass "it reruns only the failed jobs, and polls until the attempt advances"
    else
        fail "rc=$rc calls: $(cat "$calls") polls: $(wc -l <"$polls")"
    fi

    (
        gh() { stub_gh_token "$@" && return 0; return 0; }
        e2e_github_run_state() { echo '{"status": "completed", "run_attempt": 1}'; }
        e2e_github_now() { cat "$SANDBOX/rerun-clock"; }
        echo 1000 >"$SANDBOX/rerun-clock"
        sleep() { echo $(($(cat "$SANDBOX/rerun-clock") + $1)) >"$SANDBOX/rerun-clock"; }
        E2E_GITHUB_RERUN_START_SECS=30 e2e_github_rerun_failed 4242 1
    ) >/dev/null 2>&1
    rc=$?
    if [ "$rc" = 2 ]; then pass "a rerun that never shows a new attempt returns 2"; else fail "rc=$rc"; fi

    (
        gh() { stub_gh_token "$@" && return 0; return 1; }
        e2e_github_rerun_failed 4242 1
    ) >/dev/null 2>&1
    rc=$?
    if [ "$rc" = 1 ]; then pass "a rerun gh refuses returns 1"; else fail "rc=$rc"; fi
}

test_a_rerun_report_reads_the_shards_of_both_attempts() {
    echo "test: the report after a rerun reads the shards of both attempts together"
    local d="$SANDBOX/report-rerun" rc
    mkdir -p "$d/e2e-plan"
    printf '%s\n' "chromium-1-2 browser chromium 1 2" "chromium-2-2 browser chromium 2 2" >"$d/e2e-plan/entries"
    fake_shard "$d" chromium-1-2 - "no output: the shard was cancelled"
    fake_shard "$d" chromium-2-2 0 "$PW_PASS_LOG"
    e2e_github_report "$d" >/dev/null 2>&1; rc=$?
    if [ "$rc" = "$E2E_GITHUB_NO_VERDICT_EXIT" ]; then pass "before the rerun, the cancelled shard is no verdict"; else fail "rc=$rc"; fi
    fake_shard "$d" chromium-1-2 0 "$PW_PASS_LOG"
    e2e_github_report "$d" >/dev/null 2>&1; rc=$?
    if [ "$rc" = 0 ]; then pass "once the rerun shard reports, the passing shard of attempt 1 still counts"; else fail "rc=$rc"; fi
}

# fake_api_answer <remaining> <json-body>: one `gh api --include` answer.
fake_api_answer() {
    printf 'HTTP/2.0 200 OK\r\nX-Ratelimit-Remaining: %s\r\nContent-Type: application/json\r\n\r\n%s\n' "$1" "$2"
}

# run_state_fixture <run-status> <test-job-status> [<remaining>]: a run state as
# e2e_github_run_state prints it: a plan job, a running build, the suites and
# confinement jobs already running, and one e2e test job.
run_state_fixture() {
    printf '{"status": "%s", "conclusion": null, "jobs": [{"name": "plan", "status": "completed"}, {"name": "build-linux", "status": "in_progress"}, {"name": "engine-macos", "status": "in_progress"}, {"name": "confinement", "status": "completed"}, {"name": "%schromium-1-1", "status": "%s"}], "rate_remaining": %s}' \
        "$1" "$E2E_GITHUB_TEST_JOB_PREFIX" "$2" "${3:-4000}"
}

# shellcheck disable=SC2317,SC2329 # gh is stubbed, and the run state calls it
test_the_run_state_reads_both_answers_and_the_rate_limit() {
    echo "test: the run state joins the run and its jobs, with the lower rate-limit remainder"
    local got
    got="$(
        gh() { stub_gh_token "$@" && return 0;
            case "$*" in
                (*"/jobs?per_page=100"*) fake_api_answer 812 '{"jobs": [{"name": "plan", "status": "completed", "conclusion": "success", "started_at": "2026-01-01T00:00:00Z", "steps": []}]}' ;;
                (*) fake_api_answer 813 '{"status": "in_progress", "conclusion": null, "updated_at": "2026-01-01T00:01:00Z"}' ;;
            esac
        }
        e2e_github_run_state 4242
    )"
    if [ "$(printf '%s' "$got" | python3 -c 'import json, sys; s = json.load(sys.stdin); print(s["status"], s["rate_remaining"], s["jobs"][0]["name"], "steps" in s["jobs"][0])')" = "in_progress 812 plan False" ]; then
        pass "status, jobs and the lower remainder, without the job steps"
    else
        fail "state: $got"
    fi
    if (gh() { stub_gh_token "$@" && return 0; return 1; }; e2e_github_run_state 4242 >/dev/null); then
        fail "a failed gh call still gave a state"
    else
        pass "a failed gh call gives no state"
    fi
}

test_the_poll_speeds_up_once_a_test_job_starts() {
    echo "test: the poll waits 30 s until a test job starts, then 5 s, and 30 s again near the rate limit"
    local got
    got="$(e2e_github_poll_secs "$(run_state_fixture in_progress queued)")"
    if [ "$got" = 30 ]; then pass "plan, build, suites and confinement jobs keep the slow poll"; else fail "before tests: $got"; fi
    got="$(e2e_github_poll_secs "$(run_state_fixture in_progress in_progress)")"
    if [ "$got" = 5 ]; then pass "a running test job makes it fast"; else fail "tests running: $got"; fi
    got="$(e2e_github_poll_secs "$(run_state_fixture in_progress completed 500)")"
    if [ "$got" = 5 ]; then pass "500 remaining calls still poll fast"; else fail "at the floor: $got"; fi
    got="$(e2e_github_poll_secs "$(run_state_fixture in_progress in_progress 499)")"
    if [ "$got" = 30 ]; then pass "below 500 remaining calls it slows down"; else fail "below the floor: $got"; fi
    got="$(e2e_github_poll_secs "$(run_state_fixture in_progress in_progress null)")"
    if [ "$got" = 5 ]; then pass "an answer without the header does not slow it"; else fail "no header: $got"; fi
    local skipped
    skipped="$(run_state_fixture in_progress completed | sed 's/"status": "completed"}\]/"status": "completed", "conclusion": "skipped"}]/')"
    if e2e_github_tests_started "$skipped"; then
        fail "a test job skipped after a failed build counted as started"
    else
        pass "a skipped test job does not count as started"
    fi
}

# shellcheck disable=SC2317,SC2329 # the run state and sleep are stubbed for the function under test
test_the_wait_marks_the_start_of_the_tests_once() {
    echo "test: e2e_github_wait prints the tests-started mark once, when the first test job starts"
    local polls="$SANDBOX/wait-polls" out
    echo 0 >"$polls"
    out="$(
        e2e_github_run_state() {
            local n
            n=$(($(cat "$polls") + 1))
            echo "$n" >"$polls"
            case "$n" in
                (1) run_state_fixture in_progress queued ;;
                (2 | 3) run_state_fixture in_progress in_progress ;;
                (*) run_state_fixture completed completed ;;
            esac
        }
        sleep() { :; }
        e2e_github_wait 4242 2>&1 >/dev/null
    )"
    if [ "$(grep -cxF "$E2E_GITHUB_TESTS_STARTED_MARK" <<<"$out")" = 1 ] \
        && [ "$(grep -n -xF "$E2E_GITHUB_TESTS_STARTED_MARK" <<<"$out" | cut -d: -f1)" -gt 2 ]; then
        pass "one mark, after the build-only poll"
    else
        fail "out: $out"
    fi
}

# shellcheck disable=SC2317,SC2329 # gh, the clock and sleep are stubbed for the function under test
test_the_wait_gives_up_with_no_verdict() {
    echo "test: e2e_github_wait ends with no verdict when the run never completes in time"
    local clock="$SANDBOX/wait-clock" out rc
    echo 1000 >"$clock"
    out="$(
        sleeps=0
        gh() { stub_gh_token "$@" && return 0; echo "HTTP 401: Bad credentials" >&2; return 1; }
        e2e_github_now() { cat "$clock"; }
        # Each sleep moves the fake clock, so no time passes. A wait with no
        # deadline runs out of sleeps instead of hanging the suite.
        sleep() {
            sleeps=$((sleeps + 1))
            [ "$sleeps" -le 50 ] || exit 99
            echo $(($(cat "$clock") + $1)) >"$clock"
        }
        E2E_GITHUB_RUN_WAIT_SECS=120 e2e_github_wait 4242 2>&1
    )"; rc=$?
    if [ "$rc" = "$E2E_GITHUB_NO_VERDICT_EXIT" ] && [[ "$out" == *"ERROR: gh could not read run 4242 within 120s: HTTP 401: Bad credentials"* ]]; then
        pass "a gh that keeps failing ends in no verdict at the deadline, naming gh's error"
    else
        fail "rc=$rc: $out"
    fi
    if [ "$(grep -c "Bad credentials" <<<"$out")" = 2 ]; then
        pass "a repeated gh error is reported once while waiting, and again in the verdict"
    else
        fail "the gh error was not reported exactly twice: $out"
    fi
    echo 1000 >"$clock"
    out="$(
        e2e_github_run_state() { echo '{"status": "completed", "conclusion": "success", "jobs": []}'; }
        e2e_github_now() { cat "$clock"; }
        sleep() { exit 99; }
        E2E_GITHUB_RUN_WAIT_SECS=0 e2e_github_wait 4242 2>/dev/null | tail -1
    )"; rc=$?
    if [ "$rc" = 0 ] && [ "$(e2e_github_conclusion "$out")" = success ]; then
        pass "a completed run still reports its conclusion"
    else
        fail "rc=$rc: $out"
    fi
}

# shellcheck disable=SC2317,SC2329 # the run state, the clock and sleep are stubbed
test_the_wait_polls_its_own_run_adaptively() {
    echo "test: e2e_github_wait polls only its own run, slow before the tests and fast once they run"
    local polls="$SANDBOX/wait-polls" out
    : >"$polls"
    out="$(
        e2e_github_run_state() {
            echo "$1" >>"$polls"
            case "$(wc -l <"$polls" | tr -d ' ')" in
                (1) run_state_fixture queued queued ;;
                (2) run_state_fixture in_progress in_progress ;;
                (*) run_state_fixture completed completed ;;
            esac
        }
        sleep() { echo "slept $1" >&2; }
        e2e_github_wait 4242 2>&1 >/dev/null
    )"
    if [ "$(sort -u "$polls")" = 4242 ] && [ "$(wc -l <"$polls" | tr -d ' ')" = 3 ] \
        && [ "$(grep '^slept' <<<"$out" | tr '\n' ' ')" = "slept 30 slept 5 " ]; then
        pass "it sleeps 30 s, then 5 s, and stops at completion"
    else
        fail "polled $(tr '\n' ' ' <"$polls"): $out"
    fi
}

test_the_timings_record_reuse_and_job_times() {
    echo "test: a finished run records push to verdict, job times and engine reuse"
    local dir="$SANDBOX/timings" log="$SANDBOX/timings.jsonl" state out got
    rm -rf "$dir" "$log"
    mkdir -p "$dir/e2e-plan"
    printf '%s\n' "linux 1234" "macos -" >"$dir/e2e-plan/engines"
    state='{"status": "completed", "conclusion": "success", "updated_at": "2026-01-01T00:04:00Z", "jobs": [
        {"name": "plan", "conclusion": "success", "created_at": "2026-01-01T00:00:10Z", "started_at": "2026-01-01T00:00:15Z", "completed_at": "2026-01-01T00:00:40Z"},
        {"name": "build-linux", "conclusion": "skipped", "created_at": null, "started_at": null, "completed_at": null},
        {"name": "chromium-1-1", "conclusion": "success", "created_at": "2026-01-01T00:00:45Z", "started_at": "2026-01-01T00:01:05Z", "completed_at": "2026-01-01T00:03:50Z"}]}'
    out="$(
        e2e_github_now() { echo 1767225900; }
        LUCIDOS_E2E_TIMINGS_LOG="$log" e2e_github_record_timings "$dir" 4242 browser 1767225600 0 "$state" 2>&1
    )"
    got="$(python3 -c '
import json, sys
r = json.load(open(sys.argv[1]))
jobs = {j["name"]: (j["queue_secs"], j["run_secs"]) for j in r["jobs"]}
print(r["push_to_verdict_secs"], r["push_to_complete_secs"], r["engine_reused_from"], jobs)
' "$dir/timings.json" 2>&1)"
    if [ "$got" = "300 240 {'linux': '1234', 'macos': None} {'plan': (5, 25), 'chromium-1-1': (20, 165)}" ]; then
        pass "the record holds both spans, each platform's engine and every job that ran"
    else
        fail "record: $got"
    fi
    if [ "$(wc -l <"$log" | tr -d ' ')" = 1 ] \
        && [[ "$out" == *"push to verdict 5m00s, run finished at 4m00s, linux engine reused from run 1234; macos engine built, slowest job chromium-1-1 2m45s"* ]]; then
        pass "one log line, and one summary line"
    else
        fail "log $(wc -l <"$log" 2>/dev/null), summary: $out"
    fi
    out="$(LUCIDOS_E2E_TIMINGS_LOG="$log" e2e_github_record_timings "$dir" 4242 browser 1767225600 0 'not json' 2>&1)"
    if [[ "$out" == *"timings not recorded"* ]]; then pass "a broken state is one line, not a failure"; else fail "broken state: $out"; fi
}

# record_build <log> <build-linux run secs>: record one run whose only build
# job took that long, and print the driver's stderr.
record_build() {
    local dir="$SANDBOX/build-timings" state
    mkdir -p "$dir"
    state="{\"status\": \"completed\", \"conclusion\": \"success\", \"updated_at\": \"2026-01-01T01:00:00Z\", \"jobs\": [
        {\"name\": \"build-linux\", \"conclusion\": \"success\", \"created_at\": \"2026-01-01T00:00:00Z\",
         \"started_at\": \"2026-01-01T00:00:00Z\", \"completed_at\": \"$(printf '2026-01-01T00:%02d:%02dZ' $(($2 / 60)) $(($2 % 60)))\"}]}"
    (
        e2e_github_now() { echo 1767229200; }
        LUCIDOS_E2E_TIMINGS_LOG="$1" e2e_github_record_timings "$dir" 4242 browser 1767225600 0 "$state" 2>&1
    )
}

# The launch tree tripled every GitHub build for two days, and nothing said so.
test_a_build_over_twice_its_median_prints_a_notice() {
    echo "test: a build job over twice its trailing median prints a notice"
    local log="$SANDBOX/build-timings.jsonl" i out
    rm -f "$log"
    for i in 1 2 3 4; do record_build "$log" 300 >/dev/null; done
    out="$(record_build "$log" 700)"
    if [[ "$out" == *NOTICE* ]]; then fail "four builds are too few for a median: $out"; else pass "no notice on a short history"; fi
    record_build "$log" 300 >/dev/null
    out="$(record_build "$log" 500)"
    if [[ "$out" == *NOTICE* ]]; then fail "a build under twice the median warned: $out"; else pass "no notice under twice the median"; fi
    out="$(record_build "$log" 700)"
    if [[ "$out" == *"NOTICE: build-linux took 11m40s, over twice its median of 5m00s"* ]]; then
        pass "the notice names the job, its time and the median"
    else
        fail "no notice for a slow build: $out"
    fi
}

# detach_outcome <run-db-id>: what the driver's real SIGUSR2 trap leaves.
detach_outcome() {
    bash -c 'source "$1"; run_db_id="$2"; detached=""
        trap "echo detached=\${detached:-no}" EXIT
        e2e_github_trap_detach
        kill -USR2 $$
        sleep 5' _ "$SCRIPT_DIR/e2e_github.sh" "$1"
    echo "exit=$?"
}

test_a_detach_leaves_a_found_run_going_and_cancels_one_not_found() {
    echo "test: SIGUSR2 detaches from a found run, and cancels before one is found"
    local got
    got="$(detach_outcome 123 | tr '\n' ' ')"
    if [ "$got" = "detached=1 exit=$E2E_GITHUB_NO_VERDICT_EXIT " ]; then pass "a found run is left for --attach"; else fail "found run: $got"; fi
    got="$(detach_outcome "" | tr '\n' ' ')"
    if [ "$got" = "detached=no exit=$E2E_GITHUB_NO_VERDICT_EXIT " ]; then pass "no run yet: the cleanup cancels"; else fail "no run: $got"; fi
}

# shellcheck disable=SC2031 # The gh stub checks the token assigned by its caller subprocess.
test_download_requires_an_explicit_account() (
    echo "test: downloads require a named account and pass its token"
    local out rc value
    gh() {
        if [ "$*" = 'auth token -h github.com -u fixture-account' ]; then
            echo fixture-token
        elif [ "$1 $2" = 'run download' ] && [ "${GH_TOKEN:-}" = fixture-token ]; then
            echo authenticated-download
        else
            echo "unexpected gh call or token" >&2
            return 1
        fi
    }
    for value in unset empty; do
        unset GH_ACCOUNT_GITHUB_COM
        [ "$value" != empty ] || export GH_ACCOUNT_GITHUB_COM=''
        rc=0
        out="$(e2e_github_download 1 "$SANDBOX/auth-download" 2>&1)" || rc=$?
        if [ "$rc" -ne 0 ] && [[ "$out" == *GH_ACCOUNT_GITHUB_COM* ]]; then
            pass "$value account fails loudly, even with an inherited token"
        else
            fail "$value account: rc=$rc out=$out"
        fi
    done
    export GH_ACCOUNT_GITHUB_COM=fixture-account
    out="$(e2e_github_download 1 "$SANDBOX/auth-download" 2>&1)"; rc=$?
    if [ "$rc" -eq 0 ] && [ "$out" = authenticated-download ]; then
        pass "download receives the named account's token"
    else
        fail "named account: rc=$rc out=$out"
    fi
    # Only the credential boundary may call gh directly.
    if [ "$(sed -n '/^e2e_github_gh()/,/^)/!p' "$SCRIPT_DIR/e2e_github.sh" | grep -cE '(^[[:space:]]*gh |\$\(gh )')" -eq 0 ]; then
        pass "all sibling GitHub calls use the credential boundary"
    else
        fail "bare GitHub call remains"
    fi
)

test_a_second_download_replaces_a_partial_one() {
    echo "test: a reattached driver downloads over what a detached one left"
    local dir="$SANDBOX/redownload" rc
    rm -rf "$dir"
    mkdir -p "$dir/e2e-out-api" "$dir/e2e-plan"
    echo stale >"$dir/e2e-out-api/api.rc"
    echo kept >"$dir/e2e-request.json"
    # Like the real gh: it refuses to extract over a file it finds.
    gh() { stub_gh_token "$@" && return 0;
        [ ! -e "$dir/e2e-out-api/api.rc" ] || return 1
        mkdir -p "$dir/e2e-out-api" && echo 0 >"$dir/e2e-out-api/api.rc"
    }
    e2e_github_download 1 "$dir"
    rc=$?
    unset -f gh
    if [ "$rc" -eq 0 ] && [ "$(cat "$dir/e2e-out-api/api.rc")" = 0 ] && [ -f "$dir/e2e-request.json" ]; then
        pass "the shard output is replaced, and the request stays"
    else
        fail "rc $rc, api.rc '$(cat "$dir/e2e-out-api/api.rc" 2>/dev/null)'"
    fi
}

test_only_a_coverage_request_turns_coverage_on() {
    echo "test: a shard turns coverage on only when the request asks"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" req="$SANDBOX/coverage-request.json" got
    echo '{"coverage": true, "suites": []}' >"$req"
    got="$(E2E_GITHUB_REQUEST="$req" bash -c 'source "$1"; export_coverage_request; echo "${LUCIDOS_E2E_COVERAGE:-off}"' _ "$shard")"
    if [ "$got" = 1 ]; then pass "a coverage request exports it"; else fail "a coverage request gave '$got'"; fi
    for body in '{"coverage": false, "suites": []}' '{"suites": []}'; do
        echo "$body" >"$req"
        got="$(E2E_GITHUB_REQUEST="$req" LUCIDOS_E2E_COVERAGE='' bash -c 'source "$1"; export_coverage_request; echo "${LUCIDOS_E2E_COVERAGE:-off}"' _ "$shard")"
        if [ "$got" = off ]; then pass "$body leaves it off"; else fail "$body gave '$got'"; fi
    done
}

test_every_suite_sees_the_coverage_request() {
    echo "test: a non-browser suite runs with coverage on when the request asks"
    local box="$SANDBOX/cov-suite" got
    mkdir -p "$box/scripts/lib"
    cp "$SCRIPT_DIR/../e2e-github-shard.sh" "$box/scripts/"
    cp "$SCRIPT_DIR/e2e_flaky.sh" "$box/scripts/lib/"
    cp "$SCRIPT_DIR/e2e_warm.sh" "$box/scripts/lib/"
    cat >"$box/scripts/e2e-api.sh" <<'STUB'
#!/bin/bash
echo "coverage=${LUCIDOS_E2E_COVERAGE:-off}"
STUB
    chmod +x "$box/scripts/e2e-api.sh"
    # The host setup calls sudo, which a test must not run for real.
    mkdir -p "$box/bin"
    printf '#!/bin/bash\n' >"$box/bin/sudo"
    chmod +x "$box/bin/sudo"
    echo '{"coverage": true, "suites": [], "api_args": []}' >"$box/request.json"
    git init -q -b e2e/box "$box"
    git -C "$box" -c user.email=e2e@example.com -c user.name=e2e commit -q --allow-empty -m box
    got="$(E2E_GITHUB_REQUEST="$box/request.json" E2E_GITHUB_OUT="$box/out" LUCIDOS_E2E_COVERAGE='' \
        GITHUB_ACTIONS=true HOME="$box/home" PATH="$box/bin:$PATH" \
        bash "$box/scripts/e2e-github-shard.sh" run api-1 api 2>&1)"
    if [[ "$got" == *coverage=1* ]]; then pass "the api suite sees coverage"; else fail "api suite output: $got"; fi
}

# fake_coverage <dir> <shard-id> <spec> <file...>: one recorded coverage file.
fake_coverage() {
    local dir="$1" id="$2" spec="$3"
    shift 3
    mkdir -p "$dir/e2e-out-$id/coverage"
    python3 -c 'import json, sys; json.dump({"spec": sys.argv[1], "project": "p", "files": sys.argv[2:]}, sys.stdout)' \
        "$spec" "$@" >"$dir/e2e-out-$id/coverage/$spec@p@w0.json"
}

test_the_coverage_map_is_replaced_only_when_every_chromium_shard_reported() {
    echo "test: the main check replaces the coverage map only from a complete run"
    local repo="$SANDBOX/coverage-repo" dir="$SANDBOX/coverage-run" map out
    rm -rf "$repo" "$dir"
    git init -q "$repo"
    map="$(ts_coverage_map_path "$repo")"
    mkdir -p "$dir/e2e-plan"
    printf '%s\n' "chromium-1-2 browser chromium 1 2" "chromium-2-2 browser chromium 2 2" \
        "mobile-1-1 browser mobile 1 1" "mobile-webkit-1-1 browser mobile-webkit 1 1" "api api - 1 1" \
        >"$dir/e2e-plan/entries"
    fake_coverage "$dir" chromium-1-2 chat.spec.ts crates/lucidos-app/src/a.ts
    fake_coverage "$dir" mobile-1-1 chat-all.spec.ts crates/lucidos-app/src/b.ts
    out="$(e2e_github_record_coverage_map "$repo" "$dir" abc123 https://example.test/run/1 2>&1)"
    if [ ! -e "$map" ] && [[ "$out" == *"chromium-2-2"* ]]; then
        pass "a Chromium shard with no coverage leaves no map, and says which"
    else
        fail "map exists: $([ -e "$map" ] && echo yes || echo no); said: $out"
    fi
    fake_coverage "$dir" chromium-2-2 chat.spec.ts crates/lucidos-app/src/c.ts
    e2e_github_record_coverage_map "$repo" "$dir" abc123 https://example.test/run/1 2>/dev/null
    out="$(python3 -c 'import json, sys; m = json.load(open(sys.argv[1])); print(m["commit"], json.dumps(m["specs"], sort_keys=True))' "$map" 2>&1)"
    local want='abc123 {"chat-all.spec.ts": ["crates/lucidos-app/src/b.ts"], "chat.spec.ts": ["crates/lucidos-app/src/a.ts", "crates/lucidos-app/src/c.ts"]}'
    if [ "$out" = "$want" ]; then pass "every Chromium shard reported: the map is their union"; else fail "map: $out"; fi
    echo 'not json' >"$dir/e2e-out-chromium-2-2/coverage/broken.json"
    e2e_github_record_coverage_map "$repo" "$dir" def456 https://example.test/run/2 2>/dev/null
    if grep -q abc123 "$map"; then
        pass "an unreadable coverage file keeps the previous map"
    else
        fail "the map moved on an unreadable file: $(cat "$map")"
    fi
}

test_confinement_has_its_own_job_and_keeps_the_verdict() {
    echo "test: confinement needs no engine and preserves a not-run verdict"
    local req="$SANDBOX/confinement-request.json" out="$SANDBOX/confinement-plan" ghout="$SANDBOX/confinement-output" rc=0
    echo '{"suites": ["confinement"], "browser": {"projects": []}}' >"$req"
    : >"$ghout"
    E2E_GITHUB_REQUEST="$req" E2E_GITHUB_OUT="$out" GITHUB_OUTPUT="$ghout" \
        "$SCRIPT_DIR/../e2e-github-shard.sh" plan >/dev/null
    if grep -qx 'has_confinement=true' "$ghout" && grep -qx 'has_linux=false' "$ghout" \
        && grep -qx 'confinement confinement - 1 1' "$out/plan/entries"; then
        pass "confinement gets a separate job without an engine build"
    else
        fail "confinement plan: $(cat "$ghout")"
    fi
    if grep -qx 'confinement={"include":\[{"id":"confinement","os":"ubuntu-latest"}\]}' "$ghout"; then
        pass "confinement tests the Linux sandbox only"
    else
        fail "confinement matrix: $(cat "$ghout")"
    fi
    echo '{"suites": ["confinement-macos"], "browser": {"projects": []}}' >"$req"
    : >"$ghout"
    E2E_GITHUB_REQUEST="$req" E2E_GITHUB_OUT="$out" GITHUB_OUTPUT="$ghout" \
        "$SCRIPT_DIR/../e2e-github-shard.sh" plan >/dev/null
    if grep -qx 'has_confinement=true' "$ghout" \
        && grep -qx 'confinement={"include":\[{"id":"confinement-macos","os":"macos-15"}\]}' "$ghout" \
        && grep -qx 'confinement-macos confinement - 1 1' "$out/plan/entries"; then
        pass "confinement-macos tests the macOS sandbox"
    else
        fail "confinement-macos plan: $(cat "$ghout")"
    fi
    echo '{"suites": ["api"], "browser": {"projects": []}}' >"$req"
    : >"$ghout"
    E2E_GITHUB_REQUEST="$req" E2E_GITHUB_OUT="$out" GITHUB_OUTPUT="$ghout" \
        "$SCRIPT_DIR/../e2e-github-shard.sh" plan >/dev/null
    if grep -qx 'has_confinement=false' "$ghout"; then
        pass "only a request runs confinement"
    else
        fail "unrequested confinement"
    fi
    mkdir -p "$out/stubs"
    # shellcheck disable=SC2016 # This is the stub script, not this shell.
    printf '%s\n' '#!/bin/bash' '[ "$1" = --here ] || exit 2' 'exit 75' >"$out/stubs/confinement-tests.sh"
    chmod +x "$out/stubs/confinement-tests.sh"
    E2E_GITHUB_OUT="$out/run" bash -c '
        source "$1"
        SCRIPT_DIR="$2"
        run_setup_step() { return 0; }
        export_coverage_request() { :; }
        use_e2e_profile() { :; }
        stand_down_shared_host_guards() { :; }
        cmd_run confinement confinement
    ' _ "$SCRIPT_DIR/../e2e-github-shard.sh" "$out/stubs" >/dev/null 2>&1 || rc=$?
    if [ "$rc" -eq 75 ] && [ "$(cat "$out/run/confinement/confinement.rc")" = 75 ]; then
        pass "the shard runs here and records exit 75"
    else
        fail "the confinement shard returned $rc"
    fi
    rc=0
    mkdir -p "$out/e2e-plan"
    echo 'confinement confinement - 1 1' >"$out/e2e-plan/entries"
    fake_shard "$out" confinement 75 "the real sandbox is unavailable"
    e2e_github_report "$out" >/dev/null 2>&1 || rc=$?
    if [ "$rc" -eq 75 ]; then
        pass "not-run is never a pass"
    else
        fail "report returned $rc"
    fi
}

# A shard turns its runner's guards off for its own builds. The launch tree
# and load guard suites then saw them, and failed on every runner.
test_the_scripts_job_hides_the_runner_settings() {
    echo "test: the script suites never see the shard's settings or GitHub's variables"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" fake="$SANDBOX/fake-scripts" seen
    mkdir -p "$fake"
    printf '#!/bin/sh\nenv\n' >"$fake/test-scripts.sh"
    chmod +x "$fake/test-scripts.sh"
    # shellcheck disable=SC2016 # the child bash expands its own arguments
    seen="$(GITHUB_OUTPUT=/tmp/x CI=true HOST_LOAD_GUARD_DISABLE=1 bash -c \
        'source "$1"; stand_down_shared_host_guards; SCRIPT_DIR="$2"; run_script_suites' _ "$shard" "$fake")"
    if printf '%s\n' "$seen" | grep -q -E '^(LUCIDOS_|GITHUB_|HOST_LOAD_|CI=)'; then
        fail "the suites saw: $(printf '%s\n' "$seen" | grep -E '^(LUCIDOS_|GITHUB_|HOST_LOAD_|CI=)' | tr '\n' ' ')"
    elif printf '%s\n' "$seen" | grep -q '^PATH='; then
        pass "only the host's own environment reaches the suites"
    else
        fail "the suites lost PATH too"
    fi
}

test_the_scripts_job_hides_what_the_e2e_library_exports() {
    echo "test: the script suites never see the build settings sourcing the e2e library exports"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" fake="$SANDBOX/fake-scripts-e2e" seen
    mkdir -p "$fake"
    printf '#!/bin/sh\nenv\n' >"$fake/test-scripts.sh"
    chmod +x "$fake/test-scripts.sh"
    # shellcheck disable=SC2016 # the child bash expands its own arguments
    seen="$(bash -c \
        'source "$1"; source "$3" >/dev/null 2>&1; SCRIPT_DIR="$2"; run_script_suites' _ "$shard" "$fake" "$SCRIPT_DIR/e2e.sh")"
    if printf '%s\n' "$seen" | grep -q -E '^(RELEASE|ENGINE_[A-Z_]*)='; then
        fail "the suites saw: $(printf '%s\n' "$seen" | grep -E '^(RELEASE|ENGINE_[A-Z_]*)=' | tr '\n' ' ')"
    elif printf '%s\n' "$seen" | grep -q '^PATH='; then
        pass "no e2e build setting reaches the suites"
    else
        fail "the suites lost PATH too"
    fi
}

test_the_crates_job_runs_every_crate_suite_past_a_failure() {
    echo "test: the crates job runs each crate suite /harden would, and a failure fails it without stopping it"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" stub="$SANDBOX/crate-stub" ran="$SANDBOX/crate-ran" rc=0 want
    # shellcheck disable=SC2016 # the stub expands its own argument
    printf '#!/bin/sh\necho "$1" >>"%s"\n[ "$1" != cli ]\n' "$ran" >"$stub"
    chmod +x "$stub"
    : >"$ran"
    # shellcheck disable=SC2016 # the child bash expands its own arguments
    HS_STUB_CMD="$stub" bash -c 'source "$1"; warm_npm() { :; }; ensure_frontend_built() { :; }
        uname() { echo Darwin; }; run_crate_suites' _ "$shard" >/dev/null 2>&1 || rc=$?
    want="$(bash -c 'source "$1"; echo $HS_MAIN_CHECK_CRATE_SUITES' _ "$SCRIPT_DIR/harden_suites.sh")"
    if [ "$rc" -ne 0 ] && [ "$(tr '\n' ' ' <"$ran")" = "$want " ]; then
        pass "every suite ran on macOS, and the failing cli suite failed the job"
    else
        fail "rc=$rc ran: $(tr '\n' ' ' <"$ran") want: $want"
    fi
    : >"$ran"
    # shellcheck disable=SC2016 # the child bash expands its own arguments
    HS_STUB_CMD="$stub" bash -c 'source "$1"; warm_npm() { :; }; ensure_frontend_built() { :; }
        uname() { echo Linux; }; run_crate_suites' _ "$shard" >/dev/null 2>&1
    if grep -q -x app-lib "$ran"; then
        fail "Linux ran the desktop app's tests, which need GTK"
    elif [ "$(grep -c . "$ran")" -eq "$(($(printf '%s\n' "$want" | wc -w) - 1))" ]; then
        pass "Linux runs every crate suite but the desktop app's"
    else
        fail "Linux ran: $(tr '\n' ' ' <"$ran")"
    fi
}

test_the_frontend_job_runs_both_checks_past_a_failure() {
    echo "test: either failed frontend check fails the job, and both checks run"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" failed rc out want
    want="$(printf '%s\n' 'run typecheck' test)"
    for failed in 'run typecheck' test; do
        rc=0
        # shellcheck disable=SC2016 # the child bash expands its own arguments
        out="$(bash -c 'source "$1"; warm_npm() { :; }
            npm() {
                [ "$PWD" = "$PROJECT_DIR/crates/lucidos-app" ] || return 2
                echo "$*"
                [ "$*" != "$failed" ]
            }
            failed="$2"
            run_frontend_suites' _ "$shard" "$failed" 2>&1)" || rc=$?
        if [ "$rc" = 1 ] && [ "$out" = "$want" ]; then
            pass "both checks ran when npm $failed failed"
        else
            fail "npm $failed: rc=$rc output: $out"
        fi
    done
}

test_the_plan_runs_the_main_check_suites_on_both_platforms() {
    echo "test: the plan runs the engine, crates and script suites on Linux and macOS, and only when asked"
    local req="$SANDBOX/engine-request.json" out="$SANDBOX/engine-plan" ghout="$SANDBOX/engine-gh-output" s missing=""
    echo '{"suites": ["engine", "crates", "scripts", "frontend", "api"], "api_args": [], "browser": {"projects": [], "specs": [], "pw_args": []}}' >"$req"
    : >"$ghout"
    E2E_GITHUB_REQUEST="$req" E2E_GITHUB_OUT="$out" GITHUB_OUTPUT="$ghout" \
        "$SCRIPT_DIR/../e2e-github-shard.sh" plan >/dev/null
    for s in engine crates scripts; do
        grep -q "^$s $s - 1 1$" "$out/plan/entries" || missing="$missing $s"
        grep -q "^$s-macos $s - 1 1$" "$out/plan/entries" || missing="$missing $s-macos"
        grep '^suites=' "$ghout" | grep -q "\"id\":\"$s\",\"suite\":\"$s\",\"os\":\"ubuntu-latest\"" || missing="$missing $s/linux-job"
        grep '^suites=' "$ghout" | grep -q "\"id\":\"$s-macos\",\"suite\":\"$s\",\"os\":\"macos-15\"" || missing="$missing $s/macos-job"
    done
    if [ -z "$missing" ] && grep -q '^has_suites=true$' "$ghout" \
        && ! grep -E '^(linux|macos)=' "$ghout" | grep -q -E 'engine|crates|scripts'; then
        pass "each suite gets a Linux and a macOS job, outside the browser matrices"
    else
        fail "missing:$missing gh output: $(tr '\n' ';' <"$ghout") entries: $(tr '\n' ';' <"$out/plan/entries")"
    fi
    if [ "$(awk '$2 == "frontend"' "$out/plan/entries")" = 'frontend frontend - 1 1' ] \
        && grep '^suites=' "$ghout" | grep -q '"id":"frontend","suite":"frontend","os":"ubuntu-latest"' \
        && ! grep -q 'frontend-macos' "$ghout"; then
        pass "the frontend suite gets one Linux job"
    else
        fail "frontend suite matrix: $(sed -n 's/^suites=//p' "$ghout")"
    fi
    echo '{"suites": ["api"], "api_args": [], "browser": {"projects": [], "specs": [], "pw_args": []}}' >"$req"
    : >"$ghout"
    E2E_GITHUB_REQUEST="$req" E2E_GITHUB_OUT="$out" GITHUB_OUTPUT="$ghout" \
        "$SCRIPT_DIR/../e2e-github-shard.sh" plan >/dev/null
    if grep -q '^has_suites=false$' "$ghout"; then
        pass "a request without them runs no suites job"
    else
        fail "gh output: $(tr '\n' ';' <"$ghout")"
    fi
}

test_the_plan_puts_webkit_on_macos_and_respects_test_ignore() {
    echo "test: the shard plan sends mobile-webkit to macOS and drops specs a project ignores"
    local req="$SANDBOX/plan-request.json" out="$SANDBOX/plan-out" ghout="$SANDBOX/gh-output" specs="" i
    for i in $(seq 1 17); do specs="$specs\"s$i-all.spec.ts\","; done
    echo "{\"suites\": [\"api\", \"browser\"], \"api_args\": [], \"browser\": {\"projects\": [\"chromium\", \"mobile\", \"mobile-webkit\"], \"specs\": [${specs}\"only-desktop.spec.ts\", \"plain.spec.ts\", \"only-mobile.spec.ts\"], \"pw_args\": []}}" >"$req"
    : >"$ghout"
    E2E_GITHUB_REQUEST="$req" E2E_GITHUB_OUT="$out" GITHUB_OUTPUT="$ghout" \
        "$SCRIPT_DIR/../e2e-github-shard.sh" plan >/dev/null
    local linux macos
    linux="$(sed -n 's/^linux=//p' "$ghout")"
    macos="$(sed -n 's/^macos=//p' "$ghout")"
    if [[ "$macos" == *'"project":"mobile-webkit"'* ]] && [[ "$linux" != *mobile-webkit* ]] && [[ "$macos" != *'"project":"chromium"'* ]]; then
        pass "mobile-webkit shards only in the macOS matrix"
    else
        fail "linux=$linux macos=$macos"
    fi
    # chromium runs 17 + desktop + plain = 19 specs, so 3 shards; mobile runs 17 + mobile = 18, so 3.
    if grep -q "^chromium-3-3 browser chromium 3 3$" "$out/plan/entries" \
        && grep -q "^mobile-3-3 browser mobile 3 3$" "$out/plan/entries" \
        && grep -q "^api api - 1 1$" "$out/plan/entries"; then
        pass "shards follow the specs each project runs"
    else
        fail "entries were: $(tr '\n' ';' <"$out/plan/entries")"
    fi
}

test_the_plan_gives_desktop_webkit_one_macos_shard() {
    echo "test: the shard plan sends desktop-webkit to macOS, in one shard of its listed specs"
    local req="$SANDBOX/dw-request.json" out="$SANDBOX/dw-out" ghout="$SANDBOX/dw-gh-output" listed specs=""
    while IFS= read -r listed; do specs="$specs\"$listed\","; done <<EOF
$(grep -v '^#' "$E2E_DESKTOP_WEBKIT_SPECS")
EOF
    echo "{\"suites\": [\"browser\"], \"api_args\": [], \"browser\": {\"projects\": [\"desktop-webkit\"], \"specs\": [${specs}\"plain.spec.ts\", \"other-all.spec.ts\"], \"pw_args\": []}}" >"$req"
    : >"$ghout"
    E2E_GITHUB_REQUEST="$req" E2E_GITHUB_OUT="$out" GITHUB_OUTPUT="$ghout" \
        "$SCRIPT_DIR/../e2e-github-shard.sh" plan >/dev/null
    if [ "$(cat "$out/plan/entries")" = "desktop-webkit-1-1 browser desktop-webkit 1 1" ] \
        && grep -q '^has_linux=false$' "$ghout" && grep -q '^macos=.*"project":"desktop-webkit"' "$ghout"; then
        pass "one macOS shard, and nothing on Linux"
    else
        fail "entries: $(tr '\n' ';' <"$out/plan/entries"); gh output: $(tr '\n' ';' <"$ghout")"
    fi
    echo "{\"suites\": [\"browser\"], \"api_args\": [], \"browser\": {\"projects\": [\"desktop-webkit\"], \"specs\": [\"plain.spec.ts\", \"other-all.spec.ts\"], \"pw_args\": []}}" >"$req"
    : >"$ghout"
    E2E_GITHUB_REQUEST="$req" E2E_GITHUB_OUT="$out" GITHUB_OUTPUT="$ghout" \
        "$SCRIPT_DIR/../e2e-github-shard.sh" plan >/dev/null
    if [ ! -s "$out/plan/entries" ]; then
        pass "no shard when the selection holds none of its specs"
    else
        fail "entries: $(tr '\n' ';' <"$out/plan/entries")"
    fi
}

test_only_tagged_specs_stay_on_the_local_leg() {
    echo "test: a spec stays local only when a test in it is tagged @real-claude-code"
    local spec_dir="$SCRIPT_DIR/../../crates/lucidos-app/e2e" spec wrong=""
    for spec in chat coding-agent-cancel coding-agent-resume-after-exit; do
        e2e_spec_needs_real_claude_code "$spec_dir/$spec.spec.ts" || wrong="$wrong $spec(untagged)"
    done
    for spec in coding-agent coding-agent-follow-ups coding-agent-mid-session-settings \
        coding-agent-model-preselect coding-agent-reasoning-preselect model-switching \
        control-menu control-menu-over-header-mobile side-question-all; do
        e2e_spec_spawns_claude_code "$spec_dir/$spec.spec.ts" || wrong="$wrong $spec(spawns-nothing)"
        ! e2e_spec_needs_real_claude_code "$spec_dir/$spec.spec.ts" || wrong="$wrong $spec(tagged)"
    done
    if [ -z "$wrong" ]; then pass "three files local, nine on GitHub against the fake"; else fail "misrouted:$wrong"; fi
}

test_a_commit_from_before_desktop_webkit_does_not_get_that_project() {
    echo "test: under --commit, desktop-webkit runs only where the commit holds its spec list"
    local repo="$SANDBOX/project-repo" dir old new out
    dir="$repo/$E2E_GITHUB_SPEC_DIR"
    git init -q "$repo"
    mkdir -p "$dir"
    echo "test('send', () => {})" >"$dir/chat.spec.ts"
    git -C "$repo" add -A
    git -C "$repo" -c user.email=dev@example.com -c user.name=Dev commit -qm specs
    old="$(git -C "$repo" rev-parse HEAD)"
    echo "chat.spec.ts" >"$dir/desktop-webkit-specs.txt"
    git -C "$repo" add -A
    git -C "$repo" -c user.email=dev@example.com -c user.name=Dev commit -qm list
    new="$(git -C "$repo" rev-parse HEAD)"

    out="$(e2e_github_commit_projects "$repo" "$old" chromium desktop-webkit mobile-webkit 2>/dev/null | tr '\n' ';')"
    if [ "$out" = "chromium;mobile-webkit;" ]; then pass "an older commit loses only desktop-webkit"; else fail "an older commit loses only desktop-webkit: $out"; fi
    out="$(e2e_github_commit_projects "$repo" "$new" chromium desktop-webkit mobile-webkit | tr '\n' ';')"
    if [ "$out" = "chromium;desktop-webkit;mobile-webkit;" ]; then pass "a commit with the list keeps it"; else fail "a commit with the list keeps it: $out"; fi
    out="$(e2e_github_commit_projects "$repo" "" desktop-webkit | tr '\n' ';')"
    if [ "$out" = "desktop-webkit;" ]; then pass "the working tree keeps it"; else fail "the working tree keeps it: $out"; fi
}

test_a_named_commit_routes_the_specs_it_holds() {
    echo "test: under --commit the browser specs are listed and read from that commit, not the working tree"
    local repo="$SANDBOX/spec-repo" dir commit out
    dir="$repo/$E2E_GITHUB_SPEC_DIR"
    git init -q "$repo"
    mkdir -p "$dir"
    echo "test('resume', { tag: '@real-claude-code' }, () => {})" >"$dir/resume.spec.ts"
    echo "test('send', () => {})" >"$dir/chat.spec.ts"
    git -C "$repo" add -A
    git -C "$repo" -c user.email=dev@example.com -c user.name=Dev commit -qm specs
    commit="$(git -C "$repo" rev-parse HEAD)"
    # The working tree moves on: chat gains the tag, resume goes, a spec arrives.
    echo "test('send', { tag: '@real-claude-code' }, () => {})" >"$dir/chat.spec.ts"
    rm "$dir/resume.spec.ts"
    echo "test('new', () => {})" >"$dir/later.spec.ts"

    out="$(e2e_github_split_specs "$repo" "$commit" | sort | tr '\n' ';')"
    if [ "$out" = "local resume.spec.ts;remote chat.spec.ts;" ]; then
        pass "the commit's specs, routed by the commit's tags"
    else
        fail "routes from the commit: $out"
    fi
    out="$(e2e_github_split_specs "$repo" "" | sort | tr '\n' ';')"
    if [ "$out" = "local chat.spec.ts;remote later.spec.ts;" ]; then
        pass "without a commit, the working tree's specs"
    else
        fail "routes from the working tree: $out"
    fi
    out="$(e2e_github_split_specs "$repo" "$commit" resume.spec.ts)"
    if [ "$out" = "local resume.spec.ts" ]; then
        pass "a named spec is read from the commit"
    else
        fail "named spec: $out"
    fi
    if out="$(e2e_github_split_specs "$repo" "$commit" later.spec.ts 2>&1)"; then
        fail "a spec the commit lacks was routed: $out"
    elif [[ "$out" == *"no spec named later.spec.ts in $commit"* ]]; then
        pass "a spec the commit lacks is refused, naming the commit"
    else
        fail "refusal: $out"
    fi

    out="$(e2e_github_split_specs "$repo" "$commit" resume.spec.ts chat.spec.ts resume.spec.ts)"
    if [ "$out" = $'local resume.spec.ts\nremote chat.spec.ts\nlocal resume.spec.ts' ]; then
        pass "explicit committed selections keep order and duplicates"
    else
        fail "explicit committed selections: $out"
    fi
    printf '%s\n' '// @Real-claude-code' >"$dir/[literal].spec.ts"
    out="$(e2e_github_split_specs "$repo" "" later.spec.ts chat.spec.ts '[literal].spec.ts')"
    if [ "$out" = $'remote later.spec.ts\nlocal chat.spec.ts\nremote [literal].spec.ts' ]; then
        pass "explicit working-tree selections include untracked paths and match case exactly"
    else
        fail "explicit working-tree selections: $out"
    fi
    if out="$(e2e_github_split_specs "$repo" "" chat.spec.ts resume.spec.ts later.spec.ts 2>&1)"; then
        fail "a spec the working tree lacks was routed: $out"
    elif [ "$?" -eq 1 ] && [ "$out" = $'local chat.spec.ts\ne2e-github.sh: no spec named resume.spec.ts' ]; then
        pass "a missing working-tree spec stops routing at the first error"
    else
        fail "working-tree refusal: $out"
    fi
    if out="$(
        git() {
            if [ "$3" = grep ] || [ "$3" = show ]; then return 128; fi
            command git "$@"
        }
        e2e_github_split_specs "$repo" "$commit" resume.spec.ts 2>&1
    )"; then
        fail "failed committed-spec read was routed: $out"
    elif [ "$?" -eq 1 ] && [[ "$out" == *"could not read"* ]]; then
        pass "a committed-spec read failure is distinct from a clean no-match"
    else
        fail "committed-spec read failure: $out"
    fi

    git -C "$repo" add -- "$dir/[literal].spec.ts"
    git -C "$repo" -c user.email=dev@example.com -c user.name=Dev commit -qm literal
    out="$(e2e_github_split_specs "$repo" HEAD '[literal].spec.ts')"
    if [ "$out" = "remote [literal].spec.ts" ]; then
        pass "a committed literal path with no exact tag stays remote"
    else
        fail "committed literal path: $out"
    fi

    # The tag sits on line one of a spec far bigger than a pipe buffer. The
    # driver runs under pipefail, so the check must not lose git to SIGPIPE.
    {
        echo "test('big', { tag: '@real-claude-code' }, () => {})"
        yes "// filler that pads the spec past any pipe buffer" | head -n 50000
    } >"$dir/big.spec.ts"
    git -C "$repo" add -A
    git -C "$repo" -c user.email=dev@example.com -c user.name=Dev commit -qm big
    out="$(set -o pipefail; e2e_github_split_specs "$repo" "$(git -C "$repo" rev-parse HEAD)" big.spec.ts)"
    if [ "$out" = "local big.spec.ts" ]; then
        pass "a large tagged spec in a commit stays local under pipefail"
    else
        fail "large spec: $out"
    fi
}

test_a_spec_file_among_playwright_args_is_a_selection() {
    echo "test: a spec file after -- narrows the run, and an option's value never does"
    local wrong=""
    e2e_github_is_spec_arg "" "chat.spec.ts" || wrong="$wrong bare-name"
    e2e_github_is_spec_arg "e2e/chat.spec.ts" "e2e/side-question-all.spec.ts" || wrong="$wrong path-after-spec"
    e2e_github_is_spec_arg "--retries" "e2e/chat.spec.ts" || wrong="$wrong after-a-flag"
    ! e2e_github_is_spec_arg "--grep" "chat.spec.ts" || wrong="$wrong grep-value"
    ! e2e_github_is_spec_arg "-g" "chat.spec.ts" || wrong="$wrong g-value"
    ! e2e_github_is_spec_arg "" "--grep" || wrong="$wrong flag"
    ! e2e_github_is_spec_arg "" "send message" || wrong="$wrong title"
    if [ -z "$wrong" ]; then pass "spec files select, option values and titles do not"; else fail "misread:$wrong"; fi
}

test_the_plan_refuses_a_real_claude_code_spec() {
    echo "test: the shard plan refuses a request naming a @real-claude-code spec"
    local req="$SANDBOX/real-cc-request.json" ghout="$SANDBOX/real-cc-gh-output"
    echo '{"suites": ["browser"], "api_args": [], "browser": {"projects": ["chromium"], "specs": ["coding-agent.spec.ts", "chat.spec.ts"], "pw_args": []}}' >"$req"
    : >"$ghout"
    if E2E_GITHUB_REQUEST="$req" E2E_GITHUB_OUT="$SANDBOX/real-cc-out" GITHUB_OUTPUT="$ghout" \
        "$SCRIPT_DIR/../e2e-github-shard.sh" plan >/dev/null 2>&1; then
        fail "the plan accepted chat.spec.ts"
    elif grep -q '^linux=' "$ghout"; then
        fail "the plan refused but still wrote a matrix"
    else
        pass "refused, with no matrix written"
    fi
}

test_the_fake_installs_only_on_a_runner_and_never_over_a_claude() {
    echo "test: the fake Claude Code installs only on a GitHub runner, never over an existing one"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" home="$SANDBOX/runner-home" target rel fake rust want
    rel="$(bash -c 'source "$1"; printf %s "$FAKE_CLAUDE_CODE_HOME_PATH"' _ "$shard")"
    fake="$(bash -c 'source "$1"; printf %s "$FAKE_CLAUDE_CODE"' _ "$shard")"
    rust="$SCRIPT_DIR/../../crates/lucidos-agent-claude-code/src/models.rs"
    # The engine's first external probe, the first home.join() in external_claude_binary.
    if [ "$(sed -n '/fn external_claude_binary(/,/^}/p' "$rust" | grep -o 'home\.join("[^"]*")' | head -1)" = "home.join(\"$rel\")" ]; then
        pass "the fake goes where external_claude_binary looks first"
    else
        fail "FAKE_CLAUDE_CODE_HOME_PATH ($rel) is not external_claude_binary's first probe"
    fi
    target="$home/$rel"
    mkdir -p "$home"
    if GITHUB_ACTIONS='' bash -c 'source "$1"; install_fake_claude_code "$2"' _ "$shard" "$home" 2>/dev/null \
        || [ -e "$target" ] || [ -L "$target" ]; then
        fail "installed off a runner"
    else
        pass "refused off a runner, nothing written"
    fi
    mkdir -p "$(dirname "$target")"
    echo "a real claude" >"$target"
    if GITHUB_ACTIONS=true bash -c 'source "$1"; install_fake_claude_code "$2"' _ "$shard" "$home" 2>/dev/null \
        || [ "$(cat "$target")" != "a real claude" ]; then
        fail "replaced an existing claude"
    else
        pass "refused over an existing claude, which is untouched"
    fi
    rm -f "$target"
    if GITHUB_ACTIONS=true bash -c 'source "$1"; install_fake_claude_code "$2"' _ "$shard" "$home" \
        && want="$(node "$fake" --version)" && [ -n "$want" ] \
        && [ "$("$target" --version)" = "$want" ]; then
        pass "installed on a runner, and it runs through the link"
    else
        fail "the installed fake did not answer --version"
    fi
}

test_the_runner_checkout_gets_a_main_and_an_existing_one_never_moves() {
    echo "test: a checkout with no main gets one at HEAD, and an existing main is left alone"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" repo="$SANDBOX/runner-checkout" head old
    git init -q -b e2e/20261008-000000-ab12 "$repo"
    git -C "$repo" -c user.email=e2e@example.com -c user.name=e2e commit -q --allow-empty -m one
    head="$(git -C "$repo" rev-parse HEAD)"
    bash -c 'source "$1"; ensure_main_branch "$2"' _ "$shard" "$repo"
    if [ "$(git -C "$repo" rev-parse --verify --quiet refs/heads/main)" = "$head" ]; then
        pass "main names the run branch's HEAD"
    else
        fail "no main at HEAD after ensure_main_branch"
    fi
    old="$head"
    git -C "$repo" -c user.email=e2e@example.com -c user.name=e2e commit -q --allow-empty -m two
    bash -c 'source "$1"; ensure_main_branch "$2"' _ "$shard" "$repo"
    if [ "$(git -C "$repo" rev-parse refs/heads/main)" = "$old" ]; then
        pass "an existing main is never moved"
    else
        fail "ensure_main_branch moved an existing main"
    fi
}

test_every_suite_that_spawns_a_coding_agent_prepares_the_host() {
    echo "test: the api and browser arms of cmd_run both prepare the runner for a coding-agent thread"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" suite arm
    for suite in api browser; do
        arm="$(sed -n '/^cmd_run()/,/^}/p' "$shard" | sed -n "/^        $suite)/,/;;/p")"
        if printf '%s' "$arm" | grep -q 'prepare_coding_agent_host'; then
            pass "the $suite shard prepares the coding-agent host"
        else
            fail "the $suite shard does not call prepare_coding_agent_host"
        fi
    done
}

test_the_runner_lifts_the_apparmor_namespace_restriction_for_agents() {
    echo "test: prepare_coding_agent_host lets the agent sandbox create a user namespace, on a runner only"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" setting="$SANDBOX/apparmor-userns"
    lift() { bash -c 'sudo() { "$@"; }; source "$1"; allow_agent_sandbox_userns "$2"' _ "$shard" "$1"; }
    echo 1 >"$setting"
    if GITHUB_ACTIONS='' lift "$setting" 2>/dev/null; then
        fail "the restriction was lifted off a GitHub runner"
    elif [ "$(cat "$setting")" = 1 ]; then
        pass "off a runner the restriction stays and the step fails"
    else
        fail "the restriction changed off a GitHub runner"
    fi
    if GITHUB_ACTIONS=true lift "$setting" && [ "$(cat "$setting")" = 0 ]; then
        pass "a runner lifts the restriction"
    else
        fail "a runner kept the AppArmor namespace restriction"
    fi
    if GITHUB_ACTIONS='' lift "$setting" && GITHUB_ACTIONS='' lift "$SANDBOX/no-such-sysctl"; then
        pass "a host without the restriction needs nothing"
    else
        fail "a host without the restriction failed the step"
    fi
    if sed -n '/^prepare_coding_agent_host()/,/^}/p' "$shard" | grep -q 'allow_agent_sandbox_userns'; then
        pass "prepare_coding_agent_host lifts the restriction"
    else
        fail "prepare_coding_agent_host does not call allow_agent_sandbox_userns"
    fi
}

test_the_scripts_shard_installs_the_node_dependencies_its_suites_import() {
    echo "test: the scripts arm of cmd_run runs warm_npm with ensure_npm_deps loaded, before its suites"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" out="$SANDBOX/scripts-npm-out" rc=0
    E2E_GITHUB_OUT="$out" bash -c '
        source "$1"
        export_coverage_request() { :; }
        use_e2e_profile() { :; }
        stand_down_shared_host_guards() { :; }
        run_setup_step() {
            [ "$3" = warm_npm ] || return 0
            declare -F ensure_npm_deps >/dev/null || return 127
            echo warm_npm >>"$E2E_GITHUB_OUT/steps"
        }
        run_script_suites() { echo suites >>"$E2E_GITHUB_OUT/steps"; }
        mkdir -p "$E2E_GITHUB_OUT"
        cmd_run scripts-linux scripts
    ' _ "$shard" >/dev/null 2>&1 || rc=$?
    if [ "$rc" -eq 0 ] && [ "$(tr '\n' ' ' <"$out/steps" 2>/dev/null)" = "warm_npm suites " ]; then
        pass "the scripts shard installs node dependencies, then runs its suites"
    else
        fail "rc=$rc, steps='$(tr '\n' ' ' <"$out/steps" 2>&1)': check_skills and rules_for cannot import yaml or picomatch"
    fi
}

test_the_api_shard_gives_the_engine_a_gateway_identity() {
    echo "test: the api arm of cmd_run runs the e2e engine under its own gateway"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" arm
    arm="$(sed -n '/^cmd_run()/,/^}/p' "$shard" | sed -n '/^        api)/,/;;/p')"
    if printf '%s' "$arm" | grep -q 'export LUCIDOS_E2E_GATEWAY=own'; then
        pass "the api shard sets LUCIDOS_E2E_GATEWAY=own"
    else
        fail "the api shard leaves the engine without a workspace id, so a child cannot prove its source"
    fi
}

test_the_api_shard_keeps_fixture_workspaces_out_of_shared_tmp() {
    echo "test: the api arm of cmd_run puts temp folders where a coding agent may work"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" root="$SANDBOX/api-temp" lines made
    lines="$(sed -n '/^cmd_run()/,/^}/p' "$shard" | sed -n '/^        api)/,/;;/p' | grep TMPDIR)"
    # shellcheck disable=SC2016 # the child bash expands its own arguments
    made="$(RUNNER_TEMP="$root" TMPDIR=/tmp bash -c 'run() { eval "$1"; }; run "$1" && mktemp -d "$TMPDIR/tmp.XXXXXX"' _ "$lines")"
    case "$made" in
        "$root"/api/*) pass "the api shard's temp folders are under RUNNER_TEMP" ;;
        *) fail "the api shard put a temp folder at '$made', where a coding agent may refuse to start" ;;
    esac
}

# A 7 GB macOS runner after its engine build read 4.36 GB available with a
# trace of swap. The build job's codegen gate refused that for 900 s, so every
# macOS engine-cache miss failed and mobile-webkit never ran.
test_the_build_job_stands_down_the_shared_host_guards() {
    echo "test: the build and test jobs both lower the memory floor, so a runner build passes the gate"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" gate="$SCRIPT_DIR/../build-memory-gate.sh" fn
    for fn in prepare_build cmd_run; do
        if bash -c 'source "$1"; declare -f "$2"' _ "$shard" "$fn" | grep -q stand_down_shared_host_guards; then
            pass "$fn stands down the shared-host guards"
        else
            fail "$fn leaves the shared-host guards armed on a runner"
        fi
    done
    # shellcheck disable=SC2016 # the child bash expands its own arguments
    if env -u LUCIDOS_BUILD_MEMORY_GATE_PASSED_AT -u LUCIDOS_E2E_FREE_FLOOR_MIN_GB \
        HOST_PRESSURE_LEVEL_OVERRIDE=2 HOST_AVAIL_GB_OVERRIDE=4.36 HOST_SWAP_USED_GB_OVERRIDE=0.01 \
        HOST_COMPRESSOR_GB_OVERRIDE=1 HOST_PHYSMEM_GB_OVERRIDE=7 \
        bash -c 'source "$1"; stand_down_shared_host_guards; bash "$2" --once' _ "$shard" "$gate" >/dev/null 2>&1; then
        pass "the runner's reading passes the build gate"
    else
        fail "the build gate still refuses a healthy 7 GB runner"
    fi
}

# A runner checkout is a primary checkout. In a launch tree its build ignored
# the restored target/ state and the dependency cache, and compiled every crate.
test_a_runner_build_compiles_live() {
    echo "test: every shard command builds in the runner checkout, never a launch tree"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" repo="$SANDBOX/runner-checkout"
    git init -q "$repo"
    # shellcheck disable=SC2016 # the child bash expands its own arguments
    if env -u LUCIDOS_LAUNCH_TREE bash -c 'source "$1"; source "$2"; launch_tree_wanted "$3"' \
        _ "$shard" "$SCRIPT_DIR/launch_tree.sh" "$repo"; then
        fail "a shard build compiles in target/launch-tree/, away from the restored state"
    else
        pass "a shard build compiles where the target/ state was restored"
    fi
}

# A stub of GitHub's artifact API for the engine lookup. ARTIFACT_FIXTURE holds
# one "<id> <run id> <name>" line per artifact, as list_artifacts's --jq prints
# them, and $ARTIFACT_DIR/<id>/manifest is what artifact <id> unzips to.
# shellcheck disable=SC2016 # the stub is source for the child bash
GITHUB_API_STUB='
github_api() {
    case "$1" in
        *"actions/artifacts?"*"page=1") cat "$ARTIFACT_FIXTURE" ;;
        *"actions/artifacts?"*) ;;
        */zip) local id="${1%/zip}"; id="${id##*/}"
            python3 -c "import io, sys, zipfile
b = io.BytesIO(); z = zipfile.ZipFile(b, \"w\"); z.write(sys.argv[1], \"manifest\"); z.close()
sys.stdout.buffer.write(b.getvalue())" "$ARTIFACT_DIR/$id/manifest" ;;
        *) return 1 ;;
    esac
}'

# A manifest naming one real input of this checkout, Cargo.lock, at <blob>.
lookup_manifest() { # <dir> <blob>
    mkdir -p "$1"
    printf 'lucidos-engine-input-manifest\t1\nkey\tprofile\te2e\nkey\tfeatures\te2e-test-hooks\nkey\tplatform\tLinux-x86_64\nkey\trustflags\t-\nkey\ttoolchain-override\t-\nfile\t%s\tCargo.lock\n' \
        "$2" >"$1/manifest"
}

test_the_engine_lookup_names_the_newest_matching_build() {
    echo "test: the plan's engine lookup names the newest build whose manifest matches the tree"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" dir="$SANDBOX/artifacts" ghout="$SANDBOX/lookup-out" prekey real
    prekey="$(bash -c 'source "$1"; source "$2"; engine_prekey Linux-x86_64' _ "$shard" "$SCRIPT_DIR/e2e.sh")"
    real="$(git -C "$SCRIPT_DIR/../.." hash-object Cargo.lock)"
    lookup_manifest "$dir/30" 0000000000000000000000000000000000000000
    lookup_manifest "$dir/20" "$real"
    lookup_manifest "$dir/10" "$real"
    lookup_manifest "$dir/5" "$real"
    printf '%s\n' "40 400 e2e-target-$prekey-400" "35 350 e2e-target-000000000000-350" \
        "30 300 e2e-manifest-$prekey-300" "20 200 e2e-manifest-000000000000-200" \
        "10 100 e2e-manifest-$prekey-100" "5 50 e2e-manifest-$prekey-50" "4 40 e2e-target-$prekey-40" \
        >"$SANDBOX/artifact-list"
    : >"$ghout"
    rm -rf "$SANDBOX/lookup-plan"
    ARTIFACT_FIXTURE="$SANDBOX/artifact-list" ARTIFACT_DIR="$dir" GITHUB_OUTPUT="$ghout" GITHUB_REPOSITORY=example-org/example-repo \
        E2E_GITHUB_OUT="$SANDBOX/lookup-plan" \
        bash -c 'source "$1"; eval "$2"; cmd_find_engine linux' _ "$shard" "$GITHUB_API_STUB" >/dev/null 2>&1
    if grep -qx 'linux_engine_run=100' "$ghout" && grep -qx "linux_engine_artifact=e2e-engine-$prekey-100" "$ghout"; then
        pass "a mismatch and another configuration are skipped, the newest match wins"
    else
        fail "lookup wrote: $(tr '\n' ';' <"$ghout")"
    fi
    if grep -qx 'linux_target_run=400' "$ghout" && grep -qx "linux_target_artifact=e2e-target-$prekey-400" "$ghout"; then
        pass "the newest target/ state of this configuration is named"
    else
        fail "lookup wrote: $(tr '\n' ';' <"$ghout")"
    fi
    if [ "$(cat "$SANDBOX/lookup-plan/plan/engines" 2>/dev/null)" = "linux 100" ]; then
        pass "the plan artifact records which run's engine is reused"
    else
        fail "engines file: $(cat "$SANDBOX/lookup-plan/plan/engines" 2>&1)"
    fi
}

test_restored_target_state_ages_its_unchanged_inputs() {
    echo "test: a build restores the target/ state it was handed and ages from its manifest"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" root="$SANDBOX/state-root" out manifest
    manifest="$(bash -c 'source "$1"; echo "$TARGET_STATE_MANIFEST"' _ "$shard")"
    mkdir -p "$root/target/e2e"
    printf 'lucidos-engine-input-manifest\t1\n' >"$root/target/e2e/$manifest"
    echo artefact >"$root/target/e2e/libx.rlib"
    mkdir -p "$SANDBOX/state-in"
    tar -C "$root" -cf - target | zstd -q -o "$SANDBOX/state-in/e2e-target.tar.zst"
    out="$(bash -c 'source "$1"; PROJECT_DIR="$2"; E2E_GITHUB_CARGO_PROFILE=e2e
        engine_manifest_stamp_mtimes() { echo "stamp $1 $2"; }
        mkdir -p "$2"; restore_target_state "$3"; restore_target_state "$4"' \
        _ "$shard" "$SANDBOX/state-checkout" "$SANDBOX/state-in" "$SANDBOX/no-state")"
    if [ -f "$SANDBOX/state-checkout/target/e2e/libx.rlib" ] \
        && [[ "$out" == *"stamp $SANDBOX/state-checkout $SANDBOX/state-checkout/target/e2e/$manifest"* ]] \
        && [[ "$out" == *"none arrived, compiling from scratch"* ]]; then
        pass "the state is unpacked and aged, and a missing one compiles from scratch"
    else
        fail "restore printed: $out"
    fi
}

# Until ADR 0693 a build compiled in a launch tree but packed target/e2e/ from
# the checkout: an older build's outputs under a newer tree's manifest.
test_a_state_from_before_the_runner_fix_is_not_restored() {
    echo "test: a target/ state packed under the old manifest name compiles from scratch"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" root="$SANDBOX/old-state-root" out
    mkdir -p "$root/target/e2e" "$SANDBOX/old-state-in"
    printf 'lucidos-engine-input-manifest\t1\n' >"$root/target/e2e/lucidos-input-manifest"
    echo stale >"$root/target/e2e/libx.rlib"
    tar -C "$root" -cf - target | zstd -q -o "$SANDBOX/old-state-in/e2e-target.tar.zst"
    out="$(bash -c 'source "$1"; PROJECT_DIR="$2"; E2E_GITHUB_CARGO_PROFILE=e2e
        engine_manifest_stamp_mtimes() { echo stamped; }
        mkdir -p "$2"; restore_target_state "$3"' \
        _ "$shard" "$SANDBOX/old-state-checkout" "$SANDBOX/old-state-in")"
    if [ ! -e "$SANDBOX/old-state-checkout/target/e2e/libx.rlib" ] && [[ "$out" != *stamped* ]] \
        && [[ "$out" == *"compiling from scratch"* ]]; then
        pass "the stale outputs are gone and nothing is aged"
    else
        fail "restore printed: $out; left: $(ls "$SANDBOX/old-state-checkout/target/e2e" 2>&1)"
    fi
}

test_a_failed_lookup_lets_the_build_run() {
    echo "test: an engine lookup that cannot reach GitHub names nothing and does not fail"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" ghout="$SANDBOX/lookup-fail-out" rc=0
    : >"$ghout"
    rm -rf "$SANDBOX/lookup-fail-plan"
    GITHUB_OUTPUT="$ghout" GITHUB_REPOSITORY=example-org/example-repo E2E_GITHUB_OUT="$SANDBOX/lookup-fail-plan" \
        bash -c 'source "$1"; github_api() { return 1; }; cmd_find_engine macos' _ "$shard" >/dev/null 2>&1 || rc=$?
    if [ "$rc" -eq 0 ] && grep -qx 'macos_engine_run=' "$ghout" \
        && [ "$(cat "$SANDBOX/lookup-fail-plan/plan/engines" 2>/dev/null)" = "macos -" ]; then
        pass "no engine named, exit 0, so the build job runs"
    else
        fail "rc=$rc, lookup wrote: $(tr '\n' ';' <"$ghout")"
    fi
}

test_the_pinned_postgres_versions_resolve() {
    echo "test: the native Postgres reads its versions from build-headless.sh"
    local pg pgv
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh"
    pg="$(bash -c 'source "$1"; pinned_version PG_VERSION' _ "$shard")"
    pgv="$(bash -c 'source "$1"; pinned_version PGVECTOR_VERSION' _ "$shard")"
    if [[ "$pg" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] && [[ "$pgv" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
        pass "PG $pg, pgvector $pgv"
    else
        fail "read PG '$pg', pgvector '$pgv'"
    fi
}

test_each_job_warms_only_what_it_needs() {
    echo "test: the warm-up starts the Postgres image and apt only on Linux, and a browser only for a browser shard"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" got
    warm_tasks() { # <os> <suite> [<project>]
        RUNNER_TEMP="$SANDBOX/warm-runner" GITHUB_ENV="$SANDBOX/warm-env" bash -c '
            source "$1"; os="$2"; uname() { echo "$os"; }
            e2e_warm_start() { printf "%s " "$1"; }
            cmd_warm "$3" "$4"' _ "$shard" "$@" 2>/dev/null
    }
    got="$(warm_tasks Linux browser chromium)"
    if [ "$got" = "pg-image apt npm gcloud browsers " ]; then pass "a Linux browser shard: $got"; else fail "Linux browser started '$got'"; fi
    got="$(warm_tasks Linux api)"
    if [ "$got" = "pg-image apt npm gcloud " ]; then pass "a Linux API job starts no browser"; else fail "Linux api started '$got'"; fi
    got="$(warm_tasks Darwin browser mobile-webkit)"
    if [ "$got" = "npm gcloud browsers " ]; then pass "a macOS shard starts no Docker and no apt"; else fail "macOS started '$got'"; fi
    if grep -qx "LUCIDOS_E2E_WARM_DIR=$SANDBOX/warm-runner/e2e-warm" "$SANDBOX/warm-env"; then
        pass "later steps learn the warm-up directory"
    else
        fail "GITHUB_ENV holds: $(cat "$SANDBOX/warm-env" 2>/dev/null)"
    fi
}

test_the_suites_job_installs_the_browser_the_frontend_suite_drives() {
    echo "test: the suites job warms the browser before it runs the frontend suite"
    local wf="$SCRIPT_DIR/../../.github/workflows/e2e.yml" warm run
    warm="$(grep -n "e2e-github-shard.sh warm frontend" "$wf" | head -1 | cut -d: -f1)"
    run="$(grep -n 'e2e-github-shard.sh run .*suite }}"$' "$wf" | head -1 | cut -d: -f1)"
    if [ -n "$warm" ] && [ -n "$run" ] && [ "$warm" -lt "$run" ]; then
        pass "the frontend leg of the suites job warms first"
    else
        fail "no warm step before the suites run step (warm=${warm:-none} run=${run:-none})"
    fi
}

test_the_apt_warm_up_drops_the_microsoft_source() {
    echo "test: the apt warm-up removes the Microsoft source before any apt-get update"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" dir="$SANDBOX/apt-sources" log="$SANDBOX/apt-order"
    mkdir -p "$dir" "$SANDBOX/apt-conf-unused"
    : >"$dir/microsoft-prod.list"
    : >"$dir/other.list"
    rm -f "$log"
    APT_CONF_DIR="$SANDBOX/apt-conf-unused" APT_SOURCES_DIR="$dir" APT_ORDER_LOG="$log" bash -c '
        source "$1"; sudo() { if [ "$1" = pkill ]; then :; elif [ "$1" = apt-get ]; then ls "$APT_SOURCES_DIR" | tr "\n" " " >>"$APT_ORDER_LOG"; else "$@"; fi; }
        warm_apt api' _ "$shard" >/dev/null 2>&1
    if [ "$(cat "$log" 2>/dev/null)" = "other.list other.list " ] && [ ! -e "$dir/microsoft-prod.list" ]; then
        pass "apt-get ran with only other.list left"
    else
        fail "apt-get saw '$(cat "$log" 2>/dev/null)'"
    fi
}

test_the_apt_warm_up_bounds_every_network_wait() {
    echo "test: the apt warm-up sets apt timeouts and retries before any apt-get"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" dir="$SANDBOX/apt-conf" log="$SANDBOX/apt-conf-order"
    mkdir -p "$dir" "$SANDBOX/apt-conf-sources"
    rm -f "$log" "$dir"/*
    APT_CONF_DIR="$dir" APT_SOURCES_DIR="$SANDBOX/apt-conf-sources" APT_ORDER_LOG="$log" bash -c '
        source "$1"; sudo() { if [ "$1" = pkill ]; then :; elif [ "$1" = apt-get ]; then ls "$APT_CONF_DIR" | tr "\n" " " >>"$APT_ORDER_LOG"; else "$@"; fi; }
        warm_apt api' _ "$shard" >/dev/null 2>&1
    if [ "$(cat "$log" 2>/dev/null)" = "99-e2e-bounded-network 99-e2e-bounded-network " ] \
        && grep -q 'Timeout "20"' "$dir/99-e2e-bounded-network" && grep -q 'Retries "2"' "$dir/99-e2e-bounded-network"; then
        pass "apt-get ran with the timeout file in place"
    else
        fail "apt-get saw '$(cat "$log" 2>/dev/null)'"
    fi
}

test_a_stalled_apt_attempt_is_cut_off_and_retried() {
    echo "test: an apt attempt that hangs hits its deadline, and the next attempt runs"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" count="$SANDBOX/apt-attempts" out
    mkdir -p "$SANDBOX/apt-retry-conf" "$SANDBOX/apt-retry-sources"
    : >"$count"
    out="$(APT_ATTEMPT_SECONDS=1 APT_CONF_DIR="$SANDBOX/apt-retry-conf" APT_SOURCES_DIR="$SANDBOX/apt-retry-sources" \
        APT_COUNT="$count" bash -c '
        source "$1"; sudo() { [ "$1" = pkill ] || "$@"; }
        apt_chain() { echo x >>"$APT_COUNT"; [ "$(wc -l <"$APT_COUNT")" -gt 1 ] || sleep 30; }
        SECONDS=0; warm_apt api && echo "ok after ${SECONDS}s"' _ "$shard" 2>/dev/null)"
    if [ "$(wc -l <"$count")" -eq 2 ] && [[ "$out" == "ok after "[0-9]s ]]; then
        pass "the hung attempt was killed at its deadline, and the retry won ($out)"
    else
        fail "attempts $(wc -l <"$count"), output '$out'"
    fi
}

test_a_stalled_apt_attempt_leaves_no_apt_get_holding_the_lock() {
    echo "test: a failed apt attempt reaps the apt-get it left behind before the next attempt"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" log="$SANDBOX/apt-reap-log" got
    mkdir -p "$SANDBOX/apt-reap-conf" "$SANDBOX/apt-reap-sources"
    : >"$log"
    APT_ATTEMPT_SECONDS=1 APT_CONF_DIR="$SANDBOX/apt-reap-conf" APT_SOURCES_DIR="$SANDBOX/apt-reap-sources" \
        APT_LOG="$log" bash -c '
        source "$1"
        sudo() { if [ "$1" = pkill ]; then echo "$*" >>"$APT_LOG"; else "$@"; fi; }
        apt_chain() { echo chain >>"$APT_LOG"; [ "$(grep -c chain "$APT_LOG")" -gt 1 ] || sleep 30; }
        warm_apt api' _ "$shard" >/dev/null 2>&1
    got="$(tr '\n' ',' <"$log")"
    if [ "$got" = "chain,pkill -TERM -x apt-get,chain," ]; then
        pass "the survivor was reaped between the attempts"
    else
        fail "order was '$got'"
    fi
    if grep -q 'DPkg::Lock::Timeout' "$SANDBOX/apt-reap-conf/99-e2e-bounded-network"; then
        pass "apt waits for a held dpkg lock instead of failing at once"
    else
        fail "the apt config has no lock timeout"
    fi
}

test_a_shard_that_fails_its_warm_up_records_the_setup_code() {
    echo "test: a shard whose warm-up wait fails writes the setup-failure code as its rc, and a test's own code never takes it"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" out="$SANDBOX/warm-fail-out" rc=0
    E2E_GITHUB_OUT="$out" bash -c '
        source "$1"
        e2e_warm_wait() { echo "ERROR: warm-up task apt failed (exit 1)." >&2; return "$E2E_WARM_FAILED_EXIT"; }
        cmd_run api-1-1 api' _ "$shard" >/dev/null 2>&1 || rc=$?
    if [ "$rc" = "$E2E_WARM_FAILED_EXIT" ] && [ "$(cat "$out/api-1-1/api-1-1.rc")" = "$E2E_WARM_FAILED_EXIT" ]; then
        pass "the shard exits and records the setup-failure code"
    else
        fail "rc=$rc, file=$(cat "$out/api-1-1/api-1-1.rc" 2>&1)"
    fi
    if [ -f "$out/api-1-1/api-1-1.log" ] && grep -q "warm-up task apt failed" "$out/api-1-1/api-1-1.log"; then
        pass "the failed wait's message reaches the shard log, so the report can name the task"
    else
        fail "the shard log lacks the warm-up message"
    fi
}

test_a_shard_that_fails_its_host_setup_records_it() {
    echo "test: a shard whose coding-agent host setup fails writes its rc and message, so the report can name the cause"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" suite id out rc
    for suite in api browser; do
        id="$suite-1-1" out="$SANDBOX/host-setup-fail-$suite" rc=0
        E2E_GITHUB_OUT="$out" bash -c '
            source "$1"
            e2e_warm_wait() { :; }
            install_fake_claude_code() { echo "ERROR: fake Claude Code refused" >&2; return 1; }
            cmd_run "$2" "$3" chromium 1 1' _ "$shard" "$id" "$suite" >/dev/null 2>&1 || rc=$?
        if [ "$rc" = 1 ] && [ "$(cat "$out/$id/$id.rc" 2>/dev/null)" = 1 ] \
            && grep -q "fake Claude Code refused" "$out/$id/$id.log" 2>/dev/null; then
            pass "the $suite shard records the failed host setup"
        else
            fail "$suite: rc=$rc, file=$(cat "$out/$id/$id.rc" 2>&1)"
        fi
    done
}

test_a_retried_apt_attempt_leaves_the_azure_mirror() {
    echo "test: the first apt attempt keeps the image's mirror, and every retry runs against the default Ubuntu one"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" src="$SANDBOX/apt-mirror-sources" log="$SANDBOX/apt-mirror-log" got
    mkdir -p "$src" "$SANDBOX/apt-mirror-conf"
    printf 'URIs: http://azure.archive.ubuntu.com/ubuntu/\n' >"$src/ubuntu.sources"
    : >"$log"
    APT_ATTEMPT_SECONDS=5 APT_CONF_DIR="$SANDBOX/apt-mirror-conf" APT_SOURCES_DIR="$src" APT_SOURCES_LIST="$src/none" APT_LOG="$log" bash -c '
        source "$1"
        sudo() { [ "$1" = pkill ] || "$@"; }
        apt_chain() { grep -o "//[a-z.]*ubuntu.com" "$APT_SOURCES_DIR/ubuntu.sources" >>"$APT_LOG"; false; }
        warm_apt api' _ "$shard" >/dev/null 2>&1
    got="$(tr '\n' ' ' <"$log")"
    if [ "$got" = "//azure.archive.ubuntu.com //archive.ubuntu.com //archive.ubuntu.com " ]; then
        pass "attempt 1 used azure, attempts 2 and 3 the default mirror"
    else
        fail "mirrors were '$got'"
    fi
    if [ ! -e "$src/ubuntu.sources.bak" ]; then pass "the rewrite left no backup file"; else fail "a .bak file is left in the sources directory"; fi
}

test_the_apt_cache_restores_and_stashes_debs() {
    echo "test: cached .deb files are copied into apt's archive, a missing cache never fails, and the stash needs debs"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" stash="$SANDBOX/apt-stash" arch="$SANDBOX/apt-arch" rc=0
    mkdir -p "$stash" "$arch"
    : >"$stash/fonts_1.deb"
    APT_ARCHIVE_DIR="$arch" LUCIDOS_APT_STASH="$stash" bash -c 'source "$1"; sudo() { "$@"; }; restore_apt_archives' _ "$shard"
    if [ -f "$arch/fonts_1.deb" ]; then pass "a cached deb reaches the archive directory"; else fail "the deb was not restored"; fi
    APT_ARCHIVE_DIR="$arch" LUCIDOS_APT_STASH="$SANDBOX/no-such-stash" bash -c 'source "$1"; sudo() { "$@"; }; restore_apt_archives' _ "$shard" || rc=$?
    APT_ARCHIVE_DIR="$arch" bash -c 'source "$1"; sudo() { "$@"; }; restore_apt_archives' _ "$shard" || rc=$((rc + $?))
    if [ "$rc" = 0 ]; then pass "a missing or unset stash restores nothing and fails nothing"; else fail "restore returned $rc"; fi
    rm -rf "$stash"
    APT_ARCHIVE_DIR="$arch" LUCIDOS_APT_STASH="$stash" bash -c 'source "$1"; stash_apt_archives' _ "$shard"
    if [ -f "$stash/fonts_1.deb" ]; then pass "the stash receives the archive's debs"; else fail "nothing was stashed"; fi
    rc=0
    APT_ARCHIVE_DIR="$SANDBOX/apt-empty" LUCIDOS_APT_STASH="$SANDBOX/apt-stash-2" bash -c 'source "$1"; stash_apt_archives' _ "$shard" >/dev/null 2>&1 || rc=$?
    if [ "$rc" != 0 ]; then pass "an archive with no debs fails the seed, not silently"; else fail "an empty stash passed"; fi
}

test_the_apt_cache_key_names_the_runner_image_and_playwright() {
    echo "test: the apt cache key carries the runner image and the locked Playwright, and the stash path reaches the job env"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" out env_file="$SANDBOX/apt-keys-env" pw
    : >"$env_file"
    out="$(ImageOS=ubuntu24 ImageVersion=20261001.1 RUNNER_TEMP=/r GITHUB_OUTPUT=/dev/stdout GITHUB_ENV="$env_file" bash -c 'source "$1"; cmd_cache_keys' _ "$shard")"
    pw="$(bash -c 'source "$1"; locked_playwright_version' _ "$shard")"
    if [[ "$out" == *"apt=apt-archives-ubuntu24-20261001.1-playwright-$pw"* ]] && grep -qx 'LUCIDOS_APT_STASH=/r/apt-archives' "$env_file"; then
        pass "key, stash path and job env agree"
    else
        fail "keys: $out; env: $(cat "$env_file")"
    fi
}

test_a_shard_installs_only_its_own_browser() {
    echo "test: Chromium shards install the headless shell alone, and a WebKit shard WebKit alone, both at the locked Playwright"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" got pw
    pw="$(bash -c 'source "$1"; locked_playwright_version' _ "$shard")"
    [ -n "$pw" ] || fail "no locked Playwright version"
    browsers_for() {
        bash -c 'source "$1"; e2e_warm_wait() { :; }; npx() { echo "$*"; }; warm_browsers "$2"' _ "$shard" "$1"
    }
    got="$(browsers_for chromium)"
    if [ "$got" = "--yes playwright@$pw install --only-shell chromium" ]; then pass "chromium: $got"; else fail "chromium installed '$got'"; fi
    got="$(browsers_for mobile)"
    if [ "$got" = "--yes playwright@$pw install --only-shell chromium" ]; then pass "mobile: $got"; else fail "mobile installed '$got'"; fi
    local project
    for project in $(e2e_webkit_projects); do
        got="$(browsers_for "$project")"
        if [ "$got" = "--yes playwright@$pw install webkit" ]; then pass "$project: $got"; else fail "$project installed '$got'"; fi
    done
}

test_a_browser_install_refuses_an_unpinned_playwright() {
    echo "test: a lockfile with no Playwright entry fails the install before npx runs"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" project got rc=0
    project="$(mktemp -d)"
    mkdir -p "$project/crates/lucidos-app"
    printf '{"packages": {}}\n' >"$project/package-lock.json"
    got="$(bash -c 'source "$1"; PROJECT_DIR="$2"; npx() { echo "npx ran: $*"; }; install_locked_browsers webkit' _ "$shard" "$project" 2>&1)" || rc=$?
    if [ "$rc" -ne 0 ] && [[ "$got" != *"npx ran"* ]] && [[ "$got" == *"pins no Playwright version"* ]]; then
        pass "refused: $got"
    else
        fail "exit $rc, output '$got'"
    fi
    rm -rf "$project"
}

test_the_macos_cache_seed_installs_the_locked_playwright() {
    echo "test: the macOS cache seed installs WebKit at the locked Playwright"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" got
    got="$(bash -c 'source "$1"; pinned_postgres_versions() { :; }; source() { :; }; stage_runtime_fetch_postgres() { :; }; warm_npm() { :; }; npx() { echo "$*"; }; cmd_seed_macos_cache /nowhere' _ "$shard")"
    if [ "$got" = "--yes playwright@$(bash -c 'source "$1"; locked_playwright_version' _ "$shard") install webkit" ]; then
        pass "seed: $got"
    else
        fail "seed installed '$got'"
    fi
}

test_the_macos_cache_keys_name_the_pinned_builds() {
    echo "test: the macOS cache keys carry the pinned Postgres, pgvector and Playwright versions"
    local shard="$SCRIPT_DIR/../e2e-github-shard.sh" out pg pgv pw
    out="$(GITHUB_OUTPUT=/dev/stdout bash -c 'source "$1"; cmd_cache_keys' _ "$shard")"
    pg="$(bash -c 'source "$1"; pinned_version PG_VERSION' _ "$shard")"
    pgv="$(bash -c 'source "$1"; pinned_version PGVECTOR_VERSION' _ "$shard")"
    pw="$(bash -c 'source "$1"; locked_playwright_version' _ "$shard")"
    if [[ "$out" == *"postgres_dir=postgresql-$pg-aarch64-apple-darwin"* ]] \
        && [[ "$out" == *"postgres=postgresql-$pg-aarch64-apple-darwin-pgvector-$pgv"* ]] \
        && [[ "$out" == *"playwright=$pw"* ]] && [ -n "$pw" ]; then
        pass "keys: $(printf '%s' "$out" | tr '\n' ' ')"
    else
        fail "keys were: $out"
    fi
}

if [ -n "$HAVE_RELEASE_TREE" ]; then
    test_the_pushed_commit_is_stripped_parentless_and_generic
    test_the_scan_refuses_a_planted_token
    test_an_unloadable_denylist_refuses
    test_a_named_commit_is_what_gets_stripped
    # The sweep lists branches through release_tree.sh.
    test_the_sweep_removes_only_old_finished_run_branches
else
    echo "skipped: the commit and sweep tests need scripts/lib/release_tree.sh, which the mirror does not ship"
fi
test_only_run_branches_qualify
test_delete_refuses_anything_but_a_run_branch
test_stopping_a_run_survives_a_broken_stderr
test_the_push_goes_through_the_mirror_door
test_the_handoff_defaults_to_github
test_help_starts_nothing
test_the_handoff_stays_local_when_asked_or_inherited
test_the_handoff_falls_back_only_without_github
test_an_agent_sandbox_runs_locally_like_any_host
test_a_filtered_run_stays_here_and_runs_lean
test_an_eligible_run_never_waits_on_a_busy_host
test_a_real_verdict_is_never_retried_on_github
test_a_pinned_run_keeps_its_waits
test_a_project_pins_the_run_here
test_the_local_leg_seam_reruns_the_script_with_the_leg_environment
test_an_unreachable_github_keeps_its_waits
test_an_unfiltered_run_still_goes_to_github
test_the_unavailable_reason_names_each_precondition
test_the_preflight_offers_local_only_where_it_exists
test_the_run_lookup_reports_what_gh_said
test_the_main_check_selection_has_no_fallback
test_attach_takes_a_run_and_its_branch_for_the_main_check_only
test_dispatch_only_leaves_the_run_for_settlement
if [ -n "$HAVE_RELEASE_TREE" ]; then
    test_dispatch_only_succeeds_in_a_read_only_repo
fi
test_the_report_matches_the_local_tally_and_exit_codes
test_the_report_lists_every_shard_verdict_with_its_reason
test_the_report_counts_the_engine_suite
test_a_refused_build_is_no_verdict_and_a_failure_outranks_it
test_a_failed_setup_is_no_verdict_and_a_failure_outranks_it
test_a_run_with_no_verdict_is_rerun_once
test_a_rerun_starts_a_new_attempt_before_the_driver_waits
test_a_rerun_report_reads_the_shards_of_both_attempts
test_the_run_state_reads_both_answers_and_the_rate_limit
test_the_poll_speeds_up_once_a_test_job_starts
test_the_wait_marks_the_start_of_the_tests_once
test_the_wait_gives_up_with_no_verdict
test_the_wait_polls_its_own_run_adaptively
test_the_timings_record_reuse_and_job_times
test_a_detach_leaves_a_found_run_going_and_cancels_one_not_found
test_download_requires_an_explicit_account
test_a_second_download_replaces_a_partial_one
test_only_a_coverage_request_turns_coverage_on
test_every_suite_sees_the_coverage_request
test_the_coverage_map_is_replaced_only_when_every_chromium_shard_reported
test_the_plan_runs_the_main_check_suites_on_both_platforms
test_the_crates_job_runs_every_crate_suite_past_a_failure
test_the_frontend_job_runs_both_checks_past_a_failure
test_the_report_counts_the_frontend_suite
test_the_scripts_job_hides_the_runner_settings
test_the_scripts_job_hides_what_the_e2e_library_exports
test_confinement_has_its_own_job_and_keeps_the_verdict
test_the_plan_puts_webkit_on_macos_and_respects_test_ignore
test_the_plan_gives_desktop_webkit_one_macos_shard
test_only_tagged_specs_stay_on_the_local_leg
test_a_commit_from_before_desktop_webkit_does_not_get_that_project
test_a_named_commit_routes_the_specs_it_holds
test_a_spec_file_among_playwright_args_is_a_selection
test_the_suites_job_installs_the_browser_the_frontend_suite_drives
test_the_plan_refuses_a_real_claude_code_spec
test_the_fake_installs_only_on_a_runner_and_never_over_a_claude
test_the_runner_checkout_gets_a_main_and_an_existing_one_never_moves
test_every_suite_that_spawns_a_coding_agent_prepares_the_host
test_the_runner_lifts_the_apparmor_namespace_restriction_for_agents
test_the_scripts_shard_installs_the_node_dependencies_its_suites_import
test_the_api_shard_gives_the_engine_a_gateway_identity
test_the_api_shard_keeps_fixture_workspaces_out_of_shared_tmp
test_the_build_job_stands_down_the_shared_host_guards
test_a_runner_build_compiles_live
test_a_state_from_before_the_runner_fix_is_not_restored
test_a_build_over_twice_its_median_prints_a_notice
test_the_pinned_postgres_versions_resolve
test_the_engine_lookup_names_the_newest_matching_build
test_a_failed_lookup_lets_the_build_run
test_restored_target_state_ages_its_unchanged_inputs
test_each_job_warms_only_what_it_needs
test_the_apt_warm_up_drops_the_microsoft_source
test_the_apt_warm_up_bounds_every_network_wait
test_a_stalled_apt_attempt_is_cut_off_and_retried
test_a_stalled_apt_attempt_leaves_no_apt_get_holding_the_lock
test_a_shard_that_fails_its_warm_up_records_the_setup_code
test_a_shard_that_fails_its_host_setup_records_it
test_a_retried_apt_attempt_leaves_the_azure_mirror
test_the_apt_cache_restores_and_stashes_debs
test_the_apt_cache_key_names_the_runner_image_and_playwright
test_a_shard_installs_only_its_own_browser
test_a_browser_install_refuses_an_unpinned_playwright
test_the_macos_cache_seed_installs_the_locked_playwright
test_the_macos_cache_keys_name_the_pinned_builds

echo ""
echo "Passed: $PASS  Failed: $FAIL"
[ "$FAIL" -eq 0 ]

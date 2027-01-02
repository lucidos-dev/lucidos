# shellcheck shell=bash
# Picks the folder the engine tests put their fixtures in.
#
# Two places break tests that are fine anywhere else:
#   - a folder inside a git repository, for tests that need to be outside one,
#   - a folder this process cannot write, as `/tmp` is in an agent session.
#
# A coding-agent thread's own scratch is fit: the sandbox opens it to the
# process whose TMPDIR names it (ADR 0982).
#
# `$HOME/.cache` is the fallback because the agent sandbox keeps it writable on
# every platform. It is also short enough for a Unix socket path.

TEST_TMPDIR_IN_GIT="is inside a git repository"

# Why <dir> cannot hold test fixtures. Prints nothing when it can.
test_tmpdir_problem() { # <dir>
    local real probe
    if ! real="$(cd -- "$1" 2>/dev/null && pwd -P)"; then
        echo "is not a folder"
        return 0
    fi
    if ! probe="$(mktemp -d "$real/.lt.XXXXXX" 2>/dev/null)"; then
        echo "is not writable"
        return 0
    fi
    rmdir -- "$probe"
    if env -u GIT_DIR -u GIT_WORK_TREE git -C "$real" rev-parse --git-dir >/dev/null 2>&1; then
        echo "$TEST_TMPDIR_IN_GIT"
    fi
}

# Sets TEST_TMPDIR, and TEST_TMPDIR_OWNED when the caller must remove it.
# A fit TMPDIR is used as it is, so a run outside an agent session is unchanged.
pick_test_tmpdir() {
    local inherited="${TMPDIR:-/tmp}" cache="${HOME:-}/.cache" problem fallback_problem
    TEST_TMPDIR_OWNED=""
    problem="$(test_tmpdir_problem "$inherited")"
    if [ -z "$problem" ]; then
        TEST_TMPDIR="$inherited"
        return 0
    fi
    [ -z "${HOME:-}" ] || mkdir -p -- "$cache" 2>/dev/null || true
    fallback_problem="$(test_tmpdir_problem "$cache")"
    # A home folder kept in git leaves no folder outside one, and only the few
    # tests that need that fail there.
    if [ -n "$fallback_problem" ] && [ "$problem" = "$TEST_TMPDIR_IN_GIT" ]; then
        TEST_TMPDIR="$inherited"
        echo "[test] warning: $inherited $problem, so tests that need to be outside one fail" >&2
        return 0
    fi
    if [ -n "$fallback_problem" ]; then
        echo "ERROR: no folder for test fixtures." >&2
        echo "       $inherited $problem." >&2
        echo "       $cache $fallback_problem." >&2
        echo "       Set TMPDIR to a writable folder outside any git repository." >&2
        return 1
    fi
    TEST_TMPDIR="$(mktemp -d "$cache/lt.XXXXXX")" || return 1
    TEST_TMPDIR_OWNED="$TEST_TMPDIR"
    echo "[test] fixtures go in $TEST_TMPDIR: $inherited $problem"
}

# A test can leave a read-only folder behind, which rm alone cannot empty.
remove_test_tmpdir() {
    [ -n "${TEST_TMPDIR_OWNED:-}" ] || return 0
    rm -rf -- "$TEST_TMPDIR_OWNED" 2>/dev/null && return 0
    find "$TEST_TMPDIR_OWNED" -type d -exec chmod u+rwx {} \; 2>/dev/null || true
    rm -rf -- "$TEST_TMPDIR_OWNED" || echo "[test] could not remove $TEST_TMPDIR_OWNED" >&2
}

#!/bin/bash
# Run: ./scripts/lib/test_tmpdir_test.sh
set -u

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/lib/test_tmpdir.sh
source "$SCRIPT_DIR/test_tmpdir.sh"

# This suite may run in an agent session too, so its fixtures need a fit folder.
pick_test_tmpdir >/dev/null || exit 1
SUITE_OWNED="$TEST_TMPDIR_OWNED"
made="$(mktemp -d "$TEST_TMPDIR/tt.XXXXXX")" || exit 1
TOP="$(cd "$made" && pwd -P)" || exit 1
cleanup() {
    chmod -R u+rwx "$TOP"
    rm -rf "$TOP"
    TEST_TMPDIR_OWNED="$SUITE_OWNED"
    remove_test_tmpdir
}
trap cleanup EXIT

PASS=0
FAIL=0
check() { # <what> <expected> <actual>
    if [ "$2" = "$3" ]; then
        echo "  ok:   $1"
        PASS=$((PASS + 1))
    else
        echo "  FAIL: $1: expected '$2', got '$3'"
        FAIL=$((FAIL + 1))
    fi
}

mkdir -p "$TOP/fit" "$TOP/scratch/.lucidos-thread-scratch" "$TOP/repo/sub" "$TOP/locked" \
    "$TOP/home"
git -C "$TOP/repo" init -q
chmod 500 "$TOP/locked"

check "a plain folder is fit" "" "$(test_tmpdir_problem "$TOP/fit")"
check "the probe leaves nothing behind" "" "$(ls -A "$TOP/fit")"
check "a thread's own scratch is fit" "" "$(test_tmpdir_problem "$TOP/scratch")"
check "a folder in a repository is refused" "is inside a git repository" \
    "$(test_tmpdir_problem "$TOP/repo/sub")"
check "a missing folder is refused" "is not a folder" "$(test_tmpdir_problem "$TOP/gone")"
if [ "$(id -u)" != 0 ]; then
    check "a read-only folder is refused" "is not writable" "$(test_tmpdir_problem "$TOP/locked")"
fi

TMPDIR="$TOP/fit" HOME="$TOP/home" pick_test_tmpdir
check "a fit TMPDIR is used as it is" "$TOP/fit" "$TEST_TMPDIR"
check "and is not the caller's to remove" "" "$TEST_TMPDIR_OWNED"
remove_test_tmpdir
check "so removing keeps it" yes "$([ -d "$TOP/fit" ] && echo yes)"

TMPDIR="$TOP/gone" HOME="$TOP/home" pick_test_tmpdir >/dev/null
check "an unfit TMPDIR falls back below ~/.cache" "$TOP/home/.cache" "$(dirname "$TEST_TMPDIR")"
mkdir "$TEST_TMPDIR/left"
touch "$TEST_TMPDIR/left/file"
chmod 500 "$TEST_TMPDIR/left"
remove_test_tmpdir
check "a read-only leftover does not stop the removal" "" "$(ls -A "$TOP/home/.cache")"

said="$(TMPDIR="$TOP/gone" HOME="$TOP/repo" pick_test_tmpdir 2>&1)"
check "no fit folder at all fails" 1 "$?"
case "$said" in
    *"$TOP/gone is not a folder"*"$TOP/repo/.cache is inside a git repository"*"Set TMPDIR"*) named=yes ;;
    *) named="$said" ;;
esac
check "and names both folders and the way out" yes "$named"

said="$(TMPDIR="$TOP/repo/sub" HOME="$TOP/repo" pick_test_tmpdir 2>&1 && echo "picked")"
case "$said" in
    *"warning: $TOP/repo/sub is inside a git repository"*picked) warned=yes ;;
    *) warned="$said" ;;
esac
check "a home folder kept in git warns instead" yes "$warned"

echo "test_tmpdir_test.sh: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]

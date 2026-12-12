#!/usr/bin/env bash
#
# sync-installer-libs.sh: rewrite the inlined helper-lib blocks in the two front
# doors (install.sh, uninstall.sh) from scripts/lib, or check they match.
#
#   ./scripts/sync-installer-libs.sh            # rewrite every block in place
#   ./scripts/sync-installer-libs.sh --check    # exit 1 on any drift
#   ./scripts/sync-installer-libs.sh [--check] <repo-root>   # a fixture tree
#
# A piped `curl … | sh` must run only what its reader can read, so neither
# front door fetches or sources a helper lib. Each carries its libs inline,
# between a pair of markers:
#
#   # >>> inlined from scripts/lib/<name>.sh (generated: ...)
#   ...the lib, byte for byte...
#   # <<< inlined from scripts/lib/<name>.sh
#
# The markers are the one list of which lib goes where: add a block by writing
# an empty marker pair, then run this script. Edit the lib, never the block.
#
# A lib that sources anything is refused: an inlined copy has no directory to
# source from, so it may only define functions and assign variables.
#
# `/harden` runs `--check` (scripts/lib/harden_suites.sh). Tested by
# scripts/lib/sync_installer_libs_test.sh.

set -euo pipefail

FRONT_DOORS="install.sh uninstall.sh"
BEGIN_PREFIX="# >>> inlined from "
END_PREFIX="# <<< inlined from "
BEGIN_SUFFIX=" (generated: edit the lib, then run scripts/sync-installer-libs.sh)"

mode="write"
root=""
while [ $# -gt 0 ]; do
    case "$1" in
        --check) mode="check" ;;
        -h|--help) sed -n '2,25p' "$0"; exit 0 ;;
        -*) echo "ERROR: unknown flag $1" >&2; exit 2 ;;
        *) root="$1" ;;
    esac
    shift
done
if [ -z "$root" ]; then
    root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
fi

# lib_refusal <lib-path>: print why <lib-path> cannot be inlined, or nothing.
lib_refusal() {
    local lib="$1" hit
    [ -f "$lib" ] || { printf 'it does not exist'; return 0; }
    hit="$(grep -nE '^[[:space:]]*(source|\.)[[:space:]]' "$lib" | head -1 || true)"
    if [ -n "$hit" ]; then
        printf 'it sources another file (line %s); an inlined lib may only define' "$hit"
        return 0
    fi
    hit="$(grep -nE "^($BEGIN_PREFIX|$END_PREFIX)" "$lib" | head -1 || true)"
    if [ -n "$hit" ]; then
        printf 'it contains an inline marker (line %s)' "$hit"
    fi
}

# render <front-door>: print <front-door> with every block regenerated.
render() {
    local door="$1"
    awk -v root="$root" -v door="$door" \
        -v bp="$BEGIN_PREFIX" -v ep="$END_PREFIX" -v bs="$BEGIN_SUFFIX" '
        function fail(msg) { printf "ERROR: %s: %s\n", door, msg > "/dev/stderr"; bad = 1; exit 1 }
        index($0, bp) == 1 {
            if (lib != "") fail("line " NR " opens a block inside the block for " lib)
            lib = substr($0, length(bp) + 1)
            sub(/ .*/, "", lib)
            if (lib !~ /^scripts\/lib\/[A-Za-z0-9_]+\.sh$/) fail("line " NR " names no scripts/lib/<name>.sh")
            print bp lib bs
            path = root "/" lib
            while ((rc = (getline line < path)) > 0) print line
            if (rc < 0) fail("cannot read " lib)
            close(path)
            next
        }
        index($0, ep) == 1 {
            if (lib == "") fail("line " NR " closes a block that was never opened")
            if ($0 != ep lib) fail("line " NR " closes " substr($0, length(ep) + 1) " inside the block for " lib)
            print
            lib = ""
            next
        }
        lib == "" { print }
        END { if (!bad && lib != "") fail("the block for " lib " is never closed") }
    ' "$root/$door"
}

status=0
for door in $FRONT_DOORS; do
    [ -f "$root/$door" ] || { echo "ERROR: $root/$door not found" >&2; exit 1; }
    libs="$(sed -n "s|^$BEGIN_PREFIX\\(scripts/lib/[A-Za-z0-9_]*\\.sh\\).*|\\1|p" "$root/$door")"
    if [ -z "$libs" ]; then
        echo "ERROR: $door has no '$BEGIN_PREFIX' block. Every front door inlines its libs." >&2
        exit 1
    fi
    for lib in $libs; do
        why="$(lib_refusal "$root/$lib")"
        if [ -n "$why" ]; then
            echo "ERROR: cannot inline $lib into $door: $why." >&2
            exit 1
        fi
    done

    rendered="$(mktemp)"
    render "$door" > "$rendered" || { rm -f "$rendered"; exit 1; }
    if cmp -s "$rendered" "$root/$door"; then
        rm -f "$rendered"
        continue
    fi
    if [ "$mode" = "check" ]; then
        echo "DRIFT: $door's inlined libs differ from scripts/lib:" >&2
        diff -u "$root/$door" "$rendered" | head -40 >&2 || true
        echo "       Run ./scripts/sync-installer-libs.sh and commit the result." >&2
        status=1
    else
        # cat, not mv: keep the front door's own mode bits and inode.
        cat "$rendered" > "$root/$door"
        echo "synced $door"
    fi
    rm -f "$rendered"
done
exit "$status"

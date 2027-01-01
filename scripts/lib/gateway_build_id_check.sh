#!/usr/bin/env bash
# Checks that `lucidos-gateway --build-id` follows every gateway crate.
#
# For the gateway and each `lucidos-gateway-*` path dependency it names, the
# check appends a comment to one source file, rebuilds and expects a new ID.
# Restoring the file must bring the old ID back. It runs once with Git and once
# with Git hidden, which exercises the build script's no-Git fallback. A
# rebuild with no change must keep the ID. With Git, editing an untracked file
# whose name Git would quote must also change the ID.
#
# Not hermetic: it builds the real binary and edits tracked files, restoring
# each one on exit. Run it from a checkout with no other cargo build running.
#
# Usage: scripts/lib/gateway_build_id_check.sh
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
cd "$root"

edited=""
backup=$(mktemp)
fixture="crates/lucidos-gateway/src/build-id-check-ø.txt"
# Set only once the check has created the fixture, so the trap never removes
# a file it did not create.
untracked=""
restore() {
    if [ -n "$edited" ]; then
        cp "$backup" "$edited"
        edited=""
    fi
}
trap 'restore; rm -f "$backup" "$untracked"' EXIT

build_id() {
    cargo run --quiet --locked -p lucidos-gateway -- --build-id
}

# The crate directories the build ID must cover, relative to the root.
crate_dirs() {
    cargo metadata --locked --no-deps --format-version 1 | python3 -c '
import json, os, sys
meta = json.load(sys.stdin)
root = meta["workspace_root"]
gateway = next(p for p in meta["packages"] if p["name"] == "lucidos-gateway")
dirs = [os.path.dirname(gateway["manifest_path"])]
dirs += [d["path"] for d in gateway["dependencies"]
         if d["name"].startswith("lucidos-gateway-") and d.get("path") and d["kind"] is None]
for d in dict.fromkeys(dirs):
    print(os.path.relpath(d, root))
'
}

source_file() { # <crate dir>
    if [ -f "$1/src/lib.rs" ]; then echo "$1/src/lib.rs"; else echo "$1/src/main.rs"; fi
}

failures=0
fail() {
    echo "FAIL: $*" >&2
    failures=$((failures + 1))
}

check_mode() { # <label>
    local label=$1 dir file before again after restored
    # The build script reruns on a source change, not on an environment change.
    touch "$(source_file crates/lucidos-gateway)"
    before=$(build_id)
    again=$(build_id)
    [ "$before" = "$again" ] || fail "$label: a no-op rebuild changed the ID ($before -> $again)"
    echo "$label: baseline $before"
    while IFS= read -r dir; do
        file=$(source_file "$dir")
        cp "$file" "$backup"
        edited=$file
        printf '\n// gateway build ID check\n' >> "$file"
        after=$(build_id)
        restore
        restored=$(build_id)
        if [ "$after" = "$before" ]; then
            fail "$label: an edit in $file left the ID at $before"
        else
            echo "$label: $dir changes the ID ($after)"
        fi
        [ "$restored" = "$before" ] || fail "$label: restoring $file gave $restored, not $before"
    done < <(crate_dirs)
}

check_untracked() {
    local first second
    if [ -e "$fixture" ] || [ -L "$fixture" ]; then
        fail "git: $fixture already exists, so the untracked-file case did not run"
        return
    fi
    untracked=$fixture
    echo one > "$untracked"
    first=$(build_id)
    echo two > "$untracked"
    second=$(build_id)
    rm -f "$untracked"
    untracked=""
    if [ "$first" = "$second" ]; then
        fail "git: an edit in untracked $fixture left the ID at $first"
    else
        echo "git: untracked $fixture changes the ID ($second)"
    fi
}

check_mode git
check_untracked
GIT_DIR=/nonexistent check_mode no-git
# Leave the binary stamped with the Git ID. Only a source change reruns the
# build script, so touch one first.
touch "$(source_file crates/lucidos-gateway)"
build_id >/dev/null

if [ "$failures" -gt 0 ]; then
    echo "$failures build ID check(s) failed" >&2
    exit 1
fi
echo "every gateway crate changes the build ID, with and without Git"

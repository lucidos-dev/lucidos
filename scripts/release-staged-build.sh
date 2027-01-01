#!/usr/bin/env bash
# release-staged-build.sh: publish a staged engine build once its frontend is
# there.
#
#   release-staged-build.sh <launch-dir>
#
# A build in a source store leaves its binaries in <launch-dir>/staged. This
# script moves them into <launch-dir>, where the next switch finds them. So no
# engine is ever offered without a frontend that fits it.
#
# Two folders count: the one of the staged engine's own commit, and the build
# target's while the staged engine covers the target. An older folder never
# does.
#
# It runs from the store's build tree and holds tree.lock.
#
# Exit status: 0 when the staged build was published or none was left, 3 when
# it still waits for its frontend, 1 on an error.
# Tested by scripts/lib/store_frontend_test.sh.

set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_DIR="$(dirname "$SCRIPT_DIR")"

# shellcheck source=scripts/lib/workspace.sh
source "$SCRIPT_DIR/lib/workspace.sh"

LAUNCH_DIR="${1:?usage: release-staged-build.sh <launch-dir>}"
STILL_WAITS=3

STORE="$(source_store_above "$PROJECT_DIR")"
if [ -z "$STORE" ]; then
    echo "ERROR: $PROJECT_DIR is not in a source store" >&2
    exit 1
fi

own_folder_is_there() { # <engine>
    local id folder
    id="$("$1" --build-id 2>/dev/null)" || return 1
    id="${id%%-*}"
    case "$id" in "" | src*) return 1 ;; esac
    for folder in "$STORE/dists/$id"*; do
        [ ! -f "$folder/index.html" ] || return 0
    done
    return 1
}

frontend_is_there() { # <engine>
    local program target
    own_folder_is_there "$1" && return 0
    [ "$(published_build_state "$1")" = current ] || return 1
    program="$(source_store_program "$STORE")" || return 1
    target="$("$program" target "$(checkout_dir)")" || return 1
    [ -n "$target" ] && [ -f "$STORE/dists/$target/index.html" ]
}

release() {
    local staged with_window=""
    staged="$(staged_build_dir "$LAUNCH_DIR")"
    [ -x "$staged/lucidos-engine" ] || return 0
    frontend_is_there "$staged/lucidos-engine" || return "$STILL_WAITS"
    [ ! -f "$staged/lucidos-app" ] || with_window=1
    publish_all_launch_binaries "$staged" "$LAUNCH_DIR" "$with_window" || return 1
    rm -rf "$staged"
}

launch_tree_locked "$STORE/tree.lock" release

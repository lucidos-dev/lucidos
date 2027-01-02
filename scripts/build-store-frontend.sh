#!/usr/bin/env bash
# build-store-frontend.sh: build the frontend of a source store's build target.
#
# It runs from one of the store's trees, never from a checkout. The build-watch
# starts it when the target moves, a launch starts it before it switches, and an
# engine starts it when no build-watch runs.
#
# It holds frontend.lock from the first read to the publish. So one folder,
# dists/<commit>, always comes from exactly one commit, and never changes later.
# A target that already has its folder costs nothing.
#
# INVARIANT: The build steps inherit the lock's descriptor. A Vite whose parent
# was killed then keeps the lock, and no second build moves the tree under it.
#
# frontend-build.json in the store records the last build, and
# frontend-build.log its output. crates/lucidos-app/dist is a link to the newest
# published folder.
#
# Generated files come from the engine's own program. So a target that needs a
# new engine waits for that build, and compiles nothing here.
#
# Exit status: 0 when the target has its folder, 5 when it waits for the engine
# build, 1 when its build failed.
# Tested by scripts/lib/store_frontend_test.sh.

set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_DIR="$(dirname "$SCRIPT_DIR")"
SCRIPT_NAME="build-store-frontend.sh"
FRONTEND_DIR="$PROJECT_DIR/crates/lucidos-app"

# shellcheck source=scripts/lib/workspace.sh
source "$SCRIPT_DIR/lib/workspace.sh"

STORE="$(source_store_above "$PROJECT_DIR")"
if [ -z "$STORE" ]; then
    echo "ERROR: $PROJECT_DIR is not in a source store" >&2
    exit 1
fi
CHECKOUT="$(checkout_dir)" || exit 1
protected_build_env "$STORE" "$PROJECT_DIR" || exit 1
LOG="$STORE/frontend-build.log"
BUILD_ID="${LUCIDOS_BUILD_WATCH_BUILD_ID:-$$-1-$(date +%s)}"

LOCK_FD=4

# A step returns this when the target moved on while the step waited.
TARGET_MOVED=4

record() { # <commit> <building|waiting|ok|failed> [stage]
    node "$SCRIPT_DIR/lib/record_frontend_build.mjs" "$STORE" "$1" "$2" "$BUILD_ID" "${3:-}" "$LOG"
}

# INVARIANT: A rename replaces the link, so a reader always finds a whole folder.
point_dist_at() { # <commit>
    perl -e '
        my ($to, $link) = @ARGV;
        my $new = "$link.new.$$";
        symlink($to, $new) && rename($new, $link) or die "build-store-frontend: $link: $!\n";
    ' "$STORE/dists/$1" "$FRONTEND_DIR/dist" || return 1
    note_published
}

# The build-watch asks which of its builds dist/ stands for.
note_published() {
    local watch="$FRONTEND_DIR/.build-watch"
    mkdir -p "$watch" && echo "$BUILD_ID" >"$watch/published"
}

install_dependencies() {
    local want stamp root
    root="$(_resolve_npm_install_root "$FRONTEND_DIR")"
    stamp="$root/node_modules/.lucidos-deps-stamp"
    want="$(_deps_fingerprint "$root")"
    [ "$(cat "$stamp" 2>/dev/null)" != "$want" ] || return 0
    echo "Installing the frontend's dependencies..."
    npm --prefix "$root" ci || npm --prefix "$root" ci || return 1
    echo "$want" >"$stamp"
}

has_rendering() {
    "$SCRIPT_DIR/codegen.sh" --cache-dir >/dev/null 2>&1
}

# Whether a finished engine build, published or staged, covers the target.
engine_covers_target() {
    local engine
    for engine in "$STORE"/tree/.launch/*/*/{,staged/}lucidos-engine; do
        [ -x "$engine" ] || continue
        [ "$(published_build_state "$engine")" != current ] || return 0
    done
    return 1
}

wait_for_engine() { # <commit>
    echo "The frontend of $1 waits for the engine build"
    [ ! -f "$FRONTEND_DIR/dist/index.html" ] || note_published || return 1
    record "$1" waiting || return 1
    return "$FRONTEND_WAITS_FOR_ENGINE"
}

# Only the build tree has a warm target folder, so it renders for both trees.
# The store's cache is keyed by content, and both trees read it.
render_in_build_tree() { # <commit>
    has_rendering && return 0
    local program tree="$STORE/tree"
    program="$(source_store_program "$STORE")" || return 1
    [ "$("$program" advance "$CHECKOUT" --lock-held)" = "$1" ] || return "$TARGET_MOVED"
    (
        PROJECT_DIR="$tree" LAUNCH_TREE="$tree" LAUNCH_STORE="$STORE" LAUNCH_TREE_REFRESH=""
        [ -d "$tree/target/debug" ] || [ ! -d "$tree/target/local-release" ] || RELEASE=1
        run_engine_cargo_build || exit 1
        CARGO_TARGET_DIR="$tree/target" "$tree/scripts/codegen.sh" --fill-cache \
            --bin "$tree/target/$(engine_build_profile)/lucidos-codegen"
    ) || return 1
    has_rendering
}

# An engine build renders these files too, under the tree lock. So a change that
# needs both waits for that build here, instead of compiling twice.
generate_inputs() { # <commit>
    if ! has_rendering; then
        # Cargo can start a daemon, which would keep the lock for good.
        launch_tree_locked "$STORE/tree.lock" render_in_build_tree "$1" 4>&- || return $?
    fi
    "$SCRIPT_DIR/codegen.sh" --cached-only
}

fail_at() { # <commit> <stage>
    record "$1" failed "$2"
    return 1
}

run_vite() { # <folder>
    local vite
    cd "$FRONTEND_DIR" || return 1
    vite="$(node -p 'require("path").join(require("path").dirname(require.resolve("vite/package.json")), "bin/vite.js")')" \
        || return 1
    # Vite reports a chunk over its budget, and does not fail, for the parent
    # that LUCIDOS_DEV_BUILD_WATCH names.
    LUCIDOS_ATOMIC_DIST=1 LUCIDOS_DIST_FOLDER="$1" LUCIDOS_BUILD_WATCH_BUILD_ID="$BUILD_ID" \
        sh -c 'LUCIDOS_DEV_BUILD_WATCH=$$ node "$1" build; exit $?' sh "$vite"
}

build_commit() { # <commit>
    local commit="$1" folder="$STORE/dists/$1" rc=0
    if [ ! -f "$folder/index.html" ]; then
        has_rendering || engine_covers_target || { wait_for_engine "$commit"; return; }
        record "$commit" building
        echo "Building the frontend of $commit"
        install_dependencies || { fail_at "$commit" install; return 1; }
        generate_inputs "$commit" || rc=$?
        [ "$rc" -ne "$TARGET_MOVED" ] || return "$rc"
        [ "$rc" -eq 0 ] || { fail_at "$commit" codegen; return 1; }
        rm -rf "${FRONTEND_DIR:?}/dist.staging"
        mkdir -p "$STORE/dists" || return 1
        (run_vite "$folder") || { fail_at "$commit" build; return 1; }
        [ -f "$folder/index.html" ] || { fail_at "$commit" publish; return 1; }
    fi
    point_dist_at "$commit" || { fail_at "$commit" publish; return 1; }
    record "$commit" ok
}

# The build itself comes from the commit it builds, so advance first.
build_target() {
    local program commit rc attempt
    program="$(source_store_program "$STORE")" || return 1
    for attempt in 1 2 3; do
        commit="$("$program" advance-frontend "$CHECKOUT" --lock-held)" || return 1
        rc=0
        LUCIDOS_BUILD_WATCH_BUILD_ID="$BUILD_ID" \
            "$STORE/frontend/scripts/$SCRIPT_NAME" --advanced "$commit" || rc=$?
        [ "$rc" -eq "$TARGET_MOVED" ] || return "$rc"
        echo "The target moved on during attempt $attempt"
    done
    echo "ERROR: the target kept moving, so no frontend was built" >&2
    return 1
}

build_target_logged() {
    build_target 2>&1 | tee "$LOG"
}

case "${1:-}" in
    --advanced) build_commit "${2:?--advanced needs a commit}" ;;
    "")
        flock_open "$LOCK_FD" "$STORE/frontend.lock" ex || exit 1
        build_target_logged
        ;;
    *)
        echo "usage: $SCRIPT_NAME" >&2
        exit 2
        ;;
esac

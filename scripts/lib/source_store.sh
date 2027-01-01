#!/usr/bin/env bash
# source_store.sh: the launch scripts' side of the *source store*.
#
# Agents can write every file of a checkout. So the owner's stack is built and
# started from the store, which they cannot write. A launch typed in the
# checkout asks the owner about the source, advances the store's build tree,
# and continues in the copy of the same script there.
#
# In the build tree PROJECT_DIR is that tree. checkout_dir names the checkout.
#
# Targets bash 3.2. Tested by source_store_test.sh.

SOURCE_STORE_LIB_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/lib/storage_root.sh
source "$SOURCE_STORE_LIB_DIR/storage_root.sh"
# shellcheck source=scripts/lib/launch_tree.sh
source "$SOURCE_STORE_LIB_DIR/launch_tree.sh"
# shellcheck source=scripts/lib/protected_build.sh
source "$SOURCE_STORE_LIB_DIR/protected_build.sh"

# INVARIANT: Never read from the environment. launch_from_source_store and the
# e2e harness set it, for a stack that may run its build in place.
STACK_RUNS_IN_PLACE=""

SOURCE_STORE_PROGRAM_NAME="lucidos-source-store"

_real_dir() { # <dir>
    (cd "$1" 2>/dev/null && env -u PWD /bin/pwd -P)
}

# The store that builds <checkout>, whether it exists or not. The name is
# lucidos_source_store::store_id, which a test there pins.
source_store_dir() { # <checkout>
    local real id
    real="$(_real_dir "$1")" || return 1
    if command -v shasum >/dev/null 2>&1; then
        id="$(printf '%s' "$real" | shasum -a 256)" || return 1
    else
        id="$(printf '%s' "$real" | sha256sum)" || return 1
    fi
    echo "$(lucidos_private_entry source-builds)/${id:0:32}"
}

# The record is written last, so a store without one was never finished.
source_store_is_ready() { # <store>
    [ -f "$1/trusted.json" ]
}

# The store that <dir> is a tree of, or nothing. `tree` builds the engine and
# `frontend` builds the served app.
source_store_above() { # <dir>
    local stores dir id
    stores="$(_real_dir "$(lucidos_private_entry source-builds)")" || return 0
    dir="$(_real_dir "$1")" || return 0
    id="${dir#"$stores/"}"
    [ "$id" != "$dir" ] || return 0
    case "$id" in
        */*/*) ;;
        */tree | */frontend) echo "${dir%/*}" ;;
    esac
}

# The checkout this launch belongs to: PROJECT_DIR, or the one behind it when
# PROJECT_DIR is a build tree.
checkout_dir() {
    local store
    store="$(source_store_above "$PROJECT_DIR")"
    if [ -n "$store" ]; then
        cat "$store/checkout"
    else
        echo "$PROJECT_DIR"
    fi
}

# The app folder whose dist/ this checkout's engines serve: the store's frontend
# tree once the store exists, except for a stack that runs in place.
frontend_source_dir() {
    local checkout store
    checkout="$(checkout_dir)" || return 1
    if [ -z "$STACK_RUNS_IN_PLACE" ]; then
        store="$(source_store_dir "$checkout")" || return 1
        if source_store_is_ready "$store"; then
            echo "$store/frontend/crates/lucidos-app"
            return 0
        fi
    fi
    echo "$checkout/crates/lucidos-app"
}

# The program that prepares and advances <store>. The store keeps its own copy
# from the last published build. A launch before the first one compiles it into
# the store, so no agent can swap it between the compile and the start.
source_store_program() { # <store>
    local store="$1" program
    program="$store/bin/$SOURCE_STORE_PROGRAM_NAME"
    if [ -x "$program" ]; then
        echo "$program"
        return 0
    fi
    program="$store/bootstrap/debug/$SOURCE_STORE_PROGRAM_NAME"
    if [ -n "$(source_store_above "$PROJECT_DIR")" ] && [ -x "$program" ]; then
        echo "$program"
        return 0
    fi
    echo "Setting up protected builds..." >&2
    ensure_storage_root "$(dirname "$store")" || return 1
    ensure_storage_root "$store" || return 1
    provision_protected_toolchain "$store" "$PROJECT_DIR" || return 1
    (
        protected_build_env "$store" "$PROJECT_DIR" && cd "$PROJECT_DIR" || exit 1
        CARGO_TARGET_DIR="$store/bootstrap" "$PROJECT_DIR/scripts/with-build-slot.sh" \
            --label "source store build" -- cargo build --locked -p lucidos-source-store >&2
    ) || return 1
    echo "$program"
}

# A `lucidos` CLI for the store's merge drivers, from a finished build in it.
_source_store_cli() { # <store>
    local cli
    for cli in "$1"/tree/.launch/*/plain/lucidos; do
        if [ -x "$cli" ]; then
            echo "$cli"
            return 0
        fi
    done
}

_shell_quoted() { # <text>
    printf "'%s'" "$(printf '%s' "$1" | sed "s/'/'\\\\''/g")"
}

# The one line that tells the owner to relaunch, and why. The build failure toast
# prints what follows `ERROR:`.
say_relaunch_needed() { # <checkout> [why]
    local script=web-dev.sh build=" -b" workspace="<workspace>"
    [ -z "${WORKSPACE:-}" ] || workspace="$(_shell_quoted "$WORKSPACE")"
    case "${ENGINE_PUBLISH_TO:-}" in
        */.launch/release/*) script=run.sh build="" ;;
    esac
    echo "ERROR: ${2:-Relaunch Lucidos to finish a security update.} In a terminal:" \
        "cd $(_shell_quoted "$1") && ./scripts/$script -w $workspace$build"
}

# Continue this launch in the build tree. Returns 0 only for a launch that runs
# where it is: one already in a build tree, one from an agent worktree, whose
# own guard decided, and the upgrade build below.
launch_from_source_store() { # <launch args...>
    local checkout="$PROJECT_DIR" store program script cli options=()
    [ -z "$(source_store_above "$checkout")" ] || return 0
    if path_is_in_cc_worktree "$checkout"; then
        STACK_RUNS_IN_PLACE=1
        return 0
    fi
    store="$(source_store_dir "$checkout")" || return 1
    script="$store/tree/scripts/$SCRIPT_NAME"

    # INVARIANT: An engine from before the store starts these two, and expects
    # its result in the checkout (docs/temporary-measures.md, "The upgrade build
    # runs in place").
    if [ -n "${ENGINE_BUILD_ONLY:-}${ENGINE_PUBLISH_TO:-}" ]; then
        if source_store_is_ready "$store"; then
            say_relaunch_needed "$checkout"
            return 1
        fi
        STACK_RUNS_IN_PLACE=1
        return 0
    fi

    if [ -n "${BUILD:-}" ]; then
        program="$(source_store_program "$store")" || return 1
        [ -z "${ASSUME_YES:-}" ] || options+=(--yes)
        cli="$(_source_store_cli "$store")"
        [ -z "$cli" ] || options+=(--cli "$cli")
        "$program" prepare "$checkout" ${options[@]+"${options[@]}"} || return 1
        launch_tree_locked "$store/tree.lock" "$program" advance "$checkout" --lock-held >/dev/null \
            || return 1
        provision_protected_toolchain "$store" "$store/tree" || return 1
    elif ! source_store_is_ready "$store" || [ ! -x "$script" ]; then
        echo "ERROR: Lucidos has no protected build of this checkout yet." \
            "Run the same command again with -b."
        return 1
    fi
    case "$WORKSPACE" in
        /*) ;;
        */*) WORKSPACE="$PWD/$WORKSPACE" ;;
    esac
    unset LUCIDOS_LAUNCH_TREE
    exec "$script" "$@" -w "$WORKSPACE"
}

# Refuse a long-lived stack that agents can replace. The entry scripts reach a
# store through launch_from_source_store, so this fires for a path that forgot.
assert_stack_is_protected() { # <program>
    local store
    [ -z "$STACK_RUNS_IN_PLACE" ] || return 0
    store="$(source_store_above "$PROJECT_DIR")"
    if [ -n "$store" ]; then
        case "$1" in "$store/tree/.launch/"*) return 0 ;; esac
    fi
    echo "ERROR: $1 is not in a protected build, so agents can replace it." >&2
    echo "       Start the workspace with ./scripts/web-dev.sh -w <workspace> -b" >&2
    return 1
}

# Keep the program that the next launch asks. Runs before the engine's publish,
# so a failure leaves every published file as it was.
publish_source_store_program() { # <uplift_dir>
    local store
    store="$(source_store_above "$PROJECT_DIR")"
    [ -n "$store" ] || return 0
    publish_launch_binary "$1/$SOURCE_STORE_PROGRAM_NAME" "$store/bin/$SOURCE_STORE_PROGRAM_NAME" || {
        echo "ERROR: could not publish $SOURCE_STORE_PROGRAM_NAME to $store/bin" >&2
        return 1
    }
    rm -rf "${store:?}/bootstrap"
    prune_protected_toolchains "$store" "$PROJECT_DIR"
}

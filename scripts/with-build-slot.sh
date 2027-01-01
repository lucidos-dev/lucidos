#!/usr/bin/env bash
# Run a heavy build under a *build slot*, degrading to a plain run when the
# broker is not there.
#
# This script RESOLVES the broker; it is not the broker. All slot semantics
# (the pool, the count, waiting, announcing) live in the `lucidos` CLI and the
# `lucidos-build-slot` crate. Shell-side locking was ruled out because macOS
# ships no `flock` binary, and that objection does not apply to a Rust binary
# taking an `fs2` flock. See docs/adr/0070-engine-owned-build-slot.md.
#
# Usage:
#   scripts/with-build-slot.sh [--label "<text>"] -- <command> [args...]
#   scripts/with-build-slot.sh [--label "<text>"] --lease
#
# A launch build takes a lease for its full body. The broker reports the
# grant to the build shell and keeps the slot while each wrapped step runs.
# Each step applies the lease's nice increment to its own process tree.
#
# The SLOT fails open, always. A plain `git clone` has no `lucidos` binary, and
# `make lint` must still work there, so a missing broker means the command runs
# unrestricted with one line on stderr. A limiter must never be the reason a
# build cannot happen.
#
# The MEMORY GATE does not fail open on a host in trouble. Before asking for a
# slot, scripts/build-memory-gate.sh waits for the host to read GO and exits 72
# when it never does (ADR 0351). It is GO on a host it cannot read, so a clone
# on Linux builds unchanged. A build waiting on memory holds no slot.
#
# The cargo prune runs after the memory gate and before the slot, once a day
# per build dir. Deletion runs in the background.
#
# Resolution order for the broker:
#   1. `lucidos` on PATH. The engine puts it there for every spawned session.
#   2. The newest `lucidos` under this checkout's `.launch/`.
#   3. The newest under the MAIN checkout's `.launch/`, found through
#      `git rev-parse --git-common-dir`. A worktree carries a full copy of
#      `scripts/`, so step 2 resolves inside the worktree, where `.launch/`
#      never exists.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_DIR="$(dirname "$SCRIPT_DIR")"

LABEL=""
if [ "${1:-}" = "--label" ]; then
    LABEL="${2:-}"
    shift 2
fi
LEASE=""
LOG_FD=1
if [ "${1:-}" = "--lease" ]; then
    LEASE=1
    LOG_FD=2
    shift
fi
if [ "${1:-}" = "--" ]; then
    shift
fi

if [ -z "$LEASE" ] && [ $# -eq 0 ]; then
    echo "with-build-slot.sh: nothing to run" >&2
    echo "usage: scripts/with-build-slot.sh [--label \"<text>\"] -- <command> [args...]" >&2
    exit 2
fi
if [ -n "$LEASE" ] && [ $# -ne 0 ]; then
    echo "with-build-slot.sh: --lease takes no command" >&2
    exit 2
fi

# The newest executable named `lucidos` under $1/.launch, or nothing.
#
# Newest wins because a checkout holds one launch dir per profile and feature
# variant (ADR 0022), and any of them can broker a slot. A `while read` loop
# rather than `mapfile`, which macOS bash 3.2 does not have.
_newest_launch_cli() {
    local root="$1" newest="" candidate
    [ -d "$root/.launch" ] || return 1
    while IFS= read -r candidate; do
        [ -x "$candidate" ] || continue
        if [ -z "$newest" ] || [ "$candidate" -nt "$newest" ]; then
            newest="$candidate"
        fi
    done < <(find "$root/.launch" -maxdepth 3 -type f -name lucidos 2>/dev/null)
    [ -n "$newest" ] || return 1
    printf '%s' "$newest"
}

# The main checkout a worktree belongs to, or nothing when git cannot say.
_main_checkout() {
    local common
    common="$(git -C "$PROJECT_DIR" rev-parse --git-common-dir 2>/dev/null)" || return 1
    [ -n "$common" ] || return 1
    case "$common" in
        /*) ;;
        *) common="$PROJECT_DIR/$common" ;;
    esac
    (cd "$common/.." 2>/dev/null && pwd) || return 1
}

# Does this `lucidos` know the verb?
#
# Load-bearing, not belt-and-braces. The engine puts the CURRENTLY PUBLISHED
# CLI on PATH for every session it spawns, so between this change landing and
# the next engine build, the `lucidos` in front of us predates `build-slot`.
# Unprobed, every `make lint` in that window died on clap's "unrecognized
# subcommand" instead of linting. Same for anyone on an older install.
_broker_knows_the_verb() {
    "$1" build-slot --help >/dev/null 2>&1
}

# The store tree that holds the CLI for a build of <dir>, after `own` when <dir>
# is in that store and `other` when it is the checkout. Prints nothing without a
# store, or when this process may not read stores.
_store_tree_for() { # <dir>
    [ -r "$SCRIPT_DIR/lib/source_store.sh" ] || return 0
    (
        # shellcheck source=scripts/lib/source_store.sh
        source "$SCRIPT_DIR/lib/source_store.sh"
        store="$(source_store_above "$1")"
        if [ -n "$store" ]; then
            echo "own $store/tree"
        elif store="$(source_store_dir "$1")" && source_store_is_ready "$store"; then
            echo "other $store/tree"
        fi
    ) 2>/dev/null
}

_resolve_broker() {
    local candidate main tree
    tree="$(_store_tree_for "$PROJECT_DIR")" || tree=""
    # A build in the store runs only the CLI that the store published, since an
    # agent could have written any other.
    if [ "$tree" != "${tree#own }" ]; then
        candidate="$(_newest_launch_cli "${tree#own }")" || return 1
        _broker_knows_the_verb "$candidate" || return 1
        printf '%s' "$candidate"
        return 0
    fi
    candidate="$(command -v lucidos 2>/dev/null)" || candidate=""
    if [ -n "$candidate" ] && _broker_knows_the_verb "$candidate"; then
        printf '%s' "$candidate"
        return 0
    fi
    candidate="$(_newest_launch_cli "$PROJECT_DIR")" || candidate=""
    if [ -n "$candidate" ] && _broker_knows_the_verb "$candidate"; then
        printf '%s' "$candidate"
        return 0
    fi
    main="$(_main_checkout)" || return 1
    tree="$(_store_tree_for "$main")" || tree=""
    for tree in "${tree#other }" "$main"; do
        [ -n "$tree" ] || continue
        candidate="$(_newest_launch_cli "$tree")" || continue
        if _broker_knows_the_verb "$candidate"; then
            printf '%s' "$candidate"
            return 0
        fi
    done
    return 1
}

if [ -z "${LUCIDOS_BUILD_SLOT_HELD:-}" ] || [ -z "${LUCIDOS_BUILD_SLOT_LEASE_NICE:-}" ]; then
    "$SCRIPT_DIR/build-memory-gate.sh" --label "${LABEL:-${1:-build lease}}" >&"$LOG_FD" || {
        rc=$?
        if [ -n "$LEASE" ]; then printf 'refused %s\n' "$rc"; fi
        exit "$rc"
    }
    LUCIDOS_BUILD_MEMORY_GATE_PASSED_AT="$(date +%s)"
    export LUCIDOS_BUILD_MEMORY_GATE_PASSED_AT
fi

# A subshell tested with `||`, so nothing in the prune can stop the build.
if [ -r "$SCRIPT_DIR/lib/stale_dep_groups.sh" ]; then
    (
        # shellcheck source=scripts/lib/stale_dep_groups.sh
        source "$SCRIPT_DIR/lib/stale_dep_groups.sh" && prune_stale_cargo_builds "$PROJECT_DIR"
    ) >&"$LOG_FD" || echo "with-build-slot.sh: the cargo prune failed, building anyway" >&2
fi

# The broker starts this command after admission. A refusal releases the slot
# without waiting while holding it. Ordinary build callers retain their policy.
if [ -z "$LEASE" ] && [ "${LUCIDOS_SLOT_RECHECK_MEMORY:-}" = 1 ]; then
    # shellcheck disable=SC2016 # the broker starts this bash after admission
    set -- bash -c '"$0" --memory && exec "$@"' "$SCRIPT_DIR/build-prerequisites.sh" "$@"
fi

if ! BROKER="$(_resolve_broker)"; then
    echo "with-build-slot.sh: no \`lucidos\` that knows \`build-slot\`, running the build unrestricted" >&2
    if [ -n "$LEASE" ]; then echo unleased; exit 0; fi
    exec "$@"
fi

if [ -n "$LEASE" ]; then
    if [[ "$("$BROKER" build-slot --help 2>/dev/null)" != *"--lease"* ]]; then
        echo unleased
        exit 0
    fi
    exec "$BROKER" build-slot --label "${LABEL:-build lease}" --lease
fi

if [ -n "$LABEL" ]; then
    exec "$BROKER" build-slot --label "$LABEL" -- "$@"
fi
exec "$BROKER" build-slot -- "$@"

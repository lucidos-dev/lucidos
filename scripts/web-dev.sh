#!/bin/bash
# Start Lucidos in browser-based development mode (ADR 0014).
#
# ── This is the DEVELOPER entry point ───────────────────────────────────────
# It optimizes for fast iteration: a DEBUG engine build by default (quick to
# compile) and a long-lived `vite build --watch` that rebuilds dist/ on every
# source change. END USERS and the one-click installer do NOT run this — they run
# scripts/run.sh, a thin wrapper that reuses this exact orchestration but flips
# two defaults for *using* Lucidos: a RELEASE engine build and a ONE-SHOT
# `vite build` (no watcher left running). The ONLY behavioural fork between the
# two is the LUCIDOS_FRONTEND_ONESHOT branch in start_vite (scripts/lib/
# workspace.sh) — keep this script's dev defaults intact; don't "fix" it to
# behave like the user launcher.
# ────────────────────────────────────────────────────────────────────────────
#
#   - PostgreSQL with pgvector in Docker
#   - Rust engine runs natively on macOS (fast iteration), serving the built
#     frontend (dist/) DIRECTLY via LUCIDOS_STATIC_DIR — no Vite in the serving
#     path. `vite build --watch` (a checkout-level singleton) just rebuilds dist/
#     on source change; the engine serves it.
#   - The standalone `lucidos-gateway` binary fronts the workspace at /<slug>/
#     and spawns + supervises the loopback engine.
#   - Supports multiple workspaces running concurrently
set -e

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_DIR="$(dirname "$SCRIPT_DIR")"
SCRIPT_NAME="web-dev.sh"

source "$SCRIPT_DIR/lib/ports.sh"
source "$SCRIPT_DIR/lib/workspace.sh"
source "$SCRIPT_DIR/lib/preflight.sh"

FRONTEND_DIR="$(frontend_source_dir)" || exit 1

cd "$PROJECT_DIR"

parse_dev_args "$@" || exit 1

# A coding-agent worktree carries a full scripts/ tree, so PROJECT_DIR above
# resolves there when this script is invoked from one — pinning the whole stack
# to a throwaway checkout. Assert here, after arg parsing (the mode decides the
# scope) but before any build or process work, rather than only at the
# LUCIDOS_STATIC_DIR choke point deeper in.
#
# --engine-build is exempt: it compiles the on-disk binary and `exit 0`s below,
# before allocate_ports and start_gateway, so it starts no long-lived process and
# exports no LUCIDOS_STATIC_DIR. That is the Apply-triggered background rebuild,
# and blocking it would break a build-only workflow that cannot pin anything.
#
# Otherwise scope by whether the MACHINE-GLOBAL gateway is in play: without
# LUCIDOS_NO_GATEWAY this script runs start_gateway (and `-b` stops and relaunches
# the running one from this checkout), so a worktree invocation is refused
# outright and the opt-out cannot buy it. --engine-only still reaches
# start_gateway, so it stays guarded. With LUCIDOS_NO_GATEWAY=1 it's a
# session-scoped direct engine — what the e2e harness uses — so the opt-out applies.
if [ -z "$ENGINE_BUILD_ONLY" ]; then
    if [ -n "${LUCIDOS_NO_GATEWAY:-}" ]; then
        assert_stack_not_worktree_pinned "$PROJECT_DIR" || exit 1
    else
        assert_stack_not_worktree_pinned "$PROJECT_DIR" gateway || exit 1
    fi
fi

check_prereqs "${ENGINE_BUILD_ONLY:+build-only}"
# A checkout's own scripts and binaries never run the owner's stack: the launch
# continues in the store's build tree.
launch_from_source_store "$@" || exit 1
resolve_workspace

# --engine-build (ADR: new-version-available/switch flow): rebuild the on-disk
# engine binary in the BACKGROUND while the running engine keeps serving — no
# kill, no respawn, no Vite. The Apply-triggered background rebuild spawns this;
# the running engine detects the new on-disk build-id and surfaces "New version
# available", and the disruptive switch respawns onto it separately. Build only,
# then exit — no postgres/ports/kill needed to compile.
#
# ABOVE allocate_ports, and that ordering is the whole point. A compile needs no
# port, yet the allocator reclaims stale listeners, kills unprotected ones,
# refuses to walk off a pinned port, and rewrites the registry. So a workspace
# whose engine.pid had gone stale read its OWN live engine as a foreign squatter
# and every background rebuild died there in under a second, before cargo, with
# a "Retry build" toast that replayed the same failure forever. Pinned by
# scripts/lib/engine_build_only_test.sh; see
# docs/plans/2026-09-18-engine-build-only-needs-no-ports.md.
if [ -n "$ENGINE_BUILD_ONLY" ]; then
    build_or_find_engine
    generate_build_outputs
    exit 0
fi

allocate_ports "$WORKSPACE"
detect_tls
if [ -n "${LUCIDOS_NO_GATEWAY:-}" ]; then
    setup_postgres
else
    setup_postgres gateway
fi
build_or_find_engine
generate_build_outputs
kill_stale_processes
swap_ports

# Gateway model by default (ADR 0014): the standalone lucidos-gateway binary
# fronts the workspace at /<slug>/ and spawns + supervises the engine.
# LUCIDOS_NO_GATEWAY=1 falls back to the legacy direct-engine model (engine on
# the user-facing port, app served at /).
if [ -n "${LUCIDOS_NO_GATEWAY:-}" ]; then
    start_engine
else
    start_gateway
fi

# In --engine-only mode, skip Vite and exit after the engine/gateway starts
# (used by the restart API). In gateway mode start_gateway already reused the
# running gateway and asked it to respawn this workspace's stack onto the
# rebuilt binary, so there's nothing more to do.
if [ -n "$ENGINE_ONLY" ]; then
    show_banner "engine-only"
    exit 0
fi

start_vite
show_banner "web"

trap 'cleanup_processes; exit 0' SIGINT SIGTERM

if [ -n "$FOLLOW_LOG" ]; then
    echo "Press Ctrl+C to stop"
    tail -n 20 -f "$ENGINE_LOG"
elif [ -n "$EXIT_AFTER_READY" ] || [ -t 1 ]; then
    # Print the listening line for confirmation, then exit
    tail -n 100 "$ENGINE_LOG" | grep -m 1 "API server listening"
    echo ""
    echo "Tail log:  tail -f $ENGINE_LOG"
    echo "Stop:      ./scripts/stop.sh -w $WORKSPACE"
else
    # A service owns the gateway lifetime, including times with no engine.
    # The gateway daemon may not be our child, so wait by liveness.
    if [ -n "${GATEWAY_PID:-}" ] && kill -0 "$GATEWAY_PID" 2>/dev/null; then
        while kill -0 "$GATEWAY_PID" 2>/dev/null; do
            sleep 1
        done
        echo "Gateway stopped unexpectedly" >&2
        exit 1
    fi
    # A restart-API spawn without a gateway follows the engine lifetime.
    # Opening a missing lock would hide an engine from before the lock.
    if [ -n "${ENGINE_SUPERVISOR_PID:-}" ]; then
        wait "$ENGINE_SUPERVISOR_PID"
    elif [ -e "$(engine_lock_path "$WORKSPACE")" ] \
        && flock_open 6 "$(engine_lock_path "$WORKSPACE")" sh; then
        flock_close 6
    fi
fi

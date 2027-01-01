#!/usr/bin/env bash
# build-watch-start.sh: the one way to start the shared frontend build-watch.
#
#   build-watch-start.sh <app-dir>
#
# The launcher's start step (start_frontend_built) and the engine's Restart
# build-watch both run it. It holds .build-watch/start.lock while it decides,
# and hands that lock to the wrapper it spawns (build_watch_exec.pl), so two
# starts never run two watchers (ADR 0438). It reads the watcher by recorded
# identity (build_watch_identity.sh state):
#   alive          reuse the running watcher;
#   orphaned       stop the orphan (build-watch-stop.sh), then start a new one;
#   gone           start a new one;
#   held_outside   start nothing: a process outside the record holds the lock;
#   unknown        start nothing: the lock probe failed.
#
# Environment:
#   LUCIDOS_BUILD_WATCH_RESTART_ID  the restart this start serves. Once it
#       holds start.lock, it starts nothing unless that request is still
#       pending in restart.json. A reuse records the reused pid there, and the
#       wrapper records the watcher it becomes (build_watch_restart.pl).
#   LUCIDOS_BUILD_WATCH_WAIT_SECS   how long the wrapper waits for watch.lock.
#   LUCIDOS_CLI_BIN                 lets the watcher raise a notification.
#
# Prints one line on stdout: `reused <pid>` or `spawned <pid> <start-token>`.
# The watcher's output goes to .build-watch/log, the previous log to log.prev.
#
# Exit status: 0 on a reuse or a spawn; 1 on an error, a failed orphan stop
# included; 2 when the lock probe failed; 3 when a process outside the record
# holds the lock; 4 when the restart request is no longer pending.

set -uo pipefail

SCRIPTS_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/lib/build_watch_identity.sh
. "$SCRIPTS_DIR/lib/build_watch_identity.sh"

APP="${1:?usage: build-watch-start.sh <app-dir>}"
APP="$(cd "$APP" && pwd)" || exit 1
DIR="$APP/.build-watch"
RESTART_ID="${LUCIDOS_BUILD_WATCH_RESTART_ID:-}"
START_FD=9

mkdir -p "$DIR" || exit 1
flock_open "$START_FD" "$DIR/start.lock" ex || exit 1

restart_record() { # <command> <args...>
    perl "$SCRIPTS_DIR/lib/build_watch_restart.pl" "$@"
}

if [ -n "$RESTART_ID" ]; then
    rc=0
    restart_record pending "$DIR" "$RESTART_ID" || rc=$?
    case "$rc" in
        0) ;;
        1)
            echo "build-watch-start: restart $RESTART_ID is no longer pending, so nothing starts" >&2
            exit 4
            ;;
        *) exit 1 ;;
    esac
fi

reuse() { # <pid>
    if [ -z "$1" ]; then
        echo "build-watch-start: the build-watch exited while this start read it" >&2
        exit 1
    fi
    if [ -n "$RESTART_ID" ]; then
        restart_record record-reuse "$DIR" "$RESTART_ID" "$1" || true
    fi
    echo "reused $1"
    exit 0
}

spawn() {
    local log="$DIR/log" pid token
    if [ -f "$log" ] && ! mv -f "$log" "$log.prev"; then
        exit 1
    fi
    # The wrapper inherits start.lock and releases it once it owns watch.lock.
    (cd "$APP" && exec perl "$SCRIPTS_DIR/lib/build_watch_exec.pl" \
            "$APP" "$DIR/watch.lock" "$DIR/pid" "$START_FD" node dev-build-watch.mjs) \
        </dev/null >"$log" 2>&1 &
    pid=$!
    token="$(proc_start_token "$pid")" || token=""
    echo "spawned $pid $token"
    exit 0
}

state="$(build_watch_leader_state "$DIR")"
if [ "$state" = orphaned ]; then
    echo "build-watch-start: the build-watch's leader is gone and its child still runs, so it is stopped first" >&2
    "$SCRIPTS_DIR/build-watch-stop.sh" "$DIR" >&2 || exit 1
    state="$(build_watch_leader_state "$DIR")"
fi

case "$state" in
    alive) reuse "$(build_watch_leader_pid "$DIR")" ;;
    gone) spawn ;;
    held_outside)
        echo "build-watch-start: a process outside the build-watch's record holds $DIR/watch.lock, so nothing starts. Run lsof $DIR/watch.lock to find it, stop it, then launch again." >&2
        exit 3
        ;;
    *)
        echo "build-watch-start: could not read $DIR/watch.lock, so nothing starts" >&2
        exit 2
        ;;
esac

#!/usr/bin/env bash
# build-watch-stop.sh: the one way to stop the shared frontend build-watch.
#
#   build-watch-stop.sh <build-watch-dir> [<pid> <start-token>]
#
# Every caller uses it: the launcher's teardown, the launcher's start timeout
# and the engine's restart timeout. The watcher ignores SIGTERM, so a bare
# `kill` no longer stops it.
#
# It signals only processes recorded with their exact start token
# (build_watch_identity.sh), and re-reads the record before each signal:
#   1. SIGUSR2 to the leader, then up to 10 s for watch.lock to free.
#   2. SIGTERM, then up to 5 s.
#   3. SIGKILL, then up to 5 s.
# Steps 2 and 3 go to the leader's process group while the leader matches and
# leads its group, else to each matching recorded child by pid. A lock probe or
# waiter is neither, so it never gets a signal.
#
# The optional <pid> and <start-token> name a wrapper that has not yet taken
# watch.lock, so it has published no pid file. It is signalled while it matches.
#
# Exit status: 0 once nothing recorded runs and watch.lock is free. 1 when the
# lock is still held by a process outside the record, or the stop failed.

set -uo pipefail

SCRIPTS_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/lib/build_watch_identity.sh
. "$SCRIPTS_DIR/lib/build_watch_identity.sh"

DIR="${1:?usage: build-watch-stop.sh <build-watch-dir> [<pid> <start-token>]}"
EXPLICIT_PID="${2:-}"
EXPLICIT_TOKEN="${3:-}"
if [ -n "$EXPLICIT_PID" ] && [ -z "$EXPLICIT_TOKEN" ]; then
    echo "build-watch-stop: a pid needs its start token" >&2
    exit 2
fi

POLL_SECS=0.2

# _leads_own_group <pid>: whether <pid> is its process group's leader, so a
# group signal cannot reach whoever started it.
_leads_own_group() {
    local pgid
    pgid="$(ps_tools_env && ps -o pgid= -p "$1" 2>/dev/null | tr -d ' ')" || return 1
    [ "$pgid" = "$1" ]
}

# _leader_target <pid>: the group while <pid> leads one, else <pid> alone.
_leader_target() {
    if _leads_own_group "$1"; then echo "group $1"; else echo "pid $1"; fi
}

# leader_now: "<kind> <pid>" for the process leading the watch, read fresh:
#   recorded  the leader matching pid.start, or the explicit wrapper;
#   legacy    a watcher started before start tokens. It recorded no children,
#             so it is signalled alone, never its group.
leader_now() {
    local pid
    pid="$(build_watch_leader_pid "$DIR")"
    if [ -z "$pid" ] && [ -n "$EXPLICIT_PID" ] && _bw_matches "$EXPLICIT_PID" "$EXPLICIT_TOKEN"; then
        pid="$EXPLICIT_PID"
    fi
    if [ -n "$pid" ]; then
        echo "recorded $pid"
        return 0
    fi
    [ -z "$(build_watch_matching_children "$DIR")" ] || return 0
    if [ "$(build_watch_leader_state "$DIR")" = legacy ]; then
        pid="$(_bw_pid "$DIR/pid")"
        [ -n "$pid" ] && echo "legacy $pid"
    fi
    return 0
}

# targets: one "group <pid>" or "pid <pid>" line per process to signal now.
targets() {
    local leader child
    leader="$(leader_now)"
    case "$leader" in
        "recorded "*) _leader_target "${leader#recorded }" ;;
        "legacy "*) echo "pid ${leader#legacy }" ;;
        *)
            for child in $(build_watch_matching_children "$DIR"); do
                echo "pid $child"
            done
            ;;
    esac
}

send() { # <signal> <target-lines>
    local sig="$1" line
    while IFS= read -r line; do
        case "$line" in
            "group "*) kill -s "$sig" -- "-${line#group }" 2>/dev/null || true ;;
            "pid "*) kill -s "$sig" "${line#pid }" 2>/dev/null || true ;;
        esac
    done <<<"$2"
}

# settled: nothing recorded still runs. The final state read then tells a free
# lock from one held outside the record.
settled() {
    [ -z "$(targets)" ]
}

wait_settled() { # <seconds>
    local deadline=$((SECONDS + $1))
    while [ "$SECONDS" -lt "$deadline" ]; do
        settled && return 0
        sleep "$POLL_SECS"
    done
    settled
}

leader="$(leader_now)"
if [ -n "$leader" ]; then
    echo "build-watch-stop: SIGUSR2 to the build-watch (PID ${leader#* })"
    send USR2 "pid ${leader#* }"
    wait_settled 10
fi

for step in TERM:5 KILL:5; do
    sig="${step%%:*}"
    now="$(targets)"
    [ -n "$now" ] || break
    echo "build-watch-stop: SIG$sig to $(echo "$now" | tr '\n' ' ')"
    send "$sig" "$now"
    wait_settled "${step##*:}"
done

if ! settled; then
    echo "build-watch-stop: the build-watch did not stop: $(targets | tr '\n' ' ')" >&2
    exit 1
fi

case "$(build_watch_leader_state "$DIR")" in
    gone) exit 0 ;;
    held_outside)
        echo "build-watch-stop: lock still held: a process outside the build-watch's record holds $DIR/watch.lock" >&2
        exit 1
        ;;
    *)
        echo "build-watch-stop: could not confirm $DIR/watch.lock is free" >&2
        exit 1
        ;;
esac

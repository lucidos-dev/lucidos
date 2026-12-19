#!/usr/bin/env bash
# build_watch_identity.sh: who the shared build-watch is, by recorded start
# tokens, never by start times compared with file times (ADR 0438).
#
# Source it for the functions, or run it:
#   build_watch_identity.sh token <pid>
#   build_watch_identity.sh state <build-watch-dir>
#   build_watch_identity.sh ready <build-watch-dir>
#
# The wrapper (build_watch_exec.pl) and the watcher (dev-build-watch.mjs) run
# `token` to write their records. The stop, the start step and the engine's
# tracker run `state`, so all of them read the watcher by one rule. The
# launcher and the engine's restart check run `ready`.
#
# Records in <build-watch-dir>:
#   pid        the leader's pid, published by the wrapper.
#   pid.start  the leader's start token, written before pid.
#   children   "<pid> <token>" per line: the build or install child.
#
# Assignments and functions only above the dispatch, so a test can source it.

_BW_IDENTITY_LIB="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/lib/ps_tools.sh
. "$_BW_IDENTITY_LIB/ps_tools.sh"
# shellcheck source=scripts/lib/flock.sh
. "$_BW_IDENTITY_LIB/flock.sh"

# proc_start_token <pid>: a string that names this process and no later one
# with the same pid. Exact equality is the only comparison.
#
# Linux reads start ticks since boot, which no locale or clock step moves.
# macOS reads lstart under a fixed locale and zone. The kernel keeps that start
# time as an absolute value, so a clock step does not move it either.
proc_start_token() { # <pid>
    local pid="$1" stat lstart
    case "$pid" in '' | *[!0-9]*) return 1 ;; esac
    if [ -r "/proc/$pid/stat" ]; then
        stat="$(cat "/proc/$pid/stat" 2>/dev/null)" || return 1
        # Field 2 is the command in parentheses and may hold spaces, so split
        # after its closing one. Field 22 is then the 20th word.
        # shellcheck disable=SC2086 # word splitting is the point here
        set -- ${stat##*) }
        [ "$#" -ge 20 ] || return 1
        echo "ticks:${20}"
        return 0
    fi
    lstart="$(ps_tools_env && LC_ALL=C TZ=UTC ps -o lstart= -p "$pid" 2>/dev/null)" || return 1
    lstart="$(echo "$lstart" | tr -s ' ' | sed 's/^ //; s/ $//')"
    [ -n "$lstart" ] || return 1
    echo "lstart:$lstart"
}

# _bw_matches <pid> <token>: whether <pid> is still the process <token> named.
_bw_matches() {
    local current
    [ -n "$2" ] || return 1
    current="$(proc_start_token "$1")" || return 1
    [ "$current" = "$2" ]
}

# _bw_pid <file>: the pid in <file>, or nothing.
_bw_pid() {
    local pid
    pid="$(cat "$1" 2>/dev/null || true)"
    case "$pid" in '' | *[!0-9]*) return 0 ;; esac
    [ "$pid" -gt 1 ] && echo "$pid"
}

# build_watch_leader_pid <dir>: the leader's pid while it matches pid.start.
build_watch_leader_pid() {
    local pid
    pid="$(_bw_pid "$1/pid")"
    [ -n "$pid" ] && [ -f "$1/pid.start" ] || return 0
    _bw_matches "$pid" "$(cat "$1/pid.start" 2>/dev/null)" && echo "$pid"
}

# build_watch_matching_children <dir>: each recorded child still running.
build_watch_matching_children() {
    local pid token
    [ -f "$1/children" ] || return 0
    while read -r pid token; do
        case "$pid" in '' | *[!0-9]*) continue ;; esac
        [ "$pid" -gt 1 ] || continue
        _bw_matches "$pid" "$token" && echo "$pid"
    done <"$1/children"
}

# _bw_runs_watcher <pid>: whether <pid> runs the wrapper or the watcher script,
# by the script argument that follows the interpreter.
_bw_runs_watcher() {
    local cmd script
    cmd="$(ps_tools_env && ps -o command= -p "$1" 2>/dev/null)" || return 1
    script="${cmd#* }"
    script="${script%% *}"
    case "${script##*/}" in
        build_watch_exec.pl | dev-build-watch.mjs) return 0 ;;
        *) return 1 ;;
    esac
}

# build_watch_leader_state <dir>: one of
#   alive         the pid file's process matches pid.start;
#   orphaned      the leader is gone, and a recorded child still matches;
#   legacy        no pid.start, the lock is held, and the pid file's process
#                 runs the wrapper or watcher: one started before this file.
#                 Temporary measure, docs/temporary-measures.md § "Legacy
#                 build-watch without a start token";
#   held_outside  none of the above, but watch.lock is held;
#   gone          nothing matches, and the lock is free;
#   unknown       the lock probe failed.
build_watch_leader_state() { # <dir>
    local dir="$1" held=0 pid
    if [ -n "$(build_watch_leader_pid "$dir")" ]; then
        echo alive
        return 0
    fi
    if [ -n "$(build_watch_matching_children "$dir")" ]; then
        echo orphaned
        return 0
    fi
    lock_is_held "$dir/watch.lock" || held=$?
    case "$held" in
        0) ;;
        1) echo gone; return 0 ;;
        *) echo unknown; return 0 ;;
    esac
    pid="$(_bw_pid "$dir/pid")"
    if [ ! -f "$dir/pid.start" ] && [ -n "$pid" ] && _bw_runs_watcher "$pid"; then
        echo legacy
    else
        echo held_outside
    fi
}

# build_watch_readiness <dir>: whether the live watcher has built, one of
#   ready         its newest build is green and dist/ holds that build;
#   ready_failed  its newest build failed, and the last good dist/ is served;
#   waiting       anything else: no live watcher, no build by it yet, or no
#                 dist/index.html to serve.
#
# A build is the live watcher's when its build_id starts with the leader's
# pid. A legacy watcher writes no build_id, so for it alone a status newer than
# its pid file counts.
build_watch_readiness() { # <dir>
    local dir="$1" app pid legacy=0
    app="$(dirname "$dir")"
    case "$(build_watch_leader_state "$dir")" in
        alive) ;;
        legacy) legacy=1 ;;
        *) echo waiting; return 0 ;;
    esac
    pid="$(_bw_pid "$dir/pid")"
    if [ -z "$pid" ] || [ ! -f "$app/dist/index.html" ]; then
        echo waiting
        return 0
    fi
    perl -MJSON::PP -e '
        my ($status, $published, $pidfile, $pid, $legacy) = @ARGV;
        sub done { print "$_[0]\n"; exit 0 }
        open(my $f, "<", $status) or done("waiting");
        my $doc = eval { local $/; decode_json(<$f>) } or done("waiting");
        if ($legacy) {
            done("waiting") unless (stat $status)[9] > (stat $pidfile)[9];
            done($doc->{ok} ? "ready" : "ready_failed");
        }
        my $id = $doc->{build_id} // "";
        done("waiting") unless index($id, "$pid-") == 0;
        done("ready_failed") unless $doc->{ok};
        open(my $p, "<", $published) or done("waiting");
        my $mark = <$p> // "";
        $mark =~ s/\s+\z//;
        done($mark eq $id ? "ready" : "waiting");
    ' "$dir/status.json" "$app/dist/.published" "$dir/pid" "$pid" "$legacy"
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
    case "${1:-}" in
        token) proc_start_token "${2:-}" ;;
        state) build_watch_leader_state "${2:?usage: build_watch_identity.sh state <dir>}" ;;
        ready) build_watch_readiness "${2:?usage: build_watch_identity.sh ready <dir>}" ;;
        *)
            echo "usage: build_watch_identity.sh token <pid> | state <build-watch-dir> | ready <build-watch-dir>" >&2
            exit 2
            ;;
    esac
fi

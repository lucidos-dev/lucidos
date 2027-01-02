#!/bin/bash
# build_watch_start_test.sh: the one start (scripts/build-watch-start.sh) and
# the restart fences in it and in the wrapper (build_watch_restart.pl).
#
# Hermetic (ADR 0025): build_watch_test_support.sh builds each fixture and
# exports the kill shim, so the stop the start script runs is checked too.
#
# Usage: scripts/lib/build_watch_start_test.sh

set -uo pipefail

# shellcheck source=scripts/lib/build_watch_test_support.sh
. "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/build_watch_test_support.sh"

# run_start [VAR=value...]: the fixture's start script. Sets START_OUT,
# START_ERR and START_RC, and owns any pid it printed.
run_start() {
    : >"$KILL_LOG"
    # shellcheck disable=SC2031 # only run_stop's own subshell changes PATH
    START_OUT="$(env "$@" PATH="$F/bin:$PATH" "$F/scripts/build-watch-start.sh" "$APP" 2>"$F/start.err")"
    START_RC=$?
    START_ERR="$(cat "$F/start.err")"
    local pid
    pid="$(echo "$START_OUT" | awk '{print $2}')"
    [ -z "$pid" ] || own_pid "$pid"
}

now_ms() { perl -MTime::HiRes=time -e 'print int(time() * 1000)'; }

# write_pending <restart-id>: a restart request a minute from its deadline.
write_pending() {
    local now
    now="$(now_ms)"
    printf '{"restart_id":"%s","requested_at_ms":%s,"deadline_ms":%s}\n' "$1" "$now" "$((now + 60000))" >"$BW/restart.json"
}

# set_restart_field <key> <json-value>: change one field, as an engine does.
set_restart_field() {
    perl -MJSON::PP -e '
        my ($path, $key, $value) = @ARGV;
        open(my $in, "<", $path) or die; my $r = decode_json(do { local $/; <$in> }); close $in;
        $r->{$key} = decode_json($value);
        open(my $out, ">", $path) or die; print {$out} encode_json($r); close $out;
    ' "$BW/restart.json" "$1" "$2"
}

restart_field() {
    perl -MJSON::PP -e '
        open(my $in, "<", $ARGV[0]) or exit 1; my $r = decode_json(do { local $/; <$in> });
        my $v = $r->{$ARGV[1]}; print defined $v ? $v : "";
    ' "$BW/restart.json" "$1"
}

stop_leader() {
    command kill -USR2 "$1" 2>/dev/null
    wait_until 10 dead "$1" || true
}

test_two_starts_give_one_lock_holder() {
    echo "test: two concurrent starts run one watcher, and the other reuses it"
    make_fixture two-starts
    start_lock_holder "$F" "$BW/start.lock" ex
    own_pid "$HOLDER_PID"
    (run_start; echo "$START_RC $START_OUT" >"$F/a") &
    local a=$!
    (run_start; echo "$START_RC $START_OUT" >"$F/b") &
    local b=$!
    sleep 0.5
    release_lock_holder "$HOLDER_PID" "$HOLDER_RELEASE"
    wait "$a"
    wait "$b"
    local outs spawned
    outs="$(cat "$F/a" "$F/b")"
    spawned="$(echo "$outs" | awk '$2 == "spawned" {print $3}')"
    own_pid "$spawned"
    if [ "$(echo "$outs" | grep -c '^0 spawned ')" = 1 ] && [ "$(echo "$outs" | grep -c "^0 reused $spawned\$")" = 1 ]; then
        pass "one start spawned, the other reused that watcher"
    else
        fail "outputs: $outs"
    fi
    if wait_until 10 pid_file_names "$spawned" && state_is alive; then pass "the one watcher holds the lock"; else fail "state $(state)"; fi
    stop_leader "$spawned"
}

test_a_start_after_its_request_settled_starts_nothing() {
    echo "test: a start that reaches start.lock after its restart settled starts nothing"
    make_fixture settled
    write_pending r1
    start_lock_holder "$F" "$BW/start.lock" ex
    own_pid "$HOLDER_PID"
    (run_start LUCIDOS_BUILD_WATCH_RESTART_ID=r1; echo "$START_RC" >"$F/rc"; echo "$START_OUT" >"$F/out") &
    local start=$!
    sleep 0.5
    set_restart_field outcome '{"kind":"restart_failed","reason":"timed_out"}'
    release_lock_holder "$HOLDER_PID" "$HOLDER_RELEASE"
    wait "$start"
    if [ "$(cat "$F/rc")" = 4 ] && [ -z "$(cat "$F/out")" ]; then pass "it exits 4 and prints no watcher"; else fail "rc $(cat "$F/rc"), out $(cat "$F/out")"; fi
    if [ ! -e "$BW/pid" ] && [ "$(event_count '^build')" = 0 ]; then pass "no watcher started"; else fail "events: $(cat "$F/events")"; fi
}

test_a_wrapper_claims_its_restart_only_while_pending() {
    echo "test: a wrapper records itself on a pending restart, and execs nothing once the timeout is claimed"
    make_fixture wrapper-fence
    write_pending r2
    start_lock_holder "$F" "$BW/watch.lock" ex
    own_pid "$HOLDER_PID"
    spawn_wrapper LUCIDOS_BUILD_WATCH_RESTART_ID=r2
    local late="$WRAPPER"
    sleep 0.5
    set_restart_field timing_out "{\"claimed_at_ms\":$(now_ms)}"
    release_lock_holder "$HOLDER_PID" "$HOLDER_RELEASE"
    if wait_until 10 dead "$late"; then pass "the late wrapper exits"; else fail "it still runs: $(cat "$F/watch.log")"; fi
    if [ ! -e "$BW/pid" ] && [ "$(event_count '^build')" = 0 ]; then pass "and execs no watcher"; else fail "events: $(cat "$F/events")"; fi
    if [ -z "$(restart_field watcher_pid)" ]; then pass "the record names no watcher"; else fail "record: $(cat "$BW/restart.json")"; fi
    case "$(cat "$F/watch.log")" in *"no longer pending"*) pass "it says why" ;; *) fail "log: $(cat "$F/watch.log")" ;; esac

    write_pending r3
    launch_watcher LUCIDOS_BUILD_WATCH_RESTART_ID=r3
    if [ "$(restart_field watcher_pid)" = "$LEADER" ] && [ "$(restart_field watcher_started_at)" = "$(cat "$BW/pid.start")" ]; then
        pass "a pending restart records the watcher's pid and start token"
    else
        fail "record: $(cat "$BW/restart.json")"
    fi
    stop_leader "$LEADER"
}

test_a_reuse_records_the_reused_pid() {
    echo "test: a restart that finds a live watcher records it and leaves it running"
    make_fixture reuse
    launch_watcher
    write_pending r4
    run_start LUCIDOS_BUILD_WATCH_RESTART_ID=r4
    if [ "$START_RC" = 0 ] && [ "$START_OUT" = "reused $LEADER" ]; then pass "it reuses the watcher"; else fail "rc $START_RC, out $START_OUT: $START_ERR"; fi
    if [ "$(restart_field reused_pid)" = "$LEADER" ]; then pass "the record names the reused pid"; else fail "record: $(cat "$BW/restart.json")"; fi
    if alive "$LEADER" && [ ! -s "$KILL_LOG" ]; then pass "the watcher got no signal"; else fail "kills: $(cat "$KILL_LOG")"; fi
    stop_leader "$LEADER"
}

test_an_orphan_is_stopped_then_a_new_watcher_starts() {
    echo "test: a start over an orphaned child stops it, then starts a new watcher"
    make_fixture orphan-start
    printf 'hang\nok\n' >"$F/vite.plan"
    launch_watcher
    wait_until 20 grep -q '^build hang' "$F/events" || fail "the build never started: $(cat "$F/watch.log")"
    local child
    child="$(event_pid '^build hang')"
    own_pid "$child"
    wait_until 5 grep -qs "^$child " "$BW/children" || fail "the child was never recorded"
    command kill -KILL "$LEADER"
    wait_until 5 dead "$LEADER" || fail "the leader survived SIGKILL"
    state_is orphaned || fail "state $(state)"
    run_start
    local fresh
    fresh="$(echo "$START_OUT" | awk '$1 == "spawned" {print $2}')"
    if [ "$START_RC" = 0 ] && [ -n "$fresh" ] && dead "$child"; then pass "the orphan is gone and a watcher was spawned"; else fail "rc $START_RC, out $START_OUT: $START_ERR"; fi
    if [ "$(blocked_kills)" = 0 ] && grep -q "^TERM $child\$" "$KILL_LOG"; then pass "the stop signalled only the recorded child"; else fail "kills: $(cat "$KILL_LOG")"; fi
    if wait_until 10 pid_file_names "$fresh" && state_is alive; then pass "the new watcher holds the lock"; else fail "state $(state)"; fi
    stop_leader "$fresh"
}

test_an_outside_holder_starts_nothing() {
    echo "test: a start over a holder outside the record starts nothing and signals nothing"
    make_fixture outside-start
    start_lock_holder "$F" "$BW/watch.lock" ex
    own_pid "$HOLDER_PID"
    run_start
    if [ "$START_RC" = 3 ] && [ -z "$START_OUT" ]; then pass "it exits 3"; else fail "rc $START_RC, out $START_OUT"; fi
    case "$START_ERR" in *"outside the build-watch's record"*) pass "it says why" ;; *) fail "err: $START_ERR" ;; esac
    if [ ! -e "$BW/pid" ] && [ ! -s "$KILL_LOG" ] && alive "$HOLDER_PID"; then pass "no watcher, no signal"; else fail "kills: $(cat "$KILL_LOG")"; fi
    if lock_free "$BW/start.lock"; then pass "start.lock is free"; else fail "start.lock stayed held"; fi
    release_lock_holder "$HOLDER_PID" "$HOLDER_RELEASE"
}

lock_free() {
    perl -MFcntl=:flock -e 'open(my $f, "<", $ARGV[0]) or exit 1; exit(flock($f, LOCK_EX | LOCK_NB) ? 0 : 1)' "$1"
}

test_two_starts_give_one_lock_holder
test_a_start_after_its_request_settled_starts_nothing
test_a_wrapper_claims_its_restart_only_while_pending
test_a_reuse_records_the_reused_pid
test_an_orphan_is_stopped_then_a_new_watcher_starts
test_an_outside_holder_starts_nothing

echo ""
echo "build_watch_start_test: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]

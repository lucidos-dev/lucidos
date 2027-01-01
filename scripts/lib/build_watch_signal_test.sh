#!/bin/bash
# build_watch_signal_test.sh: the build-watch's signal policy and its one stop.
#
# Hermetic (ADR 0025): build_watch_test_support.sh builds each fixture and
# holds the kill shim. The stop runs in a subshell that sources it, so the shim
# also logs every signal it sends.
#
# Usage: scripts/lib/build_watch_signal_test.sh

set -uo pipefail

# shellcheck source=scripts/lib/build_watch_test_support.sh
. "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/build_watch_test_support.sh"

# ── SIGTERM survival and the stop signals ───────────────────────────────

test_sigterm_is_ignored_and_each_stop_signal_stops() {
    echo "test: a stray SIGTERM never stops the watcher, and SIGUSR2, SIGINT and SIGHUP do"
    local sig
    for sig in USR2 INT HUP; do
        make_fixture "survive-$sig"
        launch_watcher
        wait_until 15 has_status || fail "no first build: $(cat "$F/watch.log")"
        if state_is alive; then pass "a watcher started this second reads alive"; else fail "state $(state)"; fi
        kill -TERM "$LEADER"
        wait_until 5 grep -q 'SIGTERM ignored' "$F/watch.log" || fail "no ignored-SIGTERM line"
        if alive "$LEADER"; then pass "SIGTERM left the watcher running"; else fail "SIGTERM stopped the watcher"; fi
        kill -"$sig" "$LEADER"
        if wait_until 10 dead "$LEADER"; then pass "SIG$sig stopped it"; else fail "SIG$sig left it running"; fi
        if grep -q "\"cause\":\"SIG$sig\"" "$BW/exit.json" 2>/dev/null; then
            pass "exit.json names SIG$sig"
        else
            fail "exit.json: $(cat "$BW/exit.json" 2>/dev/null)"
        fi
    done
}

# ── retries after a killed child ────────────────────────────────────────

test_a_build_killed_mid_publish_restores_dist_and_rebuilds() {
    echo "test: a build killed between the publish renames restores dist/ and rebuilds with no edit"
    make_fixture killed-build
    mkdir -p "$APP/dist" && echo "last good" >"$APP/dist/index.html"
    printf 'mid-publish\nok\n' >"$F/vite.plan"
    launch_watcher
    wait_until 10 grep -q '^build mid-publish' "$F/events" || fail "the first build never ran"
    local vite
    vite="$(event_pid '^build mid-publish')"
    own_pid "$vite"
    wait_until 5 test -f "$APP/dist.prev/index.html" || fail "the stub never parked dist.prev"
    kill -TERM "$vite"
    wait_until 15 has_status || fail "no build finished: $(cat "$F/watch.log")"
    if grep -q '^build ok with-dist' "$F/events"; then
        pass "dist/ was back before the rebuild started"
    else
        fail "events: $(cat "$F/events")"
    fi
    if [ "$(status_field ok)" = true ]; then pass "the rebuild is green"; else fail "status: $(cat "$BW/status.json")"; fi
    if grep -q 'killed by SIGTERM' "$F/watch.log" && ! grep -q 'FAILED' "$F/watch.log"; then
        pass "the kill raised no build failure"
    else
        fail "log: $(cat "$F/watch.log")"
    fi
    kill -USR2 "$LEADER"
    wait_until 10 dead "$LEADER" || true
}

# install_case <name> <npm plan...>: a dependency change, then the plan.
install_case() {
    make_fixture "$1"
    shift
    echo v2 >"$F/deps.want"
    printf '%s\n' "$@" >"$F/npm.plan"
    echo ok >"$F/vite.plan"
    launch_watcher
}

test_a_failed_install_retries_once_and_never_builds_over_it() {
    echo "test: a killed or failed npm ci runs again with no edit, and no build runs over it"
    local first
    for first in killed fail; do
        install_case "install-$first" "$first" ok
        wait_until 15 has_status || fail "no outcome: $(cat "$F/watch.log")"
        if [ "$(grep -E '^(npm|build)' "$F/events" | awk '{print $1}' | tr '\n' ' ')" = "npm npm build " ]; then
            pass "npm ci ($first) ran again before the only build"
        else
            fail "events: $(cat "$F/events")"
        fi
        if [ "$(status_field ok)" = true ]; then pass "the build after the retry is green"; else fail "status: $(cat "$BW/status.json")"; fi
        kill -USR2 "$LEADER"
        wait_until 10 dead "$LEADER" || true
    done

    make_fixture install-twice
    mkdir -p "$APP/dist" && echo "last good" >"$APP/dist/index.html"
    echo v2 >"$F/deps.want"
    printf 'fail\nfail\n' >"$F/npm.plan"
    echo ok >"$F/vite.plan"
    launch_watcher
    wait_until 15 has_status || fail "no outcome: $(cat "$F/watch.log")"
    if [ "$(event_count '^build')" = 0 ]; then pass "two failed installs ran no build"; else fail "events: $(cat "$F/events")"; fi
    if [ "$(status_field ok)" = false ] && [ "$(status_field stage)" = install ]; then
        pass "the second failure is recorded as an install failure"
    else
        fail "status: $(cat "$BW/status.json")"
    fi
    case "$(status_field build_id)" in
        "$LEADER"-*) pass "the install failure carries the watcher's build id" ;;
        *) fail "status: $(cat "$BW/status.json")" ;;
    esac
    if [ "$(build_watch_readiness "$BW")" = ready_failed ]; then
        pass "an install failure over a last good dist/ is ready with the failed-build warning"
    else
        fail "readiness $(build_watch_readiness "$BW")"
    fi
    if grep -q "\"pid\":$LEADER,\"ok\":false" "$BW/first-build.json" && grep -q '"stage":"install"' "$BW/first-build.json"; then
        pass "first-build.json records the install failure as the first build"
    else
        fail "first-build.json: $(cat "$BW/first-build.json" 2>/dev/null)"
    fi
    kill -USR2 "$LEADER"
    wait_until 10 dead "$LEADER" || true
}

# ── the stop: recorded identity only ────────────────────────────────────

test_stop_reaches_a_build_child_that_outlives_its_watcher() {
    echo "test: the watcher dies on SIGUSR2, its build child keeps the lock, and the stop ends the child"
    make_fixture inherited-child
    echo hang-ignore-term >"$F/vite.plan"
    launch_watcher
    wait_until 10 grep -q '^build hang-ignore-term' "$F/events" || fail "the build never started"
    local vite
    vite="$(event_pid '^build hang')"
    own_pid "$vite"
    wait_until 5 grep -q "^$vite " "$BW/children" || fail "the child was never recorded"
    run_stop "$BW"
    if [ "$STOP_RC" = 0 ]; then pass "the stop reports the lock free"; else fail "rc $STOP_RC: $STOP_OUT"; fi
    if dead "$LEADER" && dead "$vite"; then pass "watcher and child are gone"; else fail "survivors after the stop"; fi
    if grep -q "^KILL $vite\$" "$KILL_LOG"; then pass "the child got the escalation by pid"; else fail "kills: $(cat "$KILL_LOG")"; fi
    if [ "$(blocked_kills)" = 0 ]; then pass "no signal to an unowned pid"; else fail "kills: $(cat "$KILL_LOG")"; fi
}

test_a_probe_holding_the_lock_file_is_never_signalled() {
    echo "test: a probe in another session holding watch.lock open gets no signal"
    make_fixture probe
    launch_watcher
    wait_until 15 has_status || fail "no first build"
    perl -MPOSIX -e 'POSIX::setsid(); open(my $f, "<", $ARGV[0]) or die; sleep 600' "$BW/watch.lock" &
    local probe=$!
    own_pid "$probe"
    run_stop "$BW"
    if [ "$STOP_RC" = 0 ] && dead "$LEADER"; then pass "the watcher stopped"; else fail "rc $STOP_RC: $STOP_OUT"; fi
    if alive "$probe" && [ "$(kills_to "$probe")" = 0 ]; then pass "the probe was left alone"; else fail "kills: $(cat "$KILL_LOG")"; fi
    command kill -KILL "$probe" 2>/dev/null
}

test_a_holder_outside_the_record_is_reported() {
    echo "test: a detached holder outside the record keeps the lock, and the stop says so"
    make_fixture outside
    start_lock_holder "$F" "$BW/watch.lock" ex
    own_pid "$HOLDER_PID"
    run_stop "$BW"
    if [ "$STOP_RC" != 0 ]; then pass "the stop exits non-zero"; else fail "claimed a stop: $STOP_OUT"; fi
    case "$STOP_OUT" in *"lock still held"*) pass "it says the lock is still held" ;; *) fail "out: $STOP_OUT" ;; esac
    if [ ! -s "$KILL_LOG" ] && alive "$HOLDER_PID"; then pass "the holder got no signal"; else fail "kills: $(cat "$KILL_LOG")"; fi

    echo "$HOLDER_PID" >"$BW/pid"
    if state_is held_outside; then pass "a pid file with no token, naming a non-watcher, reads held_outside"; else fail "state $(state)"; fi
    run_stop "$BW"
    if [ "$STOP_RC" != 0 ] && [ ! -s "$KILL_LOG" ]; then pass "and gets no signal"; else fail "rc $STOP_RC, kills: $(cat "$KILL_LOG")"; fi
    release_lock_holder "$HOLDER_PID" "$HOLDER_RELEASE"
}

test_a_reused_pid_is_never_signalled() {
    echo "test: a pid file naming a dead watcher whose pid now runs a later process signals nothing"
    make_fixture reused-pid
    sleep 600 &
    local later=$!
    own_pid "$later"
    echo "$later" >"$BW/pid"
    echo "lstart:Thu Jan  1 00:00:00 2026" >"$BW/pid.start"
    echo "$later lstart:Thu Jan  1 00:00:00 2026" >"$BW/children"
    if state_is gone; then pass "reads gone"; else fail "state $(state)"; fi
    run_stop "$BW"
    if [ "$STOP_RC" = 0 ] && [ ! -s "$KILL_LOG" ] && alive "$later"; then
        pass "the later process got no signal"
    else
        fail "rc $STOP_RC, kills: $(cat "$KILL_LOG")"
    fi
    command kill -KILL "$later" 2>/dev/null
}

test_a_reused_leaderless_group_is_never_signalled() {
    echo "test: a stale pid file naming a reused group whose leader exited signals nothing"
    make_fixture reused-group
    perl -MPOSIX -e 'POSIX::setsid(); my $c = fork(); if ($c == 0) { sleep 600; exit 0 } print "$c\n"; exit 0' >"$F/member" &
    local leader=$!
    wait "$leader"
    local member
    member="$(cat "$F/member")"
    own_pid "$member"
    echo "$leader" >"$BW/pid"
    echo "lstart:Thu Jan  1 00:00:00 2026" >"$BW/pid.start"
    run_stop "$BW"
    if [ "$STOP_RC" = 0 ] && [ ! -s "$KILL_LOG" ] && alive "$member"; then
        pass "the group's remaining member got no signal"
    else
        fail "rc $STOP_RC, kills: $(cat "$KILL_LOG")"
    fi
    command kill -KILL "$member" 2>/dev/null
}

# orphan_case <name> <npm|build>: kill the leader while a recorded child holds
# the lock, then stop.
orphan_case() {
    local kind="$2" child
    if [ "$kind" = npm ]; then install_case "$1" hang; else make_fixture "$1"; echo hang >"$F/vite.plan"; launch_watcher; fi
    wait_until 10 grep -q "^$kind hang" "$F/events" || fail "the $kind child never started"
    child="$(event_pid "^$kind hang")"
    own_pid "$child"
    wait_until 5 grep -q "^$child " "$BW/children" || fail "the child was never recorded"
    kill -KILL "$LEADER"
    wait_until 5 dead "$LEADER" || fail "the leader survived SIGKILL"
    if state_is orphaned; then pass "a dead leader with a live $kind child reads orphaned"; else fail "state $(state)"; fi
    run_stop "$BW"
    if [ "$STOP_RC" = 0 ] && dead "$child"; then pass "the stop ended the recorded $kind child"; else fail "rc $STOP_RC: $STOP_OUT"; fi
    if grep -q "^TERM $child\$" "$KILL_LOG" && [ "$(blocked_kills)" = 0 ]; then
        pass "by pid, with no other signal"
    else
        fail "kills: $(cat "$KILL_LOG")"
    fi
    if state_is gone; then pass "then reads gone"; else fail "state $(state)"; fi
}

test_an_orphaned_child_is_stopped_by_pid() {
    echo "test: the leader is dead and its recorded child holds the lock"
    orphan_case orphan-build build
    orphan_case orphan-npm npm
}

test_a_token_written_under_any_locale_matches_under_none() {
    echo "test: a token written under nb_NO and a non-UTC zone matches under an empty environment"
    make_fixture locale
    launch_watcher LANG=nb_NO.UTF-8 LC_ALL=nb_NO.UTF-8 TZ=America/New_York
    wait_until 15 has_status || fail "no first build"
    local seen
    seen="$(env -i PATH=/usr/bin:/bin bash "$SCRIPT_DIR/build_watch_identity.sh" state "$BW")"
    if [ "$seen" = alive ]; then pass "matched as alive"; else fail "state $seen, token $(cat "$BW/pid.start")"; fi
    if [ "$(uname -s)" = Linux ]; then
        case "$(cat "$BW/pid.start")" in ticks:*) pass "Linux writes the ticks form" ;; *) fail "token $(cat "$BW/pid.start")" ;; esac
    fi
    kill -USR2 "$LEADER"
    wait_until 10 dead "$LEADER" || true
}

test_a_watcher_without_a_start_token_reads_held_outside() {
    echo "test: a watcher with no start token holds the lock, so nothing starts beside it or signals it"
    make_fixture tokenless
    mkdir -p "$F/old"
    cat >"$F/old/build_watch_exec.pl" <<'EOF'
use Fcntl qw(:flock F_GETFD F_SETFD FD_CLOEXEC);
use POSIX ();
my ($lock, $pidfile, @cmd) = @ARGV;
POSIX::setsid();
open(my $watch, '>>', $lock) or die;
flock($watch, LOCK_EX) or die;
open(my $out, '>', "$pidfile.tmp") or die;
print {$out} $$;
close $out;
rename("$pidfile.tmp", $pidfile) or die;
my $flags = fcntl($watch, F_GETFD, 0);
fcntl($watch, F_SETFD, $flags & ~FD_CLOEXEC);
exec { $cmd[0] } @cmd or die;
EOF
    cat >"$F/old/dev-build-watch.mjs" <<'EOF'
process.on('SIGTERM', () => process.exit(0));
setInterval(() => {}, 1e6);
EOF
    perl "$F/old/build_watch_exec.pl" "$BW/watch.lock" "$BW/pid" node "$F/old/dev-build-watch.mjs" &
    local old=$!
    own_pid "$old"
    wait_until 10 pid_file_names "$old" || fail "the old wrapper never published"
    if wait_until 10 state_is held_outside; then pass "reads held_outside"; else fail "state $(state)"; fi
    local out rc=0
    # shellcheck disable=SC2031 # only run_stop's own subshell changes PATH
    out="$(PATH="$F/bin:$PATH" bash "$F/scripts/build-watch-start.sh" "$APP" 2>&1)" || rc=$?
    if [ "$rc" = 3 ] && pid_file_names "$old"; then pass "the start spawns no second watcher"; else fail "rc $rc: $out"; fi
    case "$out" in *"lsof $BW/watch.lock"*) pass "and says how to find the holder" ;; *) fail "out: $out" ;; esac
    run_stop "$BW"
    if [ "$STOP_RC" = 1 ] && alive "$old" && [ ! -s "$KILL_LOG" ]; then pass "the stop signals nothing"; else fail "rc $STOP_RC, kills: $(cat "$KILL_LOG")"; fi
    case "$STOP_OUT" in *"lsof $BW/watch.lock"*) pass "and says how to find the holder" ;; *) fail "out: $STOP_OUT" ;; esac
    command kill -KILL "$old" 2>/dev/null
}

test_a_wrapper_waiting_for_the_lock_gives_up_at_its_deadline() {
    echo "test: a wrapper behind an outside holder exits at its deadline and frees start.lock"
    make_fixture deadline
    start_lock_holder "$F" "$BW/watch.lock" ex
    own_pid "$HOLDER_PID"
    local started=$SECONDS
    spawn_wrapper LUCIDOS_BUILD_WATCH_WAIT_SECS=1
    if wait_until 10 dead "$WRAPPER" && lock_is_free "$BW/start.lock"; then pass "start.lock is free again"; else fail "start.lock stayed held"; fi
    if [ $((SECONDS - started)) -lt 8 ]; then pass "within the deadline"; else fail "took $((SECONDS - started))s"; fi
    if grep -q 'still held after 1s' "$F/watch.log"; then pass "the wrapper says why it gave up"; else fail "log: $(cat "$F/watch.log")"; fi
    if alive "$HOLDER_PID"; then pass "the holder was left alone"; else fail "the holder died"; fi
    release_lock_holder "$HOLDER_PID" "$HOLDER_RELEASE"
}

lock_is_free() {
    perl -MFcntl=:flock -e 'open(my $f, "<", $ARGV[0]) or exit 1; exit(flock($f, LOCK_EX | LOCK_NB) ? 0 : 1)' "$1"
}

test_a_waiting_wrapper_is_stopped_by_its_explicit_identity() {
    echo "test: the stop ends a wrapper that has published no pid file yet, by its pid and token"
    make_fixture explicit
    start_lock_holder "$F" "$BW/watch.lock" ex
    own_pid "$HOLDER_PID"
    spawn_wrapper
    local wrapper="$WRAPPER" token
    token="$(proc_start_token "$wrapper")"
    run_stop "$BW" "$wrapper" "$token"
    if wait_until 5 dead "$wrapper"; then pass "the waiting wrapper is gone"; else fail "it survived: $STOP_OUT"; fi
    case "$STOP_OUT" in *"lock still held"*) pass "and the outside holder is reported" ;; *) fail "out: $STOP_OUT" ;; esac
    if alive "$HOLDER_PID" && [ "$(blocked_kills)" = 0 ]; then pass "the holder got no signal"; else fail "kills: $(cat "$KILL_LOG")"; fi
    release_lock_holder "$HOLDER_PID" "$HOLDER_RELEASE"
}

# ── publish proof, first build and readiness ────────────────────────────

test_a_build_that_published_nothing_is_not_green() {
    echo "test: a build that exits 0 but publishes nothing is a publish failure over the last good dist/"
    make_fixture unpublished
    mkdir -p "$APP/dist" && echo "last good" >"$APP/dist/index.html"
    echo unpublished >"$F/vite.plan"
    launch_watcher
    wait_until 15 has_status || fail "no outcome: $(cat "$F/watch.log")"
    if [ "$(status_field ok)" = false ] && [ "$(status_field stage)" = publish ]; then
        pass "the status names the publish as the failed stage"
    else
        fail "status: $(cat "$BW/status.json")"
    fi
    if [ "$(build_watch_readiness "$BW")" = ready_failed ]; then
        pass "the launch is ready only with the failed-build warning"
    else
        fail "readiness $(build_watch_readiness "$BW")"
    fi
    kill -USR2 "$LEADER"
    wait_until 10 dead "$LEADER" || true
}

test_the_first_build_is_recorded_once() {
    echo "test: first-build.json records the watcher's first build and is never rewritten"
    make_fixture first-build
    printf 'fail\nok\n' >"$F/vite.plan"
    launch_watcher
    wait_until 15 test -f "$BW/first-build.json" || fail "no first-build.json: $(cat "$F/watch.log")"
    echo change >"$APP/src/edit.ts"
    wait_until 15 status_is_green || fail "no second build: $(cat "$F/events")"
    if grep -q "\"pid\":$LEADER,\"ok\":false" "$BW/first-build.json"; then
        pass "the failed first build stays recorded after a green one"
    else
        fail "first-build.json: $(cat "$BW/first-build.json")"
    fi
    if [ "$(build_watch_readiness "$BW")" = ready ]; then pass "the green build is ready"; else fail "readiness $(build_watch_readiness "$BW")"; fi
    kill -USR2 "$LEADER"
    wait_until 10 dead "$LEADER" || true
}

status_is_green() { [ "$(status_field ok)" = true ]; }

# fake_leader: a live process this file owns, recorded as the alive leader.
fake_leader() {
    sleep 600 &
    FAKE=$!
    own_pid "$FAKE"
    echo "$FAKE" >"$BW/pid"
    proc_start_token "$FAKE" >"$BW/pid.start"
}

write_status() { # <ok> <build-id>
    printf '{"ok": %s, "build_id": "%s"}\n' "$1" "$2" >"$BW/status.json"
}

test_readiness_needs_a_build_by_the_live_watcher() {
    echo "test: readiness needs a build by the live watcher with a dist/ to serve"
    make_fixture readiness
    fake_leader
    mkdir -p "$APP/dist" && echo stale >"$APP/dist/index.html"
    if [ "$(build_watch_readiness "$BW")" = waiting ]; then pass "a stale dist/ with no status waits"; else fail "readiness $(build_watch_readiness "$BW")"; fi
    write_status true "99999-1-0"
    echo "99999-1-0" >"$APP/dist/.published"
    if [ "$(build_watch_readiness "$BW")" = waiting ]; then pass "a status from an earlier watcher waits"; else fail "readiness $(build_watch_readiness "$BW")"; fi
    write_status true "$FAKE-1-0"
    echo "$FAKE-1-0" >"$APP/dist/.published"
    if [ "$(build_watch_readiness "$BW")" = ready ]; then pass "a reused watcher's earlier green build is ready at once"; else fail "readiness $(build_watch_readiness "$BW")"; fi
    echo "$FAKE-2-0" >"$APP/dist/.published"
    if [ "$(build_watch_readiness "$BW")" = waiting ]; then pass "a green status whose build dist/ does not hold waits"; else fail "readiness $(build_watch_readiness "$BW")"; fi
    rm -rf "$APP/dist"
    if [ "$(build_watch_readiness "$BW")" = waiting ]; then pass "a green status with no dist/index.html waits"; else fail "readiness $(build_watch_readiness "$BW")"; fi
    write_status false "$FAKE-3-0"
    if [ "$(build_watch_readiness "$BW")" = waiting ]; then pass "a failed status with no dist/ waits"; else fail "readiness $(build_watch_readiness "$BW")"; fi
    command kill -KILL "$FAKE" 2>/dev/null
    rm -f "$BW/status.json"
    if [ "$(build_watch_readiness "$BW")" = waiting ]; then pass "no live watcher waits"; else fail "readiness $(build_watch_readiness "$BW")"; fi
}

# ── the watch from before the store ─────────────────────────────────────

# stop_checkout_build_watch, as a launch in the store of the fixture runs it.
stop_from_the_store() {
    (
        export HOME="$SANDBOX/home" LUCIDOS_PRIVATE_DIR="$SANDBOX/private"
        unset LUCIDOS_LAUNCH_TREE LUCIDOS_NO_GATEWAY
        # shellcheck source=scripts/lib/workspace.sh
        . "$SCRIPT_DIR/workspace.sh"
        store="$(source_store_dir "$F")"
        mkdir -p "$store/tree"
        printf '%s' "$F" >"$store/checkout"
        PROJECT_DIR="$1"
        [ -n "$PROJECT_DIR" ] || PROJECT_DIR="$store/tree"
        stop_checkout_build_watch
    )
}

test_the_store_stops_an_idle_checkout_watch() {
    echo "test: a launch in the store stops the checkout's own watch, once nothing uses it"
    make_fixture before-store
    mkdir -p "$SANDBOX/home" "$SANDBOX/private"
    launch_watcher
    wait_until 15 has_status || fail "no first build: $(cat "$F/watch.log")"
    stop_from_the_store "$F" >/dev/null
    if alive "$LEADER"; then pass "a stack in the checkout keeps it"; else fail "a checkout launch stopped it"; fi
    start_lock_holder "$SANDBOX" "$BW/consumers.lock" sh
    own_pid "$HOLDER_PID"
    stop_from_the_store "" >/dev/null
    if alive "$LEADER"; then pass "an engine that still serves dist/ keeps it"; else fail "it stopped a watch in use"; fi
    release_lock_holder "$HOLDER_PID" "$HOLDER_RELEASE"

    start_lock_holder "$SANDBOX" "$SANDBOX/other.lock" ex
    own_pid "$HOLDER_PID"
    echo "$HOLDER_PID" >"$BW/pid"
    stop_from_the_store "" >/dev/null
    if alive "$HOLDER_PID"; then pass "a planted pid of another program is left alone"; else fail "it signalled a planted pid"; fi
    release_lock_holder "$HOLDER_PID" "$HOLDER_RELEASE"
    echo "$LEADER" >"$BW/pid"

    stop_from_the_store "" >/dev/null
    if wait_until 10 dead "$LEADER"; then pass "an idle one stops"; else fail "the idle watch still runs"; fi
}

# ── one stop procedure ──────────────────────────────────────────────────

test_every_build_watch_stop_goes_through_the_stop_script() {
    echo "test: no launcher or engine site signals the build-watch itself"
    local body fn
    for fn in teardown_shared_build_watch_if_idle start_frontend_built; do
        body="$(awk -v fn="$fn" '$0 ~ "^"fn"\\(\\)" {on=1} on {print} on && /^}/ {exit}' "$SCRIPT_DIR/workspace.sh")"
        if printf '%s\n' "$body" | grep -Eq '(^|[^_[:alnum:]])kill [^-]|kill "\$'; then
            fail "$fn signals the watcher itself"
        else
            pass "$fn sends no bare kill"
        fi
        case "$body" in *build_watch_stop*) pass "$fn calls the stop" ;; *) fail "$fn never calls the stop" ;; esac
    done
    local engine_src="$REPO/crates/lucidos-engine-boot/src/engine" module
    for module in frontend_refresh build_watch_tracking build_watch_restart; do
        if grep -Eq 'kill\(|Signal::|libc::kill' "$engine_src/$module.rs"; then
            fail "the engine's $module signals a process itself"
        else
            pass "the engine's $module signals nothing itself"
        fi
    done
}

test_sigterm_is_ignored_and_each_stop_signal_stops
test_the_store_stops_an_idle_checkout_watch
test_a_build_killed_mid_publish_restores_dist_and_rebuilds
test_a_failed_install_retries_once_and_never_builds_over_it
test_stop_reaches_a_build_child_that_outlives_its_watcher
test_a_probe_holding_the_lock_file_is_never_signalled
test_a_holder_outside_the_record_is_reported
test_a_reused_pid_is_never_signalled
test_a_reused_leaderless_group_is_never_signalled
test_an_orphaned_child_is_stopped_by_pid
test_a_token_written_under_any_locale_matches_under_none
test_a_build_that_published_nothing_is_not_green
test_the_first_build_is_recorded_once
test_readiness_needs_a_build_by_the_live_watcher
test_a_watcher_without_a_start_token_reads_held_outside
test_a_wrapper_waiting_for_the_lock_gives_up_at_its_deadline
test_a_waiting_wrapper_is_stopped_by_its_explicit_identity
test_every_build_watch_stop_goes_through_the_stop_script

echo ""
echo "build_watch_signal_test: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]

#!/bin/bash
# build_watch_test_support.sh: the fixture harness the build-watch script tests
# share (build_watch_signal_test.sh, build_watch_start_test.sh).
#
# Hermetic (ADR 0025). Each case builds a fixture checkout in a sandbox: copies
# of the real watcher, wrapper, start and stop scripts and identity helper,
# with a stub vite, a stub `npm` and a stub deps-state.sh, each driven by a
# plan file. Every script resolves its paths from its own location, so nothing
# reaches this checkout.
#
# A kill shim refuses any signal to a pid the test did not spawn or read from a
# fixture's record. It is exported, so a script the test runs with bash gets it
# too. Source this file; it defines PASS and FAIL for the caller's summary.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "$SCRIPT_DIR/../.." && pwd)"
STOP="$REPO/scripts/build-watch-stop.sh"
# shellcheck source=scripts/lib/build_watch_identity.sh
. "$SCRIPT_DIR/build_watch_identity.sh"
# shellcheck source=scripts/lib/flock_test_support.sh
. "$SCRIPT_DIR/flock_test_support.sh"
# shellcheck source=scripts/lib/flock.sh
. "$SCRIPT_DIR/flock.sh"

unset LUCIDOS_CLI_BIN LUCIDOS_WORKSPACE LUCIDOS_BUILD_WATCH_WAIT_SECS

SANDBOX="$(mktemp -d "${TMPDIR:-/tmp}/lucidos_bw_test.XXXXXX")"
SANDBOX="$(cd "$SANDBOX" && pwd -P)"
KILL_LOG="$SANDBOX/kills"
: >"$KILL_LOG"
PASS=0
FAIL=0

pass() { PASS=$((PASS + 1)); echo "  ok: $1"; }
fail() { FAIL=$((FAIL + 1)); echo "  FAIL: $1"; }

# ── host safety ─────────────────────────────────────────────────────────
# Every lethal signal must name a pid this file owns, or a process group
# whose leader it owns. `kill -0` is a probe and passes through. The shim and
# its state are exported, so the stop the start script runs is checked too.
OWNED=""
export OWNED KILL_LOG
own_pid() { OWNED="$OWNED $1 "; }

kill() {
    local targets="" sig="" target pid
    while [ "$#" -gt 0 ]; do
        case "$1" in
            -s) sig="$2"; shift 2 ;;
            --) shift ;;
            -0) command kill "$@"; return $? ;;
            -[A-Z]*) sig="${1#-}"; shift ;;
            *) targets="$targets $1"; shift ;;
        esac
    done
    for target in $targets; do
        pid="${target#-}"
        echo "${sig:-TERM} $target" >>"$KILL_LOG"
        case "$OWNED" in
            *" $pid "*) ;;
            *)
                echo "  build-watch test: BLOCKED kill ${sig:-TERM} $target, not a pid this test owns" >&2
                echo "BLOCKED ${sig:-TERM} $target" >>"$KILL_LOG"
                return 1
                ;;
        esac
    done
    # shellcheck disable=SC2086 # each target is one word
    command kill -s "${sig:-TERM}" -- $targets
}
export -f kill

cleanup() {
    local pid
    for pid in $OWNED; do command kill -KILL "$pid" 2>/dev/null || true; done
    rm -rf "$SANDBOX"
}
trap cleanup EXIT

# ── helpers ─────────────────────────────────────────────────────────────

# wait_until <seconds> <command...>: poll until <command> succeeds.
wait_until() {
    local deadline=$((SECONDS + $1))
    shift
    until "$@"; do
        [ "$SECONDS" -lt "$deadline" ] || return 1
        sleep 0.1
    done
}

alive() { command kill -0 "$1" 2>/dev/null; }
dead() { ! alive "$1"; }

# run_stop <bw-dir> [<pid> <token>]: the stop, under this file's kill shim.
run_stop() {
    : >"$KILL_LOG"
    # shellcheck source=scripts/build-watch-stop.sh
    # shellcheck disable=SC2034 # STOP_OUT and STOP_RC are read by the sourcing test
    STOP_OUT="$( (set -- "$@"; . "$STOP") 2>&1)"
    # shellcheck disable=SC2034 # read by the sourcing test
    STOP_RC=$?
}

blocked_kills() { grep -c '^BLOCKED' "$KILL_LOG" || true; }
kills_to() { grep -c " -\{0,1\}$1\$" "$KILL_LOG" || true; }

# make_fixture <name>: a checkout with the real watcher and stub tools. Sets F,
# APP and BW.
make_fixture() {
    F="$SANDBOX/$1"
    APP="$F/crates/lucidos-app"
    BW="$APP/.build-watch"
    mkdir -p "$APP/src" "$APP/node_modules/vite/bin" "$BW" "$F/scripts/lib" "$F/bin"
    cp "$REPO/crates/lucidos-app/dev-build-watch.mjs" "$REPO/crates/lucidos-app/atomic-dist.mjs" "$APP/"
    cp "$SCRIPT_DIR/build_watch_exec.pl" "$SCRIPT_DIR/build_watch_restart.pl" \
        "$SCRIPT_DIR/build_watch_identity.sh" "$SCRIPT_DIR/ps_tools.sh" "$SCRIPT_DIR/flock.sh" "$F/scripts/lib/"
    cp "$REPO/scripts/build-watch-start.sh" "$REPO/scripts/build-watch-stop.sh" "$F/scripts/"
    cp -R "$SCRIPT_DIR/bin" "$F/scripts/lib/bin"
    : >"$BW/start.lock"
    : >"$F/events"
    : >"$F/vite.plan"
    : >"$F/npm.plan"
    echo v1 >"$F/deps.want"
    echo v1 >"$F/deps.stamp"

    cat >"$F/scripts/deps-state.sh" <<'EOF'
#!/bin/bash
F="$(cd "$(dirname "$0")/.." && pwd)"
case "$1" in
    fingerprint) cat "$F/deps.want" ;;
    stamp-path) echo "$F/deps.stamp" ;;
    install-root) echo "$F" ;;
    *) exit 2 ;;
esac
EOF

    cat >"$F/bin/npm" <<'EOF'
#!/bin/bash
F="$(cd "$(dirname "$0")/.." && pwd)"
step="$(head -n 1 "$F/npm.plan")"
tail -n +2 "$F/npm.plan" >"$F/npm.plan.next"
mv -f "$F/npm.plan.next" "$F/npm.plan"
step="${step:-ok}"
echo "npm $step $$" >>"$F/events"
case "$step" in
    ok) exit 0 ;;
    fail) exit 1 ;;
    killed) command kill -KILL $$ ;;
    hang) exec sleep 600 ;;
esac
EOF
    chmod +x "$F/bin/npm" "$F/scripts/deps-state.sh"

    echo '{"name":"vite","version":"0.0.0"}' >"$APP/node_modules/vite/package.json"
    cat >"$APP/node_modules/vite/bin/vite.js" <<'EOF'
const fs = require('fs');
const path = require('path');
const F = path.resolve(process.cwd(), '../..');
const planFile = path.join(F, 'vite.plan');
const lines = fs.readFileSync(planFile, 'utf8').split('\n').filter(Boolean);
const step = lines.shift() || 'ok';
fs.writeFileSync(planFile, lines.map((l) => `${l}\n`).join(''));
const dist = fs.existsSync('dist/index.html') ? 'with-dist' : 'no-dist';
fs.appendFileSync(path.join(F, 'events'), `build ${step} ${dist} ${process.pid}\n`);
const hold = () => setInterval(() => {}, 1e6);
if (step === 'ok') {
  fs.mkdirSync('dist', { recursive: true });
  fs.writeFileSync('dist/index.html', 'built\n');
  fs.writeFileSync('dist/.published', `${process.env.LUCIDOS_BUILD_WATCH_BUILD_ID}\n`);
  process.exit(0);
}
if (step === 'unpublished') process.exit(0);
if (step === 'fail') process.exit(1);
if (step === 'hang') hold();
if (step === 'hang-ignore-term') { process.on('SIGTERM', () => {}); hold(); }
if (step === 'mid-publish') {
  fs.rmSync('dist.prev', { recursive: true, force: true });
  fs.mkdirSync('dist.prev', { recursive: true });
  fs.writeFileSync('dist.prev/index.html', 'last good\n');
  fs.rmSync('dist', { recursive: true, force: true });
  hold();
}
EOF
}

# spawn_wrapper [VAR=value...]: start the real wrapper and watcher on the
# fixture as the launcher does, holding start.lock across the spawn. Sets
# WRAPPER.
spawn_wrapper() {
    (
        cd "$APP" || exit 1
        flock_open 9 "$BW/start.lock" ex || exit 1
        # shellcheck disable=SC2031 # only run_stop's own subshell changes PATH
        exec env "$@" PATH="$F/bin:$PATH" perl "$F/scripts/lib/build_watch_exec.pl" \
            "$APP" "$BW/watch.lock" "$BW/pid" 9 node dev-build-watch.mjs
    ) >"$F/watch.log" 2>&1 &
    WRAPPER=$!
    own_pid "$WRAPPER"
}

# launch_watcher [VAR=value...]: spawn_wrapper, then wait until the pid file
# names it. Sets LEADER.
launch_watcher() {
    spawn_wrapper "$@"
    LEADER="$WRAPPER"
    wait_until 10 pid_file_names "$LEADER" \
        || fail "the wrapper never published its pid: $(cat "$F/watch.log")"
}

# event_pid <pattern>: the pid on the last events line matching <pattern>.
event_pid() { grep "$1" "$F/events" | tail -n 1 | awk '{print $NF}'; }
event_count() { grep -c "$1" "$F/events" || true; }
status_field() { node -e 'const s=require(process.argv[1]);console.log(String(s[process.argv[2]]))' "$BW/status.json" "$1" 2>/dev/null; }
has_status() { [ -f "$BW/status.json" ]; }
state() { build_watch_leader_state "$BW"; }
pid_file_names() { [ "$(cat "$BW/pid" 2>/dev/null)" = "$1" ]; }
state_is() { [ "$(state)" = "$1" ]; }

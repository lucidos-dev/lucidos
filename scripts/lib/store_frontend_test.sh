#!/bin/bash
# Tests for the frontend half of a source store: build-store-frontend.sh,
# release-staged-build.sh, and the build-watch that runs from the store.
#
# Hermetic. Each case makes a store in a mktemp sandbox, with copies of the real
# scripts in both trees. The store program, cargo, npm, codegen and Vite are
# stubs. No case signals a process that it did not start.
#
# Run: ./scripts/lib/store_frontend_test.sh
set -u

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
SANDBOX="$(cd "$(mktemp -d)" && pwd -P)"
STARTED=""
cleanup() {
    local pid
    for pid in $STARTED; do kill -KILL "$pid" 2>/dev/null; done
    rm -rf "$SANDBOX"
}
trap cleanup EXIT

export HOME="$SANDBOX/home"
export LUCIDOS_PRIVATE_DIR="$SANDBOX/private"
unset LUCIDOS_WORKSPACE LUCIDOS_CLI_BIN LUCIDOS_BUILD_SLOT_HELD LUCIDOS_BUILD_SLOT_FD RELEASE \
    LUCIDOS_BUILD_WATCH_BUILD_ID
mkdir -p "$HOME" "$SANDBOX/bin"

PASS=0
FAIL=0
pass() { echo "  ok:   $*"; PASS=$((PASS + 1)); }
fail() { echo "  FAIL: $*"; FAIL=$((FAIL + 1)); }
assert_eq() { # <expected> <actual> <label>
    if [ "$1" = "$2" ]; then pass "$3"; else fail "$3 (expected '$1', got '$2')"; fi
}
assert_has() { # <needle> <text> <label>
    case "$2" in *"$1"*) pass "$3" ;; *) fail "$3 (no '$1' in: $2)" ;; esac
}
wait_until() { # <seconds> <command...>
    local deadline=$((SECONDS + $1))
    shift
    until "$@"; do
        [ "$SECONDS" -lt "$deadline" ] || return 1
        sleep 0.1
    done
}

# shellcheck source=scripts/lib/workspace.sh
source "$SCRIPT_DIR/workspace.sh"
# shellcheck source=scripts/lib/build_watch_identity.sh
source "$SCRIPT_DIR/build_watch_identity.sh"

ONE=1111111111111111111111111111111111111111
TWO=2222222222222222222222222222222222222222

cat > "$SANDBOX/bin/lock-state" <<'STATE'
#!/bin/bash
perl -MFcntl=:flock -e '
    open(my $f, ">>", $ARGV[0]) or die $!;
    print flock($f, LOCK_EX | LOCK_NB) ? "free" : "held"
' "$1"
STATE

cat > "$SANDBOX/bin/npm" <<'NPM'
#!/bin/bash
echo "npm $*" >> "$EVENTS"
step="$(head -n 1 "$STUB_STORE/npm.plan" 2>/dev/null)"
[ ! -f "$STUB_STORE/npm.plan" ] || sed -i.old 1d "$STUB_STORE/npm.plan"
[ "$step" != fail ]
NPM

cat > "$SANDBOX/bin/cargo" <<'CARGO'
#!/bin/bash
echo "cargo $1 tree=$(lock-state "$STUB_STORE/tree.lock")" >> "$EVENTS"
[ ! -f "$STUB_STORE/moves-to" ] || mv "$STUB_STORE/moves-to" "$STUB_STORE/target"
CARGO
mkdir -p "$SANDBOX/toolchain/bin"
mv "$SANDBOX/bin/cargo" "$SANDBOX/toolchain/bin/cargo"
chmod +x "$SANDBOX"/bin/* "$SANDBOX/toolchain/bin/cargo"
export PATH="$SANDBOX/bin:$PATH"

_SEQ=0
# Sets STORE, APP and EVENTS for a store whose build target is $ONE.
new_store() {
    local checkout tree
    _SEQ=$((_SEQ + 1))
    checkout="$SANDBOX/repo-$_SEQ"
    mkdir -p "$checkout"
    STORE="$(source_store_dir "$checkout")"
    APP="$STORE/frontend/crates/lucidos-app"
    EVENTS="$STORE/events"
    export STUB_STORE="$STORE" EVENTS
    mkdir -p "$STORE/bin" "$STORE/dists" "$STORE/toolchain"
    ln -s "$SANDBOX/toolchain" "$STORE/toolchain/1.2.3"
    printf '%s' "$checkout" > "$STORE/checkout"
    echo '{}' > "$STORE/trusted.json"
    echo "$ONE" > "$STORE/target"
    : > "$EVENTS"
    : > "$STORE/rendered"
    for tree in tree frontend; do
        mkdir -p "$STORE/$tree/crates/lucidos-app" "$STORE/$tree/target/debug"
        mkdir -p "$STORE/$tree/scripts"
        cp -R "$SCRIPT_DIR" "$STORE/$tree/scripts/lib"
        printf '[toolchain]\nchannel = "1.2.3"\n' > "$STORE/$tree/rust-toolchain.toml"
        # The stub npm stands in for the system's.
        echo "PROTECTED_SYSTEM_PATH=\"$SANDBOX/bin:\$PROTECTED_SYSTEM_PATH\"" >> "$STORE/$tree/scripts/lib/protected_build.sh"
        cp "$REPO_ROOT"/scripts/{build-store-frontend,release-staged-build,build-watch-start,build-watch-stop}.sh \
            "$STORE/$tree/scripts/"
        cat > "$STORE/$tree/scripts/codegen.sh" <<'CODEGEN'
#!/bin/bash
here="$(basename "$(cd "$(dirname "$0")/.." && pwd)")"
case "$1" in
    --cache-dir) [ -f "$STUB_STORE/rendered" ]; exit ;;
    --fill-cache) : > "$STUB_STORE/rendered" ;;
esac
echo "codegen $1 in $here" >> "$EVENTS"
CODEGEN
        cat > "$STORE/$tree/scripts/with-build-slot.sh" <<'SLOT'
#!/bin/bash
while [ "$1" != -- ]; do shift; done
shift
exec "$@"
SLOT
        chmod +x "$STORE/$tree"/scripts/*.sh
    done
    cp "$REPO_ROOT"/crates/lucidos-app/{dev-build-watch,atomic-dist}.mjs "$APP/"
    echo '{"name":"app"}' > "$APP/package.json"
    echo '{"workspaces":["crates/lucidos-app"]}' > "$STORE/frontend/package.json"
    mkdir -p "$STORE/frontend/node_modules/vite/bin"
    echo '{"name":"vite"}' > "$STORE/frontend/node_modules/vite/package.json"
    # Reads the plan first: `fail`, `hang` until the file `go` exists, or a build.
    cat > "$STORE/frontend/node_modules/vite/bin/vite.js" <<'VITE'
const fs = require('fs');
const path = require('path');
const store = process.env.STUB_STORE;
const plan = path.join(store, 'vite.plan');
const step = fs.existsSync(plan) ? fs.readFileSync(plan, 'utf8').trim() : 'ok';
const parent = process.env.LUCIDOS_DEV_BUILD_WATCH === String(process.ppid);
fs.appendFileSync(process.env.EVENTS, `vite ${step} ${parent ? 'lenient' : 'strict'} ${process.pid}\n`);
if (step === 'fail') { console.error('error during build:\nplanted failure'); process.exit(1); }
const source = fs.readFileSync(path.join(store, 'frontend/source.txt'), 'utf8');
const finish = async () => {
  fs.mkdirSync('dist.staging', { recursive: true });
  fs.writeFileSync('dist.staging/index.html', source);
  const { publishDistFolder } = await import(path.resolve('atomic-dist.mjs'));
  publishDistFolder(process.cwd(), process.env.LUCIDOS_DIST_FOLDER, process.env.LUCIDOS_BUILD_WATCH_BUILD_ID, {});
};
const poll = () => (step === 'hang' && !fs.existsSync(path.join(store, 'go')) ? setTimeout(poll, 50) : finish());
poll();
VITE
    cat > "$STORE/bin/lucidos-source-store" <<'PROGRAM'
#!/bin/bash
target="$(cat "$STUB_STORE/target")"
case "$1" in
    advance-frontend)
        echo "advance frontend=$(lock-state "$STUB_STORE/frontend.lock")" >> "$EVENTS"
        echo "$target" > "$STUB_STORE/frontend/source.txt"
        ;;
esac
echo "$target"
PROGRAM
    chmod +x "$STORE/bin/lucidos-source-store"
}

build() { # [VAR=value...]
    RC=0
    # The store keeps this output in frontend-build.log.
    env "$@" "$STORE/tree/scripts/build-store-frontend.sh" >/dev/null 2>&1 || RC=$?
}
record() { # <field>
    node -p 'String(JSON.parse(require("fs").readFileSync(process.argv[1]))[process.argv[2]])' \
        "$STORE/frontend-build.json" "$1"
}
count() { grep -c "$1" "$EVENTS" || true; }

test_a_build_publishes_the_folder_of_its_commit() {
    echo "test: a build publishes one folder, named for its commit"
    new_store
    build LUCIDOS_BUILD_WATCH_BUILD_ID=7-1-1
    assert_eq 0 "$RC" "the build succeeds"
    assert_eq "$ONE" "$(cat "$STORE/dists/$ONE/index.html")" "the folder holds the build target"
    assert_eq "$STORE/dists/$ONE" "$(readlink "$APP/dist")" "dist is a link to it"
    assert_eq "ok $ONE 7-1-1" "$(record state) $(record commit) $(record build_id)" "the record names it"
    assert_eq "7-1-1" "$(cat "$APP/.build-watch/published")" "the watch can read the published id"
    assert_eq "advance frontend=held" "$(grep '^advance' "$EVENTS")" "the tree moves under its lock"
    assert_eq 1 "$(count '^vite ok lenient')" "a chunk over its budget does not fail it"
    assert_has "Building the frontend of $ONE" "$(cat "$STORE/frontend-build.log")" "the log is kept"

    build LUCIDOS_BUILD_WATCH_BUILD_ID=8-1-1
    assert_eq "0 1" "$RC $(count '^vite')" "a target with a folder costs no build"
    assert_eq "8-1-1" "$(cat "$APP/.build-watch/published")" "the newest run owns the published id"

    echo "$TWO" > "$STORE/target"
    build
    assert_eq "$STORE/dists/$TWO" "$(readlink "$APP/dist")" "the next target moves the link"
    assert_eq "$ONE" "$(cat "$STORE/dists/$ONE/index.html")" "the older folder never changes"
}

test_a_failed_build_keeps_the_last_folder() {
    echo "test: a failed build is recorded, and the last good folder stays"
    new_store
    build
    echo "$TWO" > "$STORE/target"
    echo fail > "$STORE/vite.plan"
    build
    assert_eq 1 "$RC" "the build fails"
    assert_eq "failed $TWO build" "$(record state) $(record commit) $(record stage)" "the record names the stage"
    assert_eq "planted failure" "$(record error)" "and the first error"
    assert_eq "$STORE/dists/$ONE" "$(readlink "$APP/dist")" "dist still points at the good one"
    rm "$STORE/vite.plan"
    build
    assert_eq "0 ok" "$RC $(record state)" "a retry of the same commit succeeds"
}

test_dependencies() {
    echo "test: dependencies install before a build, and never twice for one lockfile"
    new_store
    echo fail > "$STORE/npm.plan"
    build
    assert_eq "0 2" "$RC $(count '^npm')" "one failed npm ci is repeated"
    echo "$TWO" > "$STORE/target"
    build
    assert_eq "0 2" "$RC $(count '^npm')" "unchanged manifests install nothing"
    echo '{"workspaces":["crates/lucidos-app"],"x":1}' > "$STORE/frontend/package.json"
    echo 3333333333333333333333333333333333333333 > "$STORE/target"
    printf 'fail\nfail\n' > "$STORE/npm.plan"
    build
    assert_eq "1 failed install" "$RC $(record state) $(record stage)" "two failures fail the build"
    build
    assert_eq "0 ok" "$RC $(record state)" "a retry installs again"
}

test_a_missing_rendering_comes_from_the_build_tree() {
    echo "test: generated files that nobody rendered yet come from the build tree"
    new_store
    rm "$STORE/rendered"
    engine_answers current .launch/debug/plain
    build
    assert_eq 0 "$RC" "the build succeeds"
    assert_has "cargo build tree=held" "$(cat "$EVENTS")" "cargo runs under the tree lock"
    assert_has "codegen --fill-cache in tree" "$(cat "$EVENTS")" "the build tree renders"
    assert_has "codegen --cached-only in frontend" "$(cat "$EVENTS")" "the frontend tree reads the cache"

    new_store
    rm "$STORE/rendered"
    cat > "$STORE/frontend/scripts/codegen.sh" <<'CODEGEN'
#!/bin/bash
[ "$1" = --cache-dir ] || exit 0
[ -f "$STUB_STORE/rendered" ] && exit 0
[ -f "$STUB_STORE/moved" ] || { : > "$STUB_STORE/moved"; echo "$TWO" > "$STUB_STORE/target"; }
exit 1
CODEGEN
    engine_answers current .launch/debug/plain/staged
    export TWO
    build
    assert_eq "0 ok $TWO" "$RC $(record state) $(record commit)" "a target that moves meanwhile is built instead"
    if [ ! -e "$STORE/dists/$ONE" ]; then pass "the older commit got no folder"; else fail "the older commit got a folder"; fi
}

# An engine in <folder> of the build tree that answers <state> when asked
# whether it covers the build target.
engine_answers() { # <state> <folder>
    mkdir -p "$STORE/tree/$2"
    printf '#!/bin/bash\necho %s\n' "$1" > "$STORE/tree/$2/lucidos-engine"
    chmod +x "$STORE/tree/$2/lucidos-engine"
}

test_a_frontend_waits_for_the_engine_of_its_commit() {
    echo "test: a frontend that needs a new engine waits for its build"
    new_store
    build
    echo "$TWO" > "$STORE/target"
    rm "$STORE/rendered"
    engine_answers stale .launch/debug/plain
    build LUCIDOS_BUILD_WATCH_BUILD_ID=9-1-1
    assert_eq 5 "$RC" "it reports the wait"
    assert_eq "waiting $TWO" "$(record state) $(record commit)" "the record says so"
    assert_eq "0 1" "$(count '^cargo') $(count '^vite')" "nothing compiles for it"
    assert_eq "$STORE/dists/$ONE" "$(readlink "$APP/dist")" "the last folder stays"
    assert_eq "9-1-1" "$(cat "$APP/.build-watch/published")" "the watch reads its run as done"
    engine_answers current .launch/debug/plain/staged
    build
    assert_eq "0 ok" "$RC $(record state)" "the staged engine ends the wait"
}

test_an_orphaned_vite_keeps_the_lock() {
    echo "test: a Vite whose script was killed still holds the frontend lock"
    new_store
    echo hang > "$STORE/vite.plan"
    "$STORE/tree/scripts/build-store-frontend.sh" >/dev/null 2>&1 &
    local script=$!
    STARTED="$STARTED $script"
    wait_until 20 grep -q '^vite hang' "$EVENTS" || fail "Vite never started"
    kill -KILL "$script"
    wait "$script" 2>/dev/null
    assert_eq held "$(lock-state "$STORE/frontend.lock")" "no second build can move the tree"
    : > "$STORE/go"
    if wait_until 20 lock_is_free "$STORE/frontend.lock"; then pass "it lets go when it ends"; else fail "the lock never freed"; fi
    assert_eq "$ONE" "$(cat "$STORE/dists/$ONE/index.html")" "its folder holds its own commit"
}
lock_is_free() { [ "$(lock-state "$1")" = free ]; }

test_only_a_store_builds() {
    echo "test: neither script runs from a checkout"
    local rc=0 out
    out="$("$REPO_ROOT/scripts/build-store-frontend.sh" 2>&1)" || rc=$?
    assert_eq 1 "$rc" "the frontend build refuses"
    assert_has "is not in a source store" "$out" "and says why"
    rc=0
    "$REPO_ROOT/scripts/release-staged-build.sh" "$SANDBOX/none" >/dev/null 2>&1 || rc=$?
    assert_eq 1 "$rc" "the release refuses"
}

# A staged build whose engine was compiled from <commit>, and answers <state>
# when asked whether it covers the build target.
stage() { # <commit> <state>
    LAUNCH="$STORE/tree/.launch/debug/plain"
    mkdir -p "$LAUNCH/staged"
    local name
    for name in lucidos-gateway lucidos lucidos-source-store; do
        cp "$STORE/bin/lucidos-source-store" "$LAUNCH/staged/$name"
    done
    # shellcheck disable=SC2016 # the written script expands it
    printf '#!/bin/bash\n[ "${2:-}" = --source-state ] && echo %s || echo %s\n' "$2" "${1:0:10}" \
        > "$LAUNCH/staged/lucidos-engine"
    chmod +x "$LAUNCH/staged/lucidos-engine"
}
release() {
    RC=0
    "$STORE/tree/scripts/release-staged-build.sh" "$LAUNCH" || RC=$?
}
folder() { mkdir -p "$STORE/dists/$1" && echo x > "$STORE/dists/$1/index.html"; }
published() { [ -x "$LAUNCH/lucidos-engine" ] && echo yes || echo no; }

test_a_staged_engine_waits_for_its_frontend() {
    echo "test: a staged engine is published once its frontend is there"
    new_store
    echo "$TWO" > "$STORE/target"
    stage "$TWO" current
    release
    assert_eq "3 no" "$RC $(published)" "without a folder it waits"
    folder "$ONE"
    release
    assert_eq "3 no" "$RC $(published)" "an older folder never releases it"
    folder "$TWO"
    release
    assert_eq "0 yes" "$RC $(published)" "its own folder does"
    if [ ! -e "$LAUNCH/staged" ]; then pass "nothing stays staged"; else fail "the staged build stayed"; fi
    release
    assert_eq 0 "$RC" "a second release finds nothing to do"

    new_store
    echo "$TWO" > "$STORE/target"
    folder "$TWO"
    stage "$ONE" stale
    release
    assert_eq "3 no" "$RC $(published)" "the target's folder does not fit an engine the target left behind"
    stage "$ONE" current
    release
    assert_eq "0 yes" "$RC $(published)" "it fits one that covers the target"
}

status_is() { # <ok> <commit>
    [ "$(node -p 'String(JSON.parse(require("fs").readFileSync(process.argv[1])).ok)' \
        "$APP/.build-watch/status.json" 2>/dev/null)" = "$1" ] && [ "$(record commit)" = "$2" ] \
        && [ "$(record state)" != building ]
}

record_is() { [ "$(record state)" = "$1" ]; }

test_the_watch_follows_the_build_target() {
    echo "test: the build-watch in a store builds each new target once"
    new_store
    local bw="$APP/.build-watch" started pid builds
    # A short poll keeps the test fast.
    sed -i.old 's/^const POLL_MS = .*/const POLL_MS = 200;/' "$APP/dev-build-watch.mjs"
    started="$("$STORE/tree/scripts/build-watch-start.sh" "$APP")"
    pid="$(echo "$started" | awk '{print $2}')"
    STARTED="$STARTED $pid"
    if wait_until 30 status_is true "$ONE"; then pass "its first build is the target"; else
        fail "no first build: $(cat "$bw/log")"
    fi
    assert_eq ready "$(build_watch_readiness "$bw")" "it reads as ready"

    echo fail > "$STORE/vite.plan"
    echo "$TWO" > "$STORE/target"
    if wait_until 30 status_is false "$TWO"; then pass "a new target builds without a file event"; else
        fail "the new target never built: $(cat "$bw/log")"
    fi
    assert_eq ready_failed "$(build_watch_readiness "$bw")" "a failed target reads as failed"
    builds="$(count '^vite')"
    sleep 1.5
    assert_eq "$builds" "$(count '^vite')" "a broken commit does not build in a loop"

    rm "$STORE/vite.plan"
    build
    if wait_until 30 status_is true "$TWO"; then pass "a retry that another process ran turns it green"; else
        fail "the watch never saw the retry: $(cat "$bw/log")"
    fi

    echo 3333333333333333333333333333333333333333 > "$STORE/target"
    rm "$STORE/rendered"
    engine_answers stale .launch/debug/plain
    if wait_until 30 record_is waiting; then pass "a target that needs a new engine waits"; else
        fail "the watch did not wait: $(cat "$bw/log")"
    fi
    wait_until 10 grep -q "waits for the engine" "$bw/log" || fail "the log does not say why"
    assert_eq ready "$(build_watch_readiness "$bw")" "waiting is no failure"
    : > "$STORE/rendered"
    build
    if wait_until 30 grep -q 'the frontend is there' "$bw/log"; then pass "it follows once the folder is there"; else
        fail "the watch never followed: $(cat "$bw/log")"
    fi
    kill -USR2 "$pid"
    if wait_until 10 lock_is_free "$bw/watch.lock"; then pass "it stops"; else fail "the watch did not stop"; fi
}

test_a_build_publishes_the_folder_of_its_commit
test_a_failed_build_keeps_the_last_folder
test_dependencies
test_a_missing_rendering_comes_from_the_build_tree
test_a_frontend_waits_for_the_engine_of_its_commit
test_an_orphaned_vite_keeps_the_lock
test_only_a_store_builds
test_a_staged_engine_waits_for_its_frontend
test_the_watch_follows_the_build_target

echo ""
echo "store_frontend_test: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]

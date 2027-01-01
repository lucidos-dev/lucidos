#!/bin/bash
# Tests for scripts/lib/source_store.sh: which stack continues in the store's
# build tree, which runs in place, and what a refused launch says.
#
# Hermetic. Every checkout and the private folder sit in a mktemp sandbox with
# its own HOME. The entry scripts are the real ones, cut where they would first
# touch a workspace, a port or Postgres. The store program and cargo are stubs.
#
# Run: ./scripts/lib/source_store_test.sh
set -u

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SANDBOX="$(cd "$(mktemp -d)" && pwd -P)"
trap 'rm -rf "$SANDBOX"' EXIT

export HOME="$SANDBOX/home"
export LUCIDOS_PRIVATE_DIR="$SANDBOX/private"
export GIT_CONFIG_NOSYSTEM=1
export GIT_AUTHOR_NAME=Test GIT_AUTHOR_EMAIL=test@example.com
export GIT_COMMITTER_NAME=Test GIT_COMMITTER_EMAIL=test@example.com
unset LUCIDOS_WORKSPACE LUCIDOS_NO_GATEWAY LUCIDOS_ALLOW_WORKTREE_STACK LUCIDOS_LAUNCH_TREE \
    LUCIDOS_BUILD_SLOT_HELD LUCIDOS_BUILD_SLOT_FD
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
assert_lacks() { # <needle> <text> <label>
    case "$2" in *"$1"*) fail "$3 (found '$1' in: $2)" ;; *) pass "$3" ;; esac
}

# shellcheck source=scripts/lib/workspace.sh
source "$SCRIPT_DIR/workspace.sh"
unset RUSTC_WRAPPER

# Prints whether another process holds <lock>.
cat > "$SANDBOX/bin/lock-state" <<'STATE'
#!/bin/bash
perl -MFcntl=:flock -e '
    open(my $f, ">>", $ARGV[0]) or die $!;
    print flock($f, LOCK_EX | LOCK_NB) ? "free" : "held"
' "$1"
STATE

# Stands in for the store program. `prepare` makes the store that the real one
# would make, with a copy of the checkout as its tree.
cat > "$SANDBOX/bin/store-program" <<'PROGRAM'
#!/bin/bash
store="$STUB_STORE"
echo "$* lock=$(lock-state "$store/tree.lock")" >> "$STUB_LOG"
case "$1" in
    prepare)
        [ -z "${STUB_DECLINES:-}" ] || { echo "Nothing was built or changed."; exit 1; }
        mkdir -p "$store/tree"
        cp -R "$2/scripts" "$2/rust-toolchain.toml" "$store/tree/"
        printf '%s' "$2" > "$store/checkout"
        echo '{}' > "$store/trusted.json"
        ;;
    advance)
        [ -z "${STUB_ADVANCE_FAILS:-}" ] || exit 1
        echo advanced > "$store/tree/source.txt"
        echo 1111111111111111111111111111111111111111
        ;;
esac
PROGRAM

# A build writes the stand-ins to its target folder.
cat > "$SANDBOX/bin/cargo" <<'CARGO'
#!/bin/bash
echo "$PWD|${CARGO_TARGET_DIR:-}|$*|lock=$(lock-state "$STUB_STORE/tree.lock")" >> "$STUB_CARGO"
[ -z "${STUB_CARGO_FAILS:-}" ] || exit 1
out="${CARGO_TARGET_DIR:-$PWD/target}/debug"
mkdir -p "$out"
cp "$SANDBOX_BIN/store-program" "$out/lucidos-source-store"
for bin in lucidos-engine lucidos-gateway lucidos lucidos-codegen; do
    printf '#!/bin/sh\necho current\n' > "$out/$bin"
    chmod +x "$out/$bin"
done
CARGO
mkdir -p "$SANDBOX/sysroot/bin"
mv "$SANDBOX/bin/cargo" "$SANDBOX/sysroot/bin/cargo"
printf '#!/bin/sh\necho "%s"\n' "$SANDBOX/sysroot" > "$SANDBOX/bin/rustc"
cp "$SANDBOX/bin/rustc" "$SANDBOX/sysroot/bin/rustc"
chmod +x "$SANDBOX"/bin/* "$SANDBOX"/sysroot/bin/*
export SANDBOX_BIN="$SANDBOX/bin"
export PATH="$SANDBOX_BIN:$PATH"

# Cut the real entry script before its first step on a workspace, and report
# where it got to.
# INVARIANT: Without the line to cut at, the copy would start a real stack.
cut_entry_script() { # <script> <dst>
    grep -q '^resolve_workspace$' "$1" || { echo "FAIL: no line to cut $1 at"; exit 1; }
    sed '/^resolve_workspace$/,$d' "$1" > "$2"
    # shellcheck disable=SC2016 # expanded by the entry script
    echo 'echo "RUNS project=$PROJECT_DIR checkout=$(checkout_dir) workspace=$WORKSPACE build=$BUILD in-place=$STACK_RUNS_IN_PLACE cwd=$PWD"' \
        >> "$2"
    chmod +x "$2"
}

_SEQ=0
# Sets REPO to a checkout at <path>, and points the stubs at its store.
new_checkout() { # [path]
    _SEQ=$((_SEQ + 1))
    REPO="${1:-$SANDBOX/repo-$_SEQ}"
    mkdir -p "$REPO/scripts"
    cp -R "$SCRIPT_DIR" "$REPO/scripts/lib"
    printf '[toolchain]\nchannel = "1.2.3"\n' > "$REPO/rust-toolchain.toml"
    echo 'check_prereqs() { :; }' >> "$REPO/scripts/lib/preflight.sh"
    cut_entry_script "$SCRIPT_DIR/../web-dev.sh" "$REPO/scripts/web-dev.sh"
    cut_entry_script "$SCRIPT_DIR/../tauri-dev.sh" "$REPO/scripts/tauri-dev.sh"
    cp "$SCRIPT_DIR/../run.sh" "$REPO/scripts/run.sh"
    cat > "$REPO/scripts/with-build-slot.sh" <<'SLOT'
#!/bin/bash
if [ "$3" = --lease ]; then echo unleased; exit 0; fi
while [ "$1" != -- ]; do shift; done
shift
exec "$@"
SLOT
    printf '#!/bin/bash\nexit 1\n' > "$REPO/scripts/codegen.sh"
    cp "$SCRIPT_DIR/../release-staged-build.sh" "$REPO/scripts/"
    # The stub engine's build id is `current`, so this is its own folder.
    cat > "$REPO/scripts/build-store-frontend.sh" <<'FRONTEND'
#!/bin/bash
echo "frontend lock=$(lock-state "$STUB_STORE/tree.lock")" >> "$STUB_LOG"
[ -z "${STUB_FRONTEND_FAILS:-}" ] || exit "$STUB_FRONTEND_FAILS"
mkdir -p "$STUB_STORE/dists/current0" && echo x > "$STUB_STORE/dists/current0/index.html"
FRONTEND
    chmod +x "$REPO"/scripts/*.sh
    use_checkout "$REPO"
}

use_checkout() { # <checkout>
    REPO="$1"
    STORE="$(source_store_dir "$REPO")"
    export STUB_STORE="$STORE" STUB_LOG="$SANDBOX/program-$_SEQ.log" STUB_CARGO="$SANDBOX/cargo-$_SEQ.log"
    : > "$STUB_LOG"
    : > "$STUB_CARGO"
}

# The store as a finished launch leaves it.
finish_store() {
    mkdir -p "$STORE/bin"
    cp "$SANDBOX_BIN/store-program" "$STORE/bin/lucidos-source-store"
    store-program prepare "$REPO"
    provision_protected_toolchain "$STORE" "$STORE/tree"
    : > "$STUB_LOG"
}

# Sets OUT and RC. No terminal is attached.
launch() { # <script> <args...>
    local script="$1"
    shift
    RC=0
    OUT="$("$REPO/scripts/$script" "$@" 2>&1 </dev/null)" || RC=$?
}

test_a_first_launch_builds_the_store_and_continues_there() {
    echo "test: a first launch prepares the store and continues in its tree"
    new_checkout
    launch web-dev.sh -w dev -b
    assert_eq 0 "$RC" "the launch goes on"
    assert_has "RUNS project=$STORE/tree checkout=$REPO workspace=dev build=1 in-place=" "$OUT" \
        "it continues in the build tree, for the same checkout"
    assert_has " cwd=$STORE/tree" "$OUT" "it leaves the folder that the owner typed it in"
    assert_eq "/|$STORE/bootstrap|build --manifest-path $REPO/Cargo.toml --config $REPO/.cargo/config.toml --locked -p lucidos-source-store|lock=free" \
        "$(cat "$STUB_CARGO")" "the program compiles into the store, never into the checkout"
    assert_eq "$(printf 'prepare %s lock=free\nadvance %s --lock-held lock=held' "$REPO" "$REPO")" \
        "$(cat "$STUB_LOG")" "the owner answers first, and the tree moves under its lock"
}

test_no_launch_starts_from_the_checkout() {
    echo "test: every owner launch ends in the store"
    new_checkout
    finish_store
    local script
    for script in web-dev.sh tauri-dev.sh; do
        launch "$script" -w dev
        assert_has "RUNS project=$STORE/tree " "$OUT" "$script without -b uses the last build"
    done
    assert_eq "" "$(cat "$STUB_LOG")" "a launch without -b asks and advances nothing"
    launch run.sh -w dev
    assert_has "RUNS project=$STORE/tree " "$OUT" "run.sh continues in the store"
    LUCIDOS_LAUNCH_TREE=off launch web-dev.sh -w dev
    assert_has "RUNS project=$STORE/tree " "$OUT" "LUCIDOS_LAUNCH_TREE=off does not opt out"
    STACK_RUNS_IN_PLACE=1 launch web-dev.sh -w dev
    assert_has "RUNS project=$STORE/tree " "$OUT" "the environment cannot opt out"
    LUCIDOS_NO_GATEWAY=1 launch web-dev.sh -w dev
    assert_has "RUNS project=$STORE/tree " "$OUT" "a direct engine continues in the store"
}

test_a_launch_without_a_store_needs_b() {
    echo "test: without a store, a launch without -b stops"
    new_checkout
    launch web-dev.sh -w dev
    assert_eq 1 "$RC" "the launch stops"
    assert_has "Run the same command again with -b." "$OUT" "it names the next step"
    assert_lacks RUNS "$OUT" "nothing ran from the checkout"
}

test_yes_and_the_cli_reach_the_program() {
    echo "test: --yes and the store's own CLI reach the program"
    new_checkout
    finish_store
    mkdir -p "$STORE/tree/.launch/debug/plain"
    printf '#!/bin/sh\n' > "$STORE/tree/.launch/debug/plain/lucidos"
    chmod +x "$STORE/tree/.launch/debug/plain/lucidos"
    launch web-dev.sh -w dev -b --yes
    assert_has "prepare $REPO --yes --cli $STORE/tree/.launch/debug/plain/lucidos lock=free" \
        "$(cat "$STUB_LOG")" "both options are passed"
    launch web-dev.sh -w dev -b
    assert_has "prepare $REPO --cli" "$(cat "$STUB_LOG")" "without --yes the program asks"
}

test_a_refusal_builds_nothing() {
    echo "test: a declined launch and a failed advance both stop"
    new_checkout
    STUB_DECLINES=1 launch web-dev.sh -w dev -b
    assert_eq 1 "$RC" "a declined launch fails"
    assert_lacks advance "$(cat "$STUB_LOG")" "the tree did not move"
    assert_lacks RUNS "$OUT" "nothing continued"
    STUB_ADVANCE_FAILS=1 launch web-dev.sh -w dev -b
    assert_eq 1 "$RC" "a failed advance fails the launch"
    assert_lacks RUNS "$OUT" "nothing continued on the older tree"
    new_checkout
    STUB_CARGO_FAILS=1 launch web-dev.sh -w dev -b
    assert_eq 1 "$RC" "a store program that does not compile fails the launch"
    assert_lacks RUNS "$OUT" "nothing continued without it"
}

test_a_relative_workspace_keeps_its_meaning() {
    echo "test: a relative workspace path still counts from the checkout"
    new_checkout
    finish_store
    launch web-dev.sh -w ./my/ws
    assert_has "workspace=$REPO/./my/ws " "$OUT" "it names a folder of the checkout"
    launch web-dev.sh -w /some/ws
    assert_has "workspace=/some/ws " "$OUT" "an absolute path stays"
    LUCIDOS_WORKSPACE=./env/ws launch web-dev.sh
    assert_has "workspace=$REPO/./env/ws " "$OUT" "so does one from the environment"
}

test_the_upgrade_build() {
    echo "test: an older engine's build runs in place until a store exists"
    new_checkout "$SANDBOX/it's a repo"
    launch web-dev.sh -w "$SANDBOX/ws" --engine-build --publish-to "$REPO/.launch/debug/plain"
    assert_has "RUNS project=$REPO checkout=$REPO " "$OUT" "the first one builds in place"
    assert_has "in-place=1" "$OUT" "and is marked as such"
    finish_store
    launch web-dev.sh -w "$SANDBOX/ws" --engine-build --publish-to "$REPO/.launch/debug/plain"
    assert_eq 1 "$RC" "with a store it fails"
    local told command
    told="$(printf '%s\n' "$OUT" | grep '^ERROR: Relaunch Lucidos')"
    command="${told#*In a terminal: }"
    assert_has "-w '$SANDBOX/ws' -b" "$command" "the text names the workspace and -b"
    assert_has "RUNS project=$STORE/tree " "$(bash -c "$command" 2>&1 </dev/null)" \
        "the command it names works as printed"
    launch web-dev.sh -w "$SANDBOX/ws" --engine-build --publish-to "$REPO/.launch/release/plain"
    assert_has "./scripts/run.sh -w '$SANDBOX/ws'" "$OUT" "a release install is told run.sh"
}

test_worktrees() {
    echo "test: a linked worktree has its own store, an agent's builds in place"
    new_checkout
    git -C "$REPO" init -q
    git -C "$REPO" add -A
    git -C "$REPO" commit -qm first
    local main="$REPO" main_store="$STORE"
    git -C "$main" worktree add -q --detach "$SANDBOX/linked-$_SEQ" HEAD
    use_checkout "$SANDBOX/linked-$_SEQ"
    launch web-dev.sh -w dev -b
    assert_has "RUNS project=$STORE/tree checkout=$REPO " "$OUT" "the linked worktree used a store"
    if [ "$STORE" != "$main_store" ]; then pass "a store of its own"; else fail "it shares the main one"; fi

    git -C "$main" worktree add -q --detach "$SANDBOX/ws/.lucidos/worktrees/thread-1" HEAD
    use_checkout "$SANDBOX/ws/.lucidos/worktrees/thread-1"
    launch web-dev.sh -w dev -b
    assert_eq 1 "$RC" "an agent worktree still cannot start the shared stack"
    assert_lacks RUNS "$OUT" "nothing ran"
    launch web-dev.sh -w dev --engine-build
    assert_has "RUNS project=$REPO " "$OUT" "its build runs in place"
    if [ ! -e "$STORE" ]; then pass "it gets no store"; else fail "it got a store"; fi
}

test_the_last_guard() {
    echo "test: a program outside the store never becomes a long-lived stack"
    new_checkout
    finish_store
    local own=".launch/debug/plain/lucidos-engine"
    assert_eq allowed "$(guard "$STORE/tree" "$STORE/tree/$own")" "a build in the store may run"
    assert_eq refused "$(guard "$STORE/tree" "$REPO/$own")" "the checkout's build is refused"
    assert_eq refused "$(guard "$STORE/tree" "$STORE/tree/target/debug/lucidos-engine")" \
        "a build that nobody published is refused"
    assert_eq refused "$(guard "$REPO" "$REPO/$own")" "a stack from the checkout is refused"
    assert_eq allowed "$(guard "$REPO" "$REPO/$own" 1)" "the harness may run in place"
}

test_a_launch_starts_only_what_was_published() {
    echo "test: a launch without -b never starts a build that nobody published"
    new_checkout
    finish_store
    local dir launch="$STORE/tree/.launch/debug/plain"
    mkdir -p "$STORE/tree/target/debug" "$launch"
    for dir in "$STORE/tree/target/debug" "$launch"; do
        assert_eq "" "$(located)" "nothing is found before $(basename "$dir") is there"
        touch "$dir/lucidos-engine" "$dir/lucidos-gateway"
    done
    assert_eq "$launch/lucidos-engine" "$(located)" "the published engine is found"
}
located() {
    (unset ENGINE_BIN; PROJECT_DIR="$STORE/tree"; locate_launch_binaries >/dev/null; echo "${ENGINE_BIN:-}")
}

# shellcheck disable=SC2034 # read by assert_stack_is_protected
guard() { # <project> <program> [in-place]
    PROJECT_DIR="$1"
    STACK_RUNS_IN_PLACE="${3:-}"
    if assert_stack_is_protected "$2" 2>/dev/null; then echo allowed; else echo refused; fi
}

test_only_a_build_tree_counts_as_one() {
    echo "test: which folders are a build tree"
    new_checkout
    finish_store
    mkdir -p "$STORE/tree/crates" "$STORE/frontend/crates" "$STORE/dists"
    ln -s "$STORE/tree" "$SANDBOX/link-$_SEQ"
    assert_eq "$STORE" "$(source_store_above "$STORE/tree")" "the tree itself"
    assert_eq "$STORE" "$(source_store_above "$SANDBOX/link-$_SEQ")" "a link to it"
    assert_eq "$STORE" "$(source_store_above "$STORE/frontend")" "the frontend tree"
    assert_eq "" "$(source_store_above "$STORE/tree/crates")" "a folder inside it is not"
    assert_eq "" "$(source_store_above "$STORE/frontend/crates")" "a folder inside the frontend tree is not"
    assert_eq "" "$(source_store_above "$STORE/dists")" "another folder of the store is not"
    assert_eq "" "$(source_store_above "$STORE")" "the store is not"
    assert_eq "" "$(source_store_above "$REPO")" "the checkout is not"
    assert_eq "$REPO" "$(PROJECT_DIR="$STORE/tree" checkout_dir)" "the tree knows its checkout"
    assert_eq "$REPO" "$(PROJECT_DIR="$REPO" checkout_dir)" "a checkout is its own"
}

# The real build_or_find_engine, as web-dev.sh runs it in the build tree.
# shellcheck disable=SC2329 # build_or_find_engine calls the stub
build_in_the_store() {
    OUT="$(
        set -e
        cd "$STORE/tree"
        PROJECT_DIR="$STORE/tree"
        WORKSPACE_LIB_DIR="$STORE/tree/scripts/lib"
        BUILD=1
        sign_engine_binary() { :; }
        build_or_find_engine || exit 1
        echo "engine=${ENGINE_BIN:-} wrapper=${RUSTC_WRAPPER-unset}"
    )" 2>&1
}

test_a_build_compiles_the_store_under_its_lock() {
    echo "test: a build compiles and publishes the store's tree under its lock"
    new_checkout
    finish_store
    mkdir -p "$STORE/bootstrap"
    build_in_the_store || fail "the build failed: $OUT"
    assert_has "engine=$STORE/tree/.launch/debug/plain/lucidos-engine wrapper=unset" "$OUT" "it publishes into the tree"
    assert_eq "$(printf 'advance %s --lock-held lock=held\nfrontend lock=free' "$REPO")" "$(cat "$STUB_LOG")" \
        "the tree moves once, under the lock, and the frontend builds after it"
    if [ ! -e "$STORE/tree/.launch/debug/plain/staged" ]; then pass "nothing stays staged"; else fail "the build stayed staged"; fi
    assert_has "/|$STORE/tree/target|build --manifest-path $STORE/tree/Cargo.toml" "$(cat "$STUB_CARGO")" "cargo builds the tree, and starts where no config can be planted"
    assert_has "-p lucidos-source-store" "$(cat "$STUB_CARGO")" "the store program is built too"
    assert_lacks "lock=free" "$(cat "$STUB_CARGO")" "the lock covers cargo"
    if [ -x "$STORE/bin/lucidos-source-store" ] && [ ! -e "$STORE/bootstrap" ]; then
        pass "the published program replaces the first one"
    else
        fail "the store kept its first program"
    fi
    if [ ! -e "$REPO/target" ] && [ ! -e "$REPO/.launch" ]; then
        pass "the checkout got no build output"
    else
        fail "the checkout got build output"
    fi
    rm -rf "$STORE/dists"
    echo old > "$STORE/tree/.launch/debug/plain/lucidos-engine"
    if STUB_FRONTEND_FAILS=1 build_in_the_store; then
        fail "a failed frontend still launched"
    else
        pass "a failed frontend stops the launch"
    fi
    assert_has "the frontend build failed" "$OUT" "and says so"
    assert_eq old "$(cat "$STORE/tree/.launch/debug/plain/lucidos-engine")" "the published engine stays"
    if STUB_FRONTEND_FAILS=5 build_in_the_store; then
        fail "a target past the built engine still launched"
    else
        pass "a target past the built engine stops the launch"
    fi
    assert_has "newer changes arrived during the build" "$OUT" "and asks for the next build"
    ENGINE_BUILD_ONLY=1 build_in_the_store || fail "the background build failed: $OUT"
    assert_eq old "$(cat "$STORE/tree/.launch/debug/plain/lucidos-engine")" "a background build publishes nothing itself"
    if [ -x "$STORE/tree/.launch/debug/plain/staged/lucidos-engine" ]; then
        pass "it leaves its engine staged"
    else
        fail "it staged nothing"
    fi
    : > "$STUB_LOG"
    if STUB_ADVANCE_FAILS=1 build_in_the_store; then
        fail "a failed advance still built"
    else
        pass "a failed advance fails the build"
    fi
}

test_a_first_launch_builds_the_store_and_continues_there
test_no_launch_starts_from_the_checkout
test_a_launch_without_a_store_needs_b
test_yes_and_the_cli_reach_the_program
test_a_refusal_builds_nothing
test_a_relative_workspace_keeps_its_meaning
test_the_upgrade_build
test_worktrees
test_the_last_guard
test_a_launch_starts_only_what_was_published
test_only_a_build_tree_counts_as_one
test_a_build_compiles_the_store_under_its_lock

echo ""
echo "source_store_test: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]

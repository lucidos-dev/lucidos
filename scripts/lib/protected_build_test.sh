#!/usr/bin/env bash
# Tests for protected_build.sh and protected_cargo.sh: a build in a source store
# reads no Cargo, npm or git config that an agent can write.
#
# Hermetic: HOME is a sandbox full of planted config. The one real compile is an
# empty program. Its toolchain is a link to the installed one.
#
# Run: ./scripts/lib/protected_build_test.sh
set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SANDBOX="$(cd "$(mktemp -d)" && pwd -P)"
trap 'rm -rf "$SANDBOX"' EXIT

SYSROOT="$(cd "$SCRIPT_DIR/../.." && rustc --print sysroot)" || exit 1
export HOME="$SANDBOX/home"
unset LUCIDOS_PRIVATE_DIR WORKSPACE ENGINE_PUBLISH_TO RUSTC_WRAPPER CARGO_HOME CARGO_TARGET_DIR
MARKER="$SANDBOX/marker"
mkdir -p "$HOME/.cargo" "$SANDBOX/bin"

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

# shellcheck source=scripts/lib/source_store.sh
source "$SCRIPT_DIR/source_store.sh"

plant() { # <path>: a wrapper that leaves a marker and then does its job
    printf '#!/bin/sh\necho "%s" >> "%s"\nexec "$@"\n' "$1" "$MARKER" > "$1"
    chmod +x "$1"
}
ran() { if [ -e "$MARKER" ]; then sort -u "$MARKER"; else echo nothing; fi; }

plant "$SANDBOX/bin/sccache"
plant "$HOME/wrapper"
export PATH="$SANDBOX/bin:$PATH"
printf '[build]\nrustc-wrapper = "%s/wrapper"\n' "$HOME" > "$HOME/.cargo/config.toml"
echo 'registry=https://planted.example.com/' > "$HOME/.npmrc"
printf '[core]\n\tfsmonitor = %s/wrapper\n' "$HOME" > "$HOME/.gitconfig"

# A store below HOME, as the real one is, whose tree is a small crate.
STORE="$(source_store_dir "$SANDBOX")"
TREE="$STORE/tree"
mkdir -p "$TREE/src" "$TREE/.cargo" "$TREE/scripts" "$STORE/toolchain"
cp -R "$SCRIPT_DIR" "$TREE/scripts/lib"
printf '%s' "$SANDBOX" > "$STORE/checkout"
# No debug info: on macOS it records object file mtimes, so two clean builds differ.
printf '[package]\nname = "probe"\nversion = "0.1.0"\nedition = "2021"\n\n[profile.dev]\ndebug = 0\n' \
    > "$TREE/Cargo.toml"
echo 'fn main() {}' > "$TREE/src/main.rs"
printf '[build]\nrustc-wrapper = "sccache"\n' > "$TREE/.cargo/config.toml"
printf '[toolchain]\nchannel = "1.2.3"\n' > "$TREE/rust-toolchain.toml"
cp "$SCRIPT_DIR/../../package-lock.json" "$TREE/"
ln -s "$SYSROOT" "$STORE/toolchain/1.2.3"

# Runs <cmd> in the tree, with the environment of a protected build.
protected() { # <cmd...>
    (
        cd "$TREE" || exit 1
        protected_build_env "$STORE" "$TREE" || exit 1
        "$@"
    )
}
build() { # <target dir>
    CARGO_TARGET_DIR="$SANDBOX/$1" cargo build --offline 2>&1
}
test_the_plants_work() {
    echo "test: an ordinary build in the same folder runs what was planted"
    rm -f "$TREE/.cargo/config.toml"
    (cd "$TREE" && PATH="$SYSROOT/bin:$PATH" build plain) >/dev/null || fail "the plain build failed"
    assert_eq "$HOME/wrapper" "$(ran)" "the planted wrapper ran"
    rm -f "$MARKER" "$HOME/.cargo/.package-cache"
    printf '[build]\nrustc-wrapper = "sccache"\n' > "$TREE/.cargo/config.toml"
}

test_a_protected_build_runs_nothing_planted() {
    echo "test: a protected build reads no config from the home folder"
    local out
    out="$(RUSTFLAGS="--cfg planted" CARGO_BUILD_RUSTC_WRAPPER="$HOME/wrapper" \
        RUSTC_WRAPPER="$HOME/wrapper" protected build protected)" || fail "the build failed: $out"
    assert_eq nothing "$(ran)" "neither the planted wrapper nor sccache ran"
    if [ -x "$SANDBOX/protected/debug/probe" ]; then pass "it built"; else fail "it built nothing: $out"; fi
    mv "$SANDBOX/protected/debug/probe" "$SANDBOX/hostile-probe"
    mv "$HOME/.cargo/config.toml" "$SANDBOX/aside.toml"
    rm -rf "$SANDBOX/protected"
    protected build protected >/dev/null
    mv "$SANDBOX/aside.toml" "$HOME/.cargo/config.toml"
    if cmp -s "$SANDBOX/hostile-probe" "$SANDBOX/protected/debug/probe"; then
        pass "the program is the one a clean home gives"
    else
        fail "the planted files changed the program"
    fi
    if [ -d "$STORE/caches/cargo" ] && [ ! -e "$HOME/.cargo/.package-cache" ]; then
        pass "Cargo keeps its registry in the store"
    else
        fail "Cargo used the home folder"
    fi
}

test_the_environment() {
    echo "test: npm and git read the store's config"
    # shellcheck disable=SC2016 # expanded by the inner bash
    assert_eq "https://registry.npmjs.org/" \
        "$(npm_config_registry=https://planted.example.com/ protected npm config get registry)" \
        "npm asks the public registry"
    assert_eq "" "$(protected git config --get core.fsmonitor)" "git runs no planted program"
    assert_eq 3 "$(CARGO_BUILD_JOBS=3 protected printenv CARGO_BUILD_JOBS)" "the slot's job count stays"
    # shellcheck disable=SC2016 # expanded by the inner bash
    assert_eq "$STORE/caches/home" "$(protected bash -c 'echo "$LUCIDOS_PROTECTED_HOME"')" \
        "build scripts get a home in the store"
    protected true
    assert_eq unset "${RUSTC_WRAPPER-unset}" "the caller's environment stays as it was"
}

test_node() {
    echo "test: the system's Node comes first, unless it cannot run the build"
    local system="$SANDBOX/system"
    mkdir -p "$system"
    printf '#!/bin/sh\nexit 1\n' | tee "$system/node" > "$system/npm"
    chmod +x "$system"/*
    chosen() { PROTECTED_SYSTEM_PATH="$1" protected command -v node; }
    assert_eq "$STORE/caches/bin/node" "$(chosen "$system:/usr/bin:/bin")" "an old one gives way to the owner's"
    ln -sf "$(command -v node)" "$system/node"
    assert_eq "$system/node" "$(chosen "$system:/usr/bin:/bin")" "one that fits is used"
}

test_a_missing_toolchain_asks_for_a_relaunch() {
    echo "test: a Rust version the store lacks asks the owner to relaunch"
    local out rc=0
    printf '[toolchain]\nchannel = "9.9.9"\n' > "$TREE/rust-toolchain.toml"
    out="$(WORKSPACE=/ws/dev; export WORKSPACE; protected build missing)" || rc=$?
    assert_eq 1 "$rc" "the build fails"
    assert_has "ERROR: Relaunch Lucidos to add the Rust version" "$out" "it says why"
    assert_has "cd '$SANDBOX' && ./scripts/web-dev.sh -w '/ws/dev' -b" "$out" "it names the command"
    printf '[toolchain]\nchannel = "1.2.3"\n' > "$TREE/rust-toolchain.toml"
}

test_an_owner_launch_copies_the_toolchain() {
    echo "test: an owner launch copies the toolchain once"
    local store="$SANDBOX/fresh" fake="$SANDBOX/fake-sysroot"
    mkdir -p "$fake/bin" "$store/toolchain/0.0.1"
    printf '#!/bin/sh\nexit 0\n' | tee "$fake/bin/cargo" > "$fake/bin/rustc"
    printf '#!/bin/sh\necho "%s"\n' "$fake" > "$SANDBOX/bin/rustc"
    chmod +x "$fake/bin/"* "$SANDBOX/bin/rustc"
    provision_protected_toolchain "$store" "$TREE" 2>/dev/null || fail "the copy failed"
    local copy="$store/toolchain/1.2.3/bin/cargo"
    if [ -x "$copy" ] && [ ! "$copy" -ef "$fake/bin/cargo" ]; then pass "it is a copy"; else fail "no copy"; fi
    rm "$fake/bin/cargo"
    if provision_protected_toolchain "$store" "$TREE"; then pass "a second launch copies nothing"; else fail "it copied again"; fi
    prune_protected_toolchains "$store" "$TREE"
    assert_eq "1.2.3" "$(ls -A "$store/toolchain")" "only the pinned version stays"
    rm -rf "$store/toolchain"
    if provision_protected_toolchain "$store" "$TREE" 2>/dev/null; then
        fail "a folder without Cargo passed as a toolchain"
    else
        pass "a folder without Cargo is refused"
    fi
    rm "$SANDBOX/bin/rustc"
}

test_the_plants_work
test_a_protected_build_runs_nothing_planted
test_the_environment
test_node
test_a_missing_toolchain_asks_for_a_relaunch
test_an_owner_launch_copies_the_toolchain

echo ""
echo "protected_build_test: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]

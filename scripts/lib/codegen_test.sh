#!/usr/bin/env bash
# Tests for scripts/lib/codegen.sh: the codegen fingerprint, the cache, the
# copy that writes only changed bytes, and the dep-info check.
#
# Hermetic: render/cache fixtures use scratch repos; build inputs read this
# checkout. Stubs replace the writers and SDK build, so no Cargo or npm runs.
#
# Run: bash scripts/lib/codegen_test.sh
set -u

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/lib/codegen.sh
source "$SCRIPT_DIR/codegen.sh"

PASS=0
FAIL=0
pass() { echo "  ok:   $*"; PASS=$((PASS + 1)); }
fail() { echo "  FAIL: $*"; FAIL=$((FAIL + 1)); }
expect_eq() { # <name> <expected> <actual>
    if [ "$2" = "$3" ]; then pass "$1"; else fail "$1: expected [$2], got [$3]"; fi
}
expect_ne() { # <name> <unexpected> <actual>
    if [ "$2" != "$3" ]; then pass "$1"; else fail "$1: both are [$3]"; fi
}

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

echo "engine build inputs"
ENGINE_ROOT="$SCRIPT_DIR/../../crates/lucidos-engine"
WATCH_PATHS=$(sed -n 's/.*println!("cargo:rerun-if-changed=\([^"{}]*\)").*/\1/p' "$ENGINE_ROOT/build.rs")
expect_ne "the build script declares its source inputs" "" "$WATCH_PATHS"
while IFS= read -r watched; do
    if [ -e "$ENGINE_ROOT/$watched" ] && [ -n "$(git -C "$ENGINE_ROOT" ls-files -- "$watched")" ]; then
        pass "declared build input is present and tracked: $watched"
    else
        fail "declared build input is missing or untracked: $watched"
    fi
done <<< "$WATCH_PATHS"

# The SDK step needs node. Record that it ran instead.
# CLI composition is tested separately; cache fixtures never invoke cargo.
codegen_cli_surface() { :; }
codegen_build_sdk() { echo sdk >> "$TMP/sdk-log"; }

WIRE=crates/lucidos-app/src/generated/thread-event-wire.ts
ENGINE_OUT=crates/lucidos-app/src/generated/thread-lifecycle.ts

new_repo() { # <dir>
    git init -q -b main "$1"
    mkdir -p "$1/crates/lucidos-engine/src" "$1/crates/lucidos-events/src/engine/thread_events" "$1/crates/lucidos-app/src" "$1/scripts"
    echo 'pub const A: u32 = 1;' > "$1/crates/lucidos-engine/src/lib.rs"
    echo 'pub struct EventA;' > "$1/crates/lucidos-events/src/engine/thread_events/event.rs"
    echo '# lock' > "$1/Cargo.lock"
    echo 'export {};' > "$1/crates/lucidos-app/src/main.ts"
    mkdir -p "$1/system-knowhow" "$1/scripts/lib"
    cp "$SCRIPT_DIR/codegen_blocks.py" "$1/scripts/lib/codegen_blocks.py"
    printf 'Handwritten\n<!-- generated:begin Sample -->\nstale\n<!-- generated:end -->\n' > "$1/system-knowhow/sample.md"
    git -C "$1" add -A
    git -C "$1" -c user.email=t@example.com -c user.name=t commit -q -m base
}

# Stand-ins for lucidos-codegen and sibling lucidos-wire-codegen.
new_stub_bin() { # <repo> <dep>...
    local repo=$1 bin=$TMP/stub-codegen wire_bin=$TMP/lucidos-wire-codegen
    shift
    cat > "$bin" <<'STUB'
#!/bin/bash
while [ $# -gt 0 ]; do
    case $1 in --out) out=$2; shift 2 ;; --repo-root) root=$2; shift 2 ;; *) exit 2 ;; esac
done
mkdir -p "$out/crates/lucidos-app/src/generated"
cp "$root/crates/lucidos-engine/src/lib.rs" "$out/crates/lucidos-app/src/generated/thread-lifecycle.ts"
if [ -n "${SURFACE_FIXTURE:-}" ]; then
    mkdir -p "$out/docs/generated"
    cp "$SURFACE_FIXTURE" "$out/docs/generated/agent-surface.json"
fi
mkdir -p "$out/.codegen"
echo '{"schema_version":1,"documents":{"system-knowhow/sample.md":{"Sample":"\n`fresh`\n"}}}' > "$out/.codegen/knowhow-blocks.json"
STUB
    chmod +x "$bin"
    {
        printf '%s:' "$repo/target/debug/lucidos-codegen"
        printf ' %s' "$@"
        echo
    } > "$bin.d"
    cat > "$wire_bin" <<'WSTUB'
#!/bin/bash
while [ $# -gt 0 ]; do
    case $1 in --out) out=$2; shift 2 ;; --repo-root) root=$2; shift 2 ;; *) exit 2 ;; esac
done
mkdir -p "$out/crates/lucidos-app/src/generated"
cp "$root/crates/lucidos-events/src/engine/thread_events/event.rs" "$out/crates/lucidos-app/src/generated/thread-event-wire.ts"
WSTUB
    chmod +x "$wire_bin"
    {
        printf '%s:' "$repo/target/debug/lucidos-wire-codegen"
        printf ' %s' "$repo/Cargo.lock"
        echo
    } > "$wire_bin.d"
    echo "$bin"
}

echo "fingerprint"
R="$TMP/repo"
new_repo "$R"
expect_eq "a clean tree has its commit's fingerprint" \
    "$(codegen_fingerprint "$R" HEAD)" "$(codegen_fingerprint "$R")"
clean=$(codegen_fingerprint "$R")
echo 'changed' > "$R/crates/lucidos-app/src/main.ts"
expect_eq "a change outside the inputs keeps it" "$clean" "$(codegen_fingerprint "$R")"
echo 'pub const A: u32 = 2;' > "$R/crates/lucidos-engine/src/lib.rs"
edited=$(codegen_fingerprint "$R")
expect_ne "an edited input changes it" "$clean" "$edited"
git -C "$R" add -A
expect_eq "staging an edit keeps it" "$edited" "$(codegen_fingerprint "$R")"
echo 'pub const A: u32 = 1;' > "$R/crates/lucidos-engine/src/lib.rs"
expect_eq "undoing the edit in the working tree restores it" "$clean" "$(codegen_fingerprint "$R")"
git -C "$R" reset -q --hard
echo 'pub fn b() {}' > "$R/crates/lucidos-engine/src/new.rs"
expect_ne "an untracked input changes it" "$clean" "$(codegen_fingerprint "$R")"
rm "$R/crates/lucidos-engine/src/new.rs"
rm "$R/Cargo.lock"
expect_ne "a deleted input changes it" "$clean" "$(codegen_fingerprint "$R")"
git -C "$R" checkout -q -- Cargo.lock
expect_eq "the tree is back to its commit" "$clean" "$(codegen_fingerprint "$R")"

echo "local dependency fingerprints"
for crate in lucidos-core lucidos-cli lucidos-installs lucidos-update-channel lucidos-diagnostic-log lucidos-diagnostic-log-macros; do
    mkdir -p "$R/crates/$crate/src"
    echo 'pub fn flag() {}' > "$R/crates/$crate/src/lib.rs"
    expect_ne "$crate changes the fingerprint" "$clean" "$(codegen_fingerprint "$R")"
    rm "$R/crates/$crate/src/lib.rs"
done
mkdir -p "$R/crates/lucidos-store/migrations"
echo 'SELECT 1;' > "$R/crates/lucidos-store/migrations/fixture.sql"
expect_eq "an embedded migration keeps the fingerprint" "$clean" "$(codegen_fingerprint "$R")"
rm "$R/crates/lucidos-store/migrations/fixture.sql"
mkdir -p "$R/packages/lucidos-sdk/src"
echo 'export const lucidos = { added };' > "$R/packages/lucidos-sdk/src/index.ts"
expect_ne "SDK exports change the fingerprint" "$clean" "$(codegen_fingerprint "$R")"
rm "$R/packages/lucidos-sdk/src/index.ts"
echo "render, cache and copy"
BIN=$(new_stub_bin "$R" "$R/crates/lucidos-engine/src/lib.rs" "$R/Cargo.lock")
: > "$TMP/sdk-log"
clean_engine=$(codegen_step_fingerprint "$R" engine)
clean_wire=$(codegen_step_fingerprint "$R" wire)
expect_eq "a miss renders and succeeds" "0" "$(codegen_main "$R" --bin "$BIN" 2>/dev/null; echo $?)"
expect_eq "the rendering reached the tree" "pub const A: u32 = 1;" "$(cat "$R/$ENGINE_OUT")"
expect_eq "the wire rendering reached the tree" "pub struct EventA;" "$(cat "$R/$WIRE")"
expect_eq "the SDK built after it" "sdk" "$(cat "$TMP/sdk-log")"
cached=$(codegen_step_cached "$R" engine "$clean_engine")
expect_eq "the rendering is cached under the fingerprint" "pub const A: u32 = 1;" "$(cat "$cached/$ENGINE_OUT" 2>/dev/null)"
cached_wire=$(codegen_step_cached "$R" wire "$clean_wire")
expect_eq "the wire rendering is cached under its fingerprint" "pub struct EventA;" "$(cat "$cached_wire/$WIRE" 2>/dev/null)"
expect_eq "--cache-dir --step wire returns the wire cache dir" "$cached_wire" "$(codegen_main "$R" --cache-dir --step wire)"
expect_eq "--cache-dir --step engine returns the engine cache dir" "$cached" "$(codegen_main "$R" --cache-dir --step engine)"
expect_eq "--cache-dir without --step returns the engine cache dir when both are cached" "$cached" "$(codegen_main "$R" --cache-dir)"
touch -t 202001010000 "$R/$ENGINE_OUT"
before=$(ls -l -T "$R/$ENGINE_OUT" 2>/dev/null || stat -c %y "$R/$ENGINE_OUT")
codegen_main "$R" --cached-only 2>/dev/null
after=$(ls -l -T "$R/$ENGINE_OUT" 2>/dev/null || stat -c %y "$R/$ENGINE_OUT")
expect_eq "a hit leaves an unchanged file's mtime alone" "$before" "$after"
echo 'stale' > "$R/$ENGINE_OUT"
codegen_main "$R" --cached-only 2>/dev/null
expect_eq "a hit rewrites a changed file" "pub const A: u32 = 1;" "$(cat "$R/$ENGINE_OUT")"
sed -i.bak 's/Handwritten/Edited prose/' "$R/system-knowhow/sample.md"
rm "$R/system-knowhow/sample.md.bak"
prose=$(cat "$R/system-knowhow/sample.md")
codegen_main "$R" --cached-only 2>/dev/null
expect_eq "a cache hit preserves handwritten prose" "$prose" "$(cat "$R/system-knowhow/sample.md")"
expect_eq "fragments never sync as ordinary outputs" "no" "$([ -e "$R/$CODEGEN_BLOCKS" ] && echo yes || echo no)"
echo 'Missing markers' > "$R/system-knowhow/sample.md"
expect_eq "a cache hit fails on missing markers" "1" "$(codegen_main "$R" --cached-only 2>/dev/null; echo $?)"
expect_eq "a failed splice preserves the document" "Missing markers" "$(cat "$R/system-knowhow/sample.md")"
printf '%s\n' "$prose" > "$R/system-knowhow/sample.md"

echo "cached-only on a miss"
echo 'pub const A: u32 = 3;' > "$R/crates/lucidos-engine/src/lib.rs"
expect_eq "a miss with outputs present keeps them and succeeds" "0" \
    "$(codegen_main "$R" --cached-only 2>/dev/null; echo $?)"
expect_eq "the kept output is untouched" "pub const A: u32 = 1;" "$(cat "$R/$ENGINE_OUT")"
rm "$R/$ENGINE_OUT"
expect_eq "a miss with no outputs fails" "1" "$(codegen_main "$R" --cached-only 2>/dev/null; echo $?)"
git -C "$R" reset -q --hard

echo "fill-cache"
echo 'kept' > "$R/$ENGINE_OUT"
echo 'pub const A: u32 = 7;' > "$R/crates/lucidos-engine/src/lib.rs"
sleep 1
touch "$BIN"
: > "$TMP/sdk-log"
expect_eq "a miss renders and succeeds" "0" "$(codegen_main "$R" --fill-cache --bin "$BIN" 2>/dev/null; echo $?)"
expect_eq "the rendering is cached" "pub const A: u32 = 7;" \
    "$(cat "$(codegen_step_cached "$R" engine "$(codegen_step_fingerprint "$R" engine)")/$ENGINE_OUT" 2>/dev/null)"
expect_eq "the checkout keeps its outputs" "kept" "$(cat "$R/$ENGINE_OUT")"
expect_eq "no SDK builds" "" "$(cat "$TMP/sdk-log")"
expect_eq "a hit succeeds" "0" "$(codegen_main "$R" --fill-cache --bin "$BIN" 2>/dev/null; echo $?)"
expect_eq "and still writes nothing" "kept" "$(cat "$R/$ENGINE_OUT")"
expect_eq "it needs a binary" "2" "$(codegen_main "$R" --fill-cache 2>/dev/null; echo $?)"
expect_eq "it never mixes with cached-only" "2" \
    "$(codegen_main "$R" --fill-cache --cached-only --bin "$BIN" 2>/dev/null; echo $?)"
git -C "$R" reset -q --hard
rm -f "$R/$ENGINE_OUT" "$R/$WIRE"

echo "dep-info check"
printf '%s: %s %s %s %s\n' "$R/target/debug/x" \
    "$R/crates/lucidos-core" \
    "$R/crates/lucidos-store/migrations" \
    "$R/crates/lucidos-store/migrations/fixture.sql" \
    "$R/crates/lucidos-core/src/lib.rs" > "$TMP/core.d"
expect_eq "core source and embedded migrations are covered" "" \
    "$(codegen_undeclared_inputs "$R" "$TMP/core.d")"
printf '%s: %s\n' "$R/target/debug/x" "$R/eval/command-guard/cases.toml" > "$TMP/command-corpus.d"
expect_eq "test-only command corpus is compile-only" "" \
    "$(codegen_undeclared_inputs "$R" "$TMP/command-corpus.d")"
printf '%s: %s %s\n' "$R/target/debug/x" \
    "$R/crates/crate-tiers.tsv" "$R/crates/engine_crate_paths.rs" > "$TMP/engine-inventory.d"
expect_eq "engine crate inventory is compile-only" "" \
    "$(codegen_undeclared_inputs "$R" "$TMP/engine-inventory.d")"
printf '%s: %s\n' "$R/target/debug/x" "$R/crates/lucidos-app/VERSION" > "$TMP/frontend-version.d"
expect_eq "embedded frontend version is compile-only" "" \
    "$(codegen_undeclared_inputs "$R" "$TMP/frontend-version.d")"
printf '%s: %s\n' "$R/target/debug/x" '.claude/skills/lucidos-cli/SKILL.md' > "$TMP/skill.d"
expect_eq "an embedded skill through the Claude adapter is compile-only" "" \
    "$(codegen_undeclared_inputs "$R" "$TMP/skill.d")"
expect_eq "declared inputs pass" "" \
    "$(codegen_undeclared_inputs "$R" "$BIN.d")"
printf '%s: %s %s %s %s\n' "$R/target/debug/x" \
    "$R/crates/lucidos-engine/src/../../lucidos-app/src/styles/global/surface.css" \
    "$R/target/debug/build/out/gen.rs" \
    "$HOME/.cargo/registry/src/serde/lib.rs" \
    "$R/crates/lucidos-engine/src/api/../../../lucidos-app/src/main.ts" > "$TMP/mixed.d"
expect_eq "only an undeclared repo file is reported, its path normalised" \
    "crates/lucidos-app/src/main.ts" "$(codegen_undeclared_inputs "$R" "$TMP/mixed.d")"
BAD=$(new_stub_bin "$R" "$R/crates/lucidos-app/src/main.ts")
echo 'pub const A: u32 = 4;' > "$R/crates/lucidos-engine/src/lib.rs"
expect_eq "a render that compiled an undeclared input fails" "1" \
    "$(codegen_main "$R" --bin "$BAD" 2>/dev/null; echo $?)"
expect_eq "and caches nothing" "" "$(codegen_cached "$R" "$(codegen_fingerprint "$R")")"
git -C "$R" reset -q --hard

printf '%s: %s %s %s\n' "$R/target/debug/x" "$R/.git/HEAD" "$R/crates/lucidos-engine/../../.git/packed-refs" \
    "crates/lucidos-app/src/main.ts" > "$TMP/rustc.d"
expect_eq "git-dir paths are skipped and a relative path is read from the root" \
    "crates/lucidos-app/src/main.ts" "$(codegen_undeclared_inputs "$R" "$TMP/rustc.d")"
touch "$TMP/test-bin"
expect_eq "freshness-only ignores coverage" "0" \
    "$(codegen_check_inputs "$R" "$TMP/rustc.d" "$TMP/test-bin" --freshness-only 2>/dev/null; echo $?)"
mkdir -p "$R/crates/lucidos-engine/assets"
printf '%s: %s\n' "$TMP/test-bin" "$R/crates/lucidos-engine/assets" > "$TMP/directory.d"
touch "$TMP/test-bin"
expect_eq "a declared source directory is a valid dependency" "0" \
    "$(codegen_check_inputs "$R" "$TMP/directory.d" "$TMP/test-bin" 2>/dev/null; echo $?)"
touch -t 200001010000 "$TMP/test-bin"
expect_eq "a newer source directory fails freshness" "1" \
    "$(codegen_check_inputs "$R" "$TMP/directory.d" "$TMP/test-bin" 2>/dev/null; echo $?)"
rmdir "$R/crates/lucidos-engine/assets"
touch "$TMP/test-bin"
expect_eq "a missing source directory fails closed" "1" \
    "$(codegen_check_inputs "$R" "$TMP/directory.d" "$TMP/test-bin" 2>/dev/null; echo $?)"
echo "dependency artifacts"
mkdir -p "$R/target/debug/deps"
echo 'binary' > "$R/target/debug/deps/liblucidos_cli-abc.rlib"
printf '%s: %s\n' "$R/target/debug/deps/liblucidos_cli-abc.rlib" "$R/crates/lucidos-engine/src/lib.rs" > "$R/target/debug/deps/lucidos_cli-abc.d"
python3 - "$R" > "$TMP/artifacts.json" <<'PY'
import json, sys
root = sys.argv[1]
print(json.dumps({'reason': 'compiler-artifact', 'package_id': 'path+file://' + root + '/crates/lucidos-cli#0.1',
                  'filenames': [root + '/target/debug/deps/liblucidos_cli-abc.rlib']}))
PY
expect_eq "a dependency's dep-info is checked" "$R/target/debug/deps/lucidos_cli-abc.d" \
    "$(codegen_artifacts "$R" "$TMP/artifacts.json" | cut -f1)"
rm "$R/target/debug/deps/lucidos_cli-abc.d"
expect_eq "missing dependency dep-info fails" "1" "$(codegen_artifacts "$R" "$TMP/artifacts.json" 2>/dev/null; echo $?)"
: > "$TMP/empty.d"
expect_eq "empty dep-info fails" "1" "$(codegen_check_inputs "$R" "$TMP/empty.d" "$BIN" 2>/dev/null; echo $?)"
printf '# env-dep:EXAMPLE=value\n%s: %s\n' "$R/target/debug/x" "$R/Cargo.lock" > "$TMP/comments.d"
expect_eq "rustc metadata comments are not paths" "Cargo.lock" "$(codegen_repo_inputs "$R" "$TMP/comments.d")"

echo "a rendering already cached"
BIN=$(new_stub_bin "$R" "$R/crates/lucidos-engine/src/lib.rs")
echo 'pub const A: u32 = 6;' > "$R/crates/lucidos-engine/src/lib.rs"
fp=$(codegen_step_fingerprint "$R" engine)
mkdir -p "$(codegen_step_cache_root "$R" engine)/$fp/crates/lucidos-app/src/generated"
echo 'theirs' > "$(codegen_step_cache_root "$R" engine)/$fp/$ENGINE_OUT"
codegen_render "$R" "$fp" "$BIN" 2>/dev/null
expect_eq "a lost race leaves no rendering nested inside the winner" "" \
    "$(find "$(codegen_step_cache_root "$R" engine)/$fp" -name '.rendering.*')"
expect_eq "the rendering already there stays" "theirs" "$(cat "$(codegen_step_cache_root "$R" engine)/$fp/$ENGINE_OUT")"
git -C "$R" reset -q --hard

echo "stale bin"
BIN=$(new_stub_bin "$R" "$R/crates/lucidos-engine/src/lib.rs")
touch -t 202001010000 "$BIN"
echo 'pub const A: u32 = 5;' > "$R/crates/lucidos-engine/src/lib.rs"
expect_eq "a bin older than an input it compiled is refused" "1" \
    "$(codegen_main "$R" --bin "$BIN" 2>/dev/null; echo $?)"
expect_eq "a reused bin is not refused for its age" "0" \
    "$(codegen_main "$R" --reused-bin "$BIN" 2>/dev/null; echo $?)"
git -C "$R" reset -q --hard

echo "surface composition"
mkdir -p "$TMP/surface/docs/generated"
echo '{"tools":{"offered":["current"],"retired":["old"]}}' > "$TMP/surface/docs/generated/agent-surface.json"
echo '{"name":"lucidos","commands":[{"name":"sample"}]}' > "$TMP/cli-fixture.json"
(
    source "$SCRIPT_DIR/codegen.sh"
    codegen_writer() { cp "$TMP/cli-fixture.json" "$2/cli-surface.json"; }
    codegen_cli_surface "$R" "$TMP/surface"
)
expect_eq "the CLI tree is combined" "lucidos" \
    "$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["cli"]["name"])' "$TMP/surface/docs/generated/agent-surface.json")"
expect_eq "retired names carry their classification on the same line" '    "retired": ["old"]' \
    "$(sed -n '/"retired"/p' "$TMP/surface/docs/generated/agent-surface.json")"
if [ -f "$TMP/surface/cli-surface.json" ]; then
    fail "the intermediate CLI file was synced"
else
    pass "the intermediate CLI file is not synced"
fi

# Exercise the full render path so the built CLI must be found beside --bin.
render_with_cli() { # <expected writer> [reused flag]
    local render_dir="$TMP/cli-render"
    rm -rf "$render_dir" "$TMP/cli-writer"
    (
        source "$SCRIPT_DIR/codegen.sh"
        codegen_writer() {
            echo cargo >> "$TMP/cli-writer"
            cp "$TMP/cli-fixture.json" "$2/cli-surface.json"
        }
        export SURFACE_FIXTURE="$TMP/engine-fixture.json"
        codegen_render_to "$R" "$render_dir" "$BIN" "${2:-}"
    )
    expect_eq "render with $1 succeeds" 0 "$?"
    expect_eq "render selects the $1 writer" "$1" "$(cat "$TMP/cli-writer" 2>/dev/null)"
    if cmp -s "$TMP/surface/docs/generated/agent-surface.json" "$render_dir/docs/generated/agent-surface.json"; then
        pass "render writes the same composed surface"
    else
        fail "the composed surfaces differ"
    fi
}
test_cli_surface_compiles_without_a_built_cli() {
    render_with_cli cargo
}
test_cli_surface_renders_with_the_built_cli() {
    local cli="$TMP/lucidos"
    cat > "$cli" <<'CLI'
#!/bin/bash
[ "$1" = cli-surface ] && [ "$2" = --out ] || exit 2
d=$(dirname "$0")
echo binary >> "$d/cli-writer"
cp "$d/cli-fixture.json" "$3/cli-surface.json"
CLI
    chmod +x "$cli"
    printf '%s: %s\n' "$R/target/debug/lucidos" "$R/Cargo.lock" > "$cli.d"
    render_with_cli binary
    render_with_cli binary 1
}
test_a_stale_built_cli_falls_back_to_the_compile() {
    touch -t 202001010000 "$TMP/lucidos"
    render_with_cli cargo
}

echo '{"tools":{"offered":["current"],"retired":["old"]}}' > "$TMP/engine-fixture.json"
BIN=$(new_stub_bin "$R" "$R/crates/lucidos-engine/src/lib.rs")
test_cli_surface_compiles_without_a_built_cli
test_cli_surface_renders_with_the_built_cli
test_a_stale_built_cli_falls_back_to_the_compile

echo "renderer crate coverage"
# A workspace with the renderer, one covered crate, one new crate, a crates.io
# dependency and a dev-only crate no renderer reaches.
cat > "$TMP/metadata.json" <<'META'
{"workspace_root": "/w", "packages": [
  {"id": "boot", "name": "lucidos-engine-boot", "source": null, "manifest_path": "/w/crates/lucidos-engine-boot/Cargo.toml"},
  {"id": "home", "name": "lucidos-home", "source": null, "manifest_path": "/w/crates/lucidos-home/Cargo.toml"},
  {"id": "fresh", "name": "lucidos-fresh", "source": null, "manifest_path": "/w/crates/lucidos-fresh/Cargo.toml"},
  {"id": "vendored", "name": "ort-sys", "source": null, "manifest_path": "/w/crates/vendor/ort-sys/Cargo.toml"},
  {"id": "serde", "name": "serde", "source": "registry+https://example.com", "manifest_path": "/c/serde/Cargo.toml"},
  {"id": "gateway", "name": "lucidos-gateway", "source": null, "manifest_path": "/w/crates/lucidos-gateway/Cargo.toml"}
], "resolve": {"nodes": [
  {"id": "boot", "deps": [{"pkg": "home"}, {"pkg": "fresh"}, {"pkg": "vendored"}, {"pkg": "serde"}]},
  {"id": "home", "deps": []}, {"id": "fresh", "deps": []}, {"id": "vendored", "deps": []},
  {"id": "serde", "deps": []}, {"id": "gateway", "deps": [{"pkg": "fresh"}]}
]}}
META
expect_eq "a crate outside the fingerprint is reported" "crates/lucidos-fresh" \
    "$(codegen_uncovered_crates_in < "$TMP/metadata.json")"
# shellcheck disable=SC2031 # the subshells above re-source codegen.sh; the top-level source defines it here
expect_eq "a covered crate, a vendored one and a registry one are not" "" \
    "$(CODEGEN_INPUT_ROOTS+=(crates/lucidos-fresh); codegen_uncovered_crates_in < "$TMP/metadata.json")"
# shellcheck disable=SC2031 # subshell intentionally scopes the temporary entry
expect_eq "a compile-only crate is also covered" "" \
    "$(CODEGEN_COMPILE_ONLY+=(crates/lucidos-fresh); codegen_uncovered_crates_in < "$TMP/metadata.json")"
UNCOVERED=$(codegen_uncovered_crates "$SCRIPT_DIR/../..")
expect_eq "cargo metadata reads the real checkout" 0 "$?"
expect_eq "every crate the renderers depend on is in CODEGEN_INPUT_ROOTS" "" "$UNCOVERED"

echo "real-roots wire vs engine step isolation"
REAL_SCRATCH="$TMP/real-roots"
mkdir -p "$REAL_SCRATCH/crates/lucidos-wire/src" "$REAL_SCRATCH/crates/lucidos-engine-boot/src"
git -C "$REAL_SCRATCH" init -q
git -C "$REAL_SCRATCH" config user.email test@example.com
git -C "$REAL_SCRATCH" config user.name Test
echo "pub struct Wire;" > "$REAL_SCRATCH/crates/lucidos-wire/src/lib.rs"
echo "pub struct Engine;" > "$REAL_SCRATCH/crates/lucidos-engine-boot/src/lib.rs"
git -C "$REAL_SCRATCH" add -A
git -C "$REAL_SCRATCH" commit -qm init
REAL_WIRE_BEFORE=$(codegen_step_fingerprint "$REAL_SCRATCH" wire)
REAL_ENGINE_BEFORE=$(codegen_step_fingerprint "$REAL_SCRATCH" engine)
echo "pub struct WireV2;" > "$REAL_SCRATCH/crates/lucidos-wire/src/lib.rs"
REAL_WIRE_AFTER=$(codegen_step_fingerprint "$REAL_SCRATCH" wire)
REAL_ENGINE_AFTER=$(codegen_step_fingerprint "$REAL_SCRATCH" engine)
expect_ne "editing crates/lucidos-wire invalidates the wire step" "$REAL_WIRE_BEFORE" "$REAL_WIRE_AFTER"
expect_eq "editing crates/lucidos-wire keeps the engine step a cache hit" "$REAL_ENGINE_BEFORE" "$REAL_ENGINE_AFTER"

echo "renderer crate coverage on a cold cargo cache"
# The stub refuses the offline read until a fetch fills the cache.
cargo() {
    case "$1" in
        metadata)
            [ -e "$TMP/cargo-cache" ] || { echo "error: failed to download" >&2; return 101; }
            cat "$TMP/metadata.json" ;;
        fetch) echo fetch >> "$TMP/cargo-fetches"; touch "$TMP/cargo-cache" ;;
    esac
}
expect_eq "a cache miss fetches the lockfile and reads it" "crates/lucidos-fresh" \
    "$(codegen_uncovered_crates "$TMP" 2> /dev/null)"
expect_eq "a warm cache reads without fetching" "crates/lucidos-fresh" \
    "$(codegen_uncovered_crates "$TMP")"
expect_eq "the lockfile is fetched once" "fetch" "$(cat "$TMP/cargo-fetches")"
unset -f cargo

echo "prune"
CACHE=$(codegen_step_cache_root "$R" engine)
rm -rf "$CACHE"
mkdir -p "$CACHE"
for i in $(seq 1 40); do mkdir -p "$CACHE/fp$i"; done
touch -t 202001010000 "$CACHE/fp1"
codegen_step_cached "$R" engine fp1 > /dev/null
CODEGEN_CACHE_KEEP=5 codegen_prune "$CACHE"
expect_eq "the cache keeps the newest renderings" "5" "$(find "$CACHE" -mindepth 1 -maxdepth 1 | wc -l | tr -d ' ')"
expect_eq "a cache hit counts as recent" "yes" "$([ -d "$CACHE/fp1" ] && echo yes)"

echo ""
echo "codegen_test: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]

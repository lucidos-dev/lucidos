#!/usr/bin/env bash
# Hermetic evidence/wipe fixtures. No hosts, user caches or real builds touched.
set -Eeuo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
mkdir -p "$WORK/scripts" "$WORK/bin" "$WORK/home" "$WORK/cache"
cp "$ROOT/scripts/block-ort-upstream.sh" "$WORK/scripts/"
ln -s "$ROOT/scripts/lib" "$WORK/scripts/lib"
cat > "$WORK/bin/id" <<'STUB'
#!/bin/sh
echo 0
STUB
cat > "$WORK/bin/tee" <<'STUB'
#!/bin/sh
cat > "$HOME/hosts.fixture"
STUB
cat > "$WORK/bin/uname" <<'STUB'
#!/bin/sh
echo "${TEST_OS:-Linux}"
STUB
chmod +x "$WORK/bin/"*
export HOME="$WORK/home" XDG_CACHE_HOME="$WORK/cache" PATH="$WORK/bin:$PATH"
unset CARGO_TARGET_DIR TEST_OS
export LUCIDOS_PRIVATE_DIR="$WORK/private root"
# shellcheck source=scripts/lib/source_store.sh
source "$ROOT/scripts/lib/source_store.sh"
store="$(source_store_dir "$WORK")"
other="$(source_store_dir "$WORK/home")/tree/target/debug/build/ort-sys-other/output"
mkdir -p "$(dirname "$other")"
script="$WORK/scripts/block-ort-upstream.sh"
expect_fail() { if bash "$script" --assert > "$WORK/log" 2>&1; then echo 'unexpected evidence pass' >&2; return 1; fi; }
mirror='fetched ONNX Runtime from the Lucidos mirror: https://example.test/archive'
upstream='fetched ONNX Runtime from upstream: https://example.test/archive'
echo "$upstream" > "$other"
expect_fail
for profile in "$store/tree/target/local-release" "$WORK/target/debug" \
    "$WORK/target/launch-tree/target/local-release" "$WORK/target/aarch64-unknown-linux-gnu/release"; do
    output="$profile/build/ort-sys-abc/output"
    mkdir -p "$(dirname "$output")" "$profile/.fingerprint/ort-sys-abc" "$XDG_CACHE_HOME/dfbin"
    echo "cached without a fetch" > "$output"
    expect_fail
    echo "$mirror" > "$output"
    bash "$script" --assert
    printf '%s\n%s\n' "$mirror" "$upstream" > "$output"
    expect_fail
    echo "$mirror" > "$output"
    mkdir -p "$WORK/target/debug/build/ort-sys-other"
    echo "$upstream" > "$WORK/target/debug/build/ort-sys-other/output"
    expect_fail
    cache="$store/caches/home/.cache/ort.pyke.io/dfbin"
    mkdir -p "$cache"
    bash "$script" --wipe
    [[ -f "$other" && ! -d "$cache" ]]
    [[ ! -e "$output" && ! -d "$profile/.fingerprint/ort-sys-abc" && ! -d "$XDG_CACHE_HOME/dfbin" ]]
    expect_fail
done
for target in "$WORK/custom-target" relative-target; do
    export CARGO_TARGET_DIR="$target"
    [[ "$target" == /* ]] || target="$WORK/$target"
    mkdir -p "$target/debug/build/ort-sys-abc" "$target/debug/.fingerprint/ort-sys-abc"
    echo "$mirror" > "$target/debug/build/ort-sys-abc/output"
    (cd "$WORK" && bash "$script" --assert && bash "$script" --wipe)
    [[ ! -d "$target/debug/build/ort-sys-abc" && ! -d "$target/debug/.fingerprint/ort-sys-abc" ]]
done
unset CARGO_TARGET_DIR
cache="$store/caches/home/Library/Caches/ort.pyke.io/dfbin"
mkdir -p "$HOME/Library/Caches/ort.pyke.io/dfbin" "$cache"
TEST_OS=Darwin bash "$script" --wipe
[[ ! -d "$cache" && ! -d "$HOME/Library/Caches/ort.pyke.io/dfbin" && -s "$HOME/hosts.fixture" ]]
echo 'PASS: ORT evidence and wipe fixtures'

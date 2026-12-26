#!/bin/bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/lib/stale_dep_groups.sh
source "$SCRIPT_DIR/stale_dep_groups.sh"
# shellcheck source=scripts/lib/flock_test_support.sh
source "$SCRIPT_DIR/flock_test_support.sh"

scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT
build="$scratch/build dir"
profile="$build/wasm32-unknown-unknown/debug"
deps="$profile/deps"
fp="$profile/.fingerprint"
mkdir -p "$deps" "$fp"

write_fp() { # <pkg> <hash> <unit_json> <rustc> <path_id> <profile_id> [mtime_touch_arg]
    local pkg="$1" hash="$2" unit="$3" rustc="$4" path_id="$5" profile_id="$6" mtime="${7:-}"
    local dir="$fp/$pkg-$hash"
    mkdir -p "$dir"
    printf '{"rustc":%s,"features":"[\\"std\\"]","target":100,"profile":%s,"path":%s,"compile_kind":0,"rustflags":[]}\n' \
        "$rustc" "$profile_id" "$path_id" > "$dir/$unit"
    if [ -n "$mtime" ]; then touch -t "$mtime" "$dir/$unit"; fi
}

age_dep() { touch -t "$1" "$deps/$2"; }

# 1. Single old crate stays.
single=1000000000000001
write_fp single "$single" lib-single.json 999 10 1 202001020304
age_dep 202001020304 "libsingle-$single.rlib"

# 2. Two semver versions of bitflags (different path_id), both old: BOTH stay.
bf_v1=2000000000000001
bf_v2=2000000000000002
write_fp bitflags "$bf_v1" lib-bitflags.json 999 21 1 202001020304
write_fp bitflags "$bf_v2" lib-bitflags.json 999 22 1 202001020305
age_dep 202001020304 "libbitflags-$bf_v1.rlib"
age_dep 202001020305 "libbitflags-$bf_v2.rlib"

# 3. Same crate built for clippy (.rmeta, profile 2) and build (.rlib, profile 1), both old: BOTH stay.
clip=2000000000000003
write_fp bitflags "$clip" lib-bitflags.json 999 22 2 202001020303
age_dep 202001020303 "libbitflags-$clip.rmeta"

# 4. Same exact signature with 3 old generations + 1 recent: newest 2 old stay, oldest (3rd+) pruned, recent stays.
gen1=3000000000000001
gen2=3000000000000002
gen3=3000000000000003
gen_recent=3000000000000004
write_fp mixed "$gen1" lib-mixed.json 999 30 1 202001020301
write_fp mixed "$gen2" lib-mixed.json 999 30 1 202001020302
write_fp mixed "$gen3" lib-mixed.json 999 30 1 202001020303
write_fp mixed "$gen_recent" lib-mixed.json 999 30 1
age_dep 202001020301 "libmixed-$gen1.rlib"
age_dep 202001020301 "mixed-$gen1.d"
age_dep 202001020301 "mixed-$gen1.abc.gen1.rcgu.o"
age_dep 202001020302 "libmixed-$gen2.rlib"
age_dep 202001020303 "libmixed-$gen3.rlib"
touch "$deps/libmixed-$gen_recent.rlib"

# 5. Another rustc toolchain override on one crate does NOT wipe the pinned toolchain's
#    only cached groups (>14d old). When a newer toolchain builds replacements (3+ hashes
#    for the same signature), the 3rd+ old hash is pruned.
other_tc_recent=4000000000000001
pinned_only_old=4000000000000002
tc_upgrade_old=4000000000000003
tc_upgrade_mid=4000000000000004
tc_upgrade_new=4000000000000005
write_fp override_only "$other_tc_recent" lib-override_only.json 888 40 1
touch "$deps/liboverride_only-$other_tc_recent.rlib"
write_fp pinned_only "$pinned_only_old" lib-pinned_only.json 999 41 1 202001020304
age_dep 202001020304 "libpinned_only-$pinned_only_old.rlib"
write_fp upgraded "$tc_upgrade_old" lib-upgraded.json 777 42 1 202001020301
write_fp upgraded "$tc_upgrade_mid" lib-upgraded.json 999 42 1 202001020302
write_fp upgraded "$tc_upgrade_new" lib-upgraded.json 999 42 1 202001020303
age_dep 202001020301 "libupgraded-$tc_upgrade_old.rlib"
age_dep 202001020302 "libupgraded-$tc_upgrade_mid.rlib"
age_dep 202001020303 "libupgraded-$tc_upgrade_new.rlib"

# 6. Orphan hash (no .fingerprint dir): old (>14d) is pruned, recent stays.
orphan_old=5000000000000001
orphan_recent=5000000000000002
age_dep 202001020304 "liborphan-$orphan_old.rlib"
touch "$deps/liborphan-$orphan_recent.rlib"

# 7. Corrupt fingerprint JSON fails closed (kept).
corrupt=6000000000000001
mkdir -p "$fp/corrupt-$corrupt"
printf '{broken json\n' > "$fp/corrupt-$corrupt/lib-corrupt.json"
age_dep 202001020304 "libcorrupt-$corrupt.rlib"

# 8. Unmatched file stays.
age_dep 202001020304 "untouched.txt"

# Held .cargo-lock defers pruning and leaves stamp absent.
start_lock_holder "$scratch" "$profile/.cargo-lock" ex
rc=0
prune_stale_deps_build_dir "$build" || rc=$?
release_lock_holder "$HOLDER_PID" "$HOLDER_RELEASE"
[ "$rc" -eq 0 ]
[ -f "$deps/libmixed-$gen1.rlib" ]
[ ! -e "$build/$STALE_DEPS_STAMP_NAME" ]

prune_stale_deps_build_dir "$build"
[ -f "$build/$STALE_DEPS_STAMP_NAME" ]
# Keep the newest 2 hashes per unit signature (gen_recent and gen3 for mixed;
# tc_upgrade_new and tc_upgrade_mid for upgraded), pruning older 3rd+ generations
# and >14d orphans while keeping pinned_only despite the newer override_only rustc.
for name in \
    "libmixed-$gen1.rlib" "mixed-$gen1.d" "mixed-$gen1.abc.gen1.rcgu.o" \
    "libmixed-$gen2.rlib" \
    "libupgraded-$tc_upgrade_old.rlib" \
    "liborphan-$orphan_old.rlib"; do
    [ ! -e "$deps/$name" ] || { echo "FAIL: expected $name to be pruned" >&2; exit 1; }
done
for name in \
    "libsingle-$single.rlib" \
    "libbitflags-$bf_v1.rlib" \
    "libbitflags-$bf_v2.rlib" \
    "libbitflags-$clip.rmeta" \
    "libmixed-$gen3.rlib" \
    "libmixed-$gen_recent.rlib" \
    "liboverride_only-$other_tc_recent.rlib" \
    "libpinned_only-$pinned_only_old.rlib" \
    "libupgraded-$tc_upgrade_mid.rlib" \
    "libupgraded-$tc_upgrade_new.rlib" \
    "liborphan-$orphan_recent.rlib" \
    "libcorrupt-$corrupt.rlib" \
    "untouched.txt"; do
    [ -f "$deps/$name" ] || { echo "FAIL: expected $name to be kept" >&2; exit 1; }
done

# Throttle prevents re-pruning within the window.
age_dep 202001020301 "libmixed-$gen1.rlib"
prune_stale_deps_build_dir "$build"
[ -f "$deps/libmixed-$gen1.rlib" ]

# Missing .fingerprint fails closed (keeps everything).
nofp_build="$scratch/no-fp-build"
mkdir -p "$nofp_build/debug/deps"
touch -t 202001020304 "$nofp_build/debug/deps/libfoo-1111111111111111.rlib"
prune_stale_deps_build_dir "$nofp_build"
[ -f "$nofp_build/debug/deps/libfoo-1111111111111111.rlib" ]

# Launch-tree custom build.build-dir (workspace-relative) is resolved from the
# launch tree's working directory so Cargo loads its .cargo/config.toml.
checkout="$scratch/checkout"
launch_root="$checkout/target/launch-tree"
launch_custom="$launch_root/.cargo-build"
checkout_custom="$checkout/.cargo-build"
mkdir -p "$launch_root" "$launch_custom/debug/deps" "$launch_custom/debug/.fingerprint/eng-aaaa000000000001" \
    "$checkout_custom/debug/deps" "$checkout_custom/debug/.fingerprint/eng-bbbb000000000001"
touch "$checkout/Cargo.toml" "$launch_root/Cargo.toml"
printf '{"rustc":999,"features":"[]","target":1,"profile":1,"path":1,"compile_kind":0,"rustflags":[]}\n' \
    > "$launch_custom/debug/.fingerprint/eng-aaaa000000000001/lib-eng.json"
printf '{"rustc":999,"features":"[]","target":1,"profile":1,"path":1,"compile_kind":0,"rustflags":[]}\n' \
    > "$checkout_custom/debug/.fingerprint/eng-bbbb000000000001/lib-eng.json"
touch -t 202001020304 "$launch_custom/debug/deps/liborphan-9999000000000001.rlib"
touch -t 202001020304 "$checkout_custom/debug/deps/liborphan-9999000000000002.rlib"
# shellcheck disable=SC2329 # stub cargo metadata reading cwd (matching Cargo's .cargo/config.toml lookup)
cargo() {
    printf '{"build_directory":"%s/.cargo-build"}\n' "$(pwd -P)"
}
prune_stale_cargo_builds "$checkout"
unset -f cargo
[ ! -e "$launch_custom/debug/deps/liborphan-9999000000000001.rlib" ] \
    || { echo "FAIL: launch-tree custom build dir was not pruned" >&2; exit 1; }
[ ! -e "$checkout_custom/debug/deps/liborphan-9999000000000002.rlib" ] \
    || { echo "FAIL: checkout custom build dir was not pruned" >&2; exit 1; }

# Fresh checkout with no existing build dirs succeeds under Bash 3.2 `set -u`.
fresh_checkout="$scratch/fresh"
mkdir -p "$fresh_checkout"
# shellcheck disable=SC2329 # stub cargo metadata failure so fallback points at absent target/
cargo() { return 101; }
prune_stale_cargo_builds "$fresh_checkout"
unset -f cargo

printf '%s\n' 'ok: fingerprint-aware group prune, launch-tree build dirs, lock deferral, and throttling passed'

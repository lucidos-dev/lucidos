#!/bin/bash
# Exercise debug object retention through the daily cargo deps prune.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=stale_dep_groups.sh
source "$SCRIPT_DIR/stale_dep_groups.sh"
# shellcheck source=flock_test_support.sh
source "$SCRIPT_DIR/flock_test_support.sh"

scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT
build="$scratch/target"
profile="$build/debug"
deps="$profile/deps"
mkdir -p "$deps/sub"

app="app-1111111111111111"
tie="tie-2222222222222222"
one="one-3333333333333333"
# shellcheck disable=SC2329 # called by list_stale_debug_objects
nm() {
    local artifact="${!#}" generation
    case "$artifact" in
        "$app") generation=gen2 ;;
        "$tie") generation=gen1 ;;
        *) return 1 ;;
    esac
    printf '0000000000000000 - 00 0001   OSO %s/%s.0aaa.%s.rcgu.o\n' "$deps" "$artifact" "$generation"
}

object() { printf '%s/%s.0aaa.%s.rcgu.o\n' "$deps" "$1" "$2"; }
for g in 1 2 3 4; do
    touch -t "20200102030$g" "$(object "$app" "gen$g")"
done
for g in 1 2 3; do
    touch -t 202001020301 "$(object "$tie" "gen$g")"
done
touch -t 202001020301 "$(object "$one" only)"
touch "$deps/$app" "$deps/$tie" "$deps/$app.d" "$deps/lib${app}.rlib" \
    "$deps/-dash-8888888888888888.0aaa.g.rcgu.o" "$deps/sub/$app.0aaa.gen1.rcgu.o"

start_lock_holder "$scratch" "$profile/.cargo-lock" ex
rc=0
prune_stale_deps_build_dir "$build" || rc=$?
release_lock_holder "$HOLDER_PID" "$HOLDER_RELEASE"
[ "$rc" -eq 0 ]
[ -f "$(object "$app" gen1)" ]
[ ! -e "$build/$STALE_DEPS_STAMP_NAME" ]

out="$(prune_stale_deps_build_dir "$build")"
[ "$out" = "Pruned 3 stale files from cargo deps in $build." ]
[ ! -e "$(object "$app" gen1)" ]
[ ! -e "$(object "$app" gen3)" ]
[ -f "$(object "$app" gen2)" ]
[ -f "$(object "$app" gen4)" ]
[ -f "$(object "$tie" gen1)" ]
[ "$(find "$deps" -maxdepth 1 -name "$tie.*.rcgu.o" | wc -l | tr -d ' ')" -eq 2 ]
[ -f "$(object "$one" only)" ]
for name in "$app" "$tie" "$app.d" "lib${app}.rlib" -dash-8888888888888888.0aaa.g.rcgu.o \
    "sub/$app.0aaa.gen1.rcgu.o"; do
    [ -f "$deps/$name" ]
done
printf '%s\n' 'ok: kept linked and newest debug generations and ignored unrelated files'

#!/usr/bin/env bash
# protected_cargo.sh: `cargo` for a build in a source store.
#
# protected_build_env puts it first on PATH, as protected-bin/cargo. It runs the
# store's own Cargo on the tree in the current folder.
#
# INVARIANT: Cargo starts in `/`. It reads .cargo/config.toml in every folder
# above the one it starts in, and agents can write the home folder. HOME moves
# into the store too, since build scripts keep downloaded libraries under it.
set -euo pipefail

TREE="$PWD"
if [ ! -x "$LUCIDOS_PROTECTED_CARGO" ]; then
    # shellcheck disable=SC2034 # checkout_dir reads it
    PROJECT_DIR="$TREE"
    # shellcheck source=scripts/lib/source_store.sh
    source "$TREE/scripts/lib/source_store.sh"
    say_relaunch_needed "$(checkout_dir)" "Relaunch Lucidos to add the Rust version this build needs."
    exit 1
fi
VERB="${1:?usage: cargo <command> [args...]}"
shift
export HOME="$LUCIDOS_PROTECTED_HOME"
unset XDG_CACHE_HOME XDG_CONFIG_HOME XDG_DATA_HOME
cd /
exec "$LUCIDOS_PROTECTED_CARGO" "$VERB" --manifest-path "$TREE/Cargo.toml" \
    --config "$TREE/.cargo/config.toml" "$@"

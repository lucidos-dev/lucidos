#!/bin/bash
# shellcheck source=scripts/lib/flock.sh
source "$(dirname "${BASH_SOURCE[0]}")/flock.sh"

prune_old_entries_lock_path() { printf '%s/.prune.lock\n' "$1"; }

# prune_old_entries <dir> <keep-basename> <find-type> <basename-ere>
# Only the caller's direct, matching entries are eligible. Never follow links.
prune_old_entries() (
    local dir="$1" keep="$2" type="$3" pattern="$4" path name removed=0
    local cutoff_min=$((14 * 24 * 60))
    [ -d "$dir" ] && [ ! -L "$dir" ] || return 0
    flock_try 9 "$(prune_old_entries_lock_path "$dir")" ex 2>/dev/null || return 0
    CDPATH='' cd -- "$dir" || return 0
    # BSD and GNU find round age differently. Use minutes and err on the side of keeping.
    while IFS= read -r -d '' path; do
        name="${path#./}"
        [[ "$name" != "$keep" && "$name" =~ $pattern ]] || continue
        # Re-check immediately before removal in case a concurrent run refreshed mtime.
        [ -n "$(find "$path" -maxdepth 0 -type "$type" -mmin "+$cutoff_min" 2>/dev/null)" ] || continue
        if rm -rf -- "$path"; then removed=$((removed + 1)); fi
    done < <(find . -mindepth 1 -maxdepth 1 -type "$type" -mmin "+$cutoff_min" -print0)
    if [ "$removed" -gt 0 ]; then
        printf 'Pruned expired results from %s (%s removed).\n' "$dir" "$removed" >&2
    fi
)

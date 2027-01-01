#!/usr/bin/env bash
#
# harden-scope.sh: decide how much a re-run of `/harden` must review, given
# what the last hardening already covered (ADR 0295, ADR 0315), and what
# other runs covered: integrated sub-threads' (ADR 0465) and lane members'.
#
#   HARDEN_REVIEWED_HEADS="$(./scripts/harden-scope.sh --reviewed-heads)" \
#       ./scripts/harden-scope.sh --coverage [<base>]
#
# HARDEN_REVIEWED_HEADS lists what other `/harden` runs certified, separated
# by spaces or newlines. A bare <head> covers all commits reachable from it.
# A merged <fork>..<head> covers only commits in that range. Ignore invalid
# entries.
#
# The first line is the answer, and the lines after it name what to review:
#
#   COVERED <sha>    the engine already covers this exact HEAD
#   MERGE_ONLY       every unreviewed commit after the covered SHA is a merge
#                    whose other parents bring only reviewed commits
#   INCREMENTAL      the branch has commits of its own since then as well
#
#   commit <sha>     a branch commit since the hardening, oldest first
#   merge <sha>      a merge since the hardening, oldest first
#   overlap <path>   a file both sides of a merge changed
#   other-model-base <sha>
#                    freeze this base even across merges in --coverage mode
#   fork-point <sha> the branch has no marker of its own: its reviewed heads
#                    stand in, and its own work counts from where it forked
#
# Otherwise it prints one line, FULL <reason>. Anything git cannot answer is
# FULL too: a narrow answer skips unreviewed code, a wrong FULL only costs time.
#
# --reviewed-heads reads scoped certificates. On failure, use no exclusions.
# Exit status: 0 for every review answer. --lane-suite-paths <hardened SHA>
# prints overlap paths on success and fails when full selection is needed.
# --suite-paths [<base>] answers for a branch with no marker of its own and
# prints the paths its new lines touch: own commits' files, each merge's
# resolution files and the overlap. It fails on FULL, an empty set, or a
# quoted path, so the caller falls back to full selection.

set -uo pipefail
# comm needs input in its own collation order. Pin both sort and comm to byte
# order, since some coreutils builds disagree under a UTF-8 locale.
export LC_ALL=C

# Select suite paths only for a clean, overlapping lane catch-up directly on
# the full marker. The caller checks the marker tier and main-check coverage.
lane_suite_paths() {
    local branch parents from main extra base resolution ours theirs paths
    branch=$(git symbolic-ref --quiet --short HEAD) || return 1
    [[ "$branch" == lane/* ]] || return 1
    [ "$(git show -s --format=%s HEAD)" = "Catch up with main" ] || return 1
    parents=$(git show -s --format=%P HEAD) || return 1
    read -r from main extra <<< "$parents"
    [ "$from" = "$1" ] && [ -n "$main" ] && [ -z "$extra" ] || return 1
    if ! git merge-base --is-ancestor "$main" refs/heads/main 2>/dev/null &&
        ! git merge-base --is-ancestor "$main" refs/remotes/origin/main 2>/dev/null; then
        return 1
    fi
    resolution=$(git show --remerge-diff --format= HEAD) || return 1
    [ -z "$resolution" ] || return 1
    base=$(git merge-base --all "$from" "$main") || return 1
    [ -n "$base" ] && [[ "$base" != *$'\n'* ]] || return 1
    ours=$(git diff --no-renames --ignore-submodules=none --name-only "$base" "$from" -- | sort -u) || return 1
    theirs=$(git diff --no-renames --ignore-submodules=none --name-only "$base" "$main" -- | sort -u) || return 1
    # The suite selector accepts line-delimited paths. Quoted Git paths need
    # the full selection so none of them can silently disappear.
    [[ "$ours$theirs" != *'"'* ]] || return 1
    paths=$(comm -12 <(printf '%s\n' "$ours") <(printf '%s\n' "$theirs")) || return 1
    [ -n "$paths" ] || return 1
    printf '%s\n' "$paths"
}

# Each answer line's paths. A failed git call prints a quote, which the
# caller reads as "needs the full selection".
answer_paths() {
    local kind sha
    while read -r kind sha; do
        case "$kind" in
            commit) git show --no-renames --name-only --format= "$sha" -- || echo '"' ;;
            merge) git show --no-renames --remerge-diff --name-only --format= "$sha" -- || echo '"' ;;
            overlap) printf '%s\n' "$sha" ;;
        esac
    done
}

# The paths a non-FULL answer's new lines touch, for a branch with no marker.
suite_paths() { # <base>
    local answer paths
    answer=$("${BASH_SOURCE[0]}" "" "$1") || return 1
    case "$answer" in MERGE_ONLY* | INCREMENTAL*) ;; *) return 1 ;; esac
    paths=$(printf '%s\n' "$answer" | answer_paths | sed '/^$/d' | sort -u) || return 1
    [[ "$paths" != *'"'* ]] || return 1
    [ -n "$paths" ] || return 1
    printf '%s\n' "$paths"
}

if [ "${1:-}" = --reviewed-heads ]; then
    exec python3 "$(dirname "${BASH_SOURCE[0]}")/lib/factory_evidence.py" reviewed-heads
fi
if [ "${1:-}" = --lane-suite-paths ]; then
    lane_suite_paths "${2:-}"
    exit $?
fi
if [ "${1:-}" = --suite-paths ]; then
    suite_paths "${2:-main}"
    exit $?
fi

sha=${1:-}
base=${2:-main}

full() {
    echo "FULL $*"
    exit 0
}

if [ "$sha" = --coverage ]; then
    sha=$(python3 "$(dirname "${BASH_SOURCE[0]}")/lib/factory_evidence.py" review-base 2>/dev/null) ||
        full "review coverage unavailable"
    head=$(git rev-parse --verify HEAD) || full "HEAD not found"
    if [ "$sha" = "$head" ]; then
        echo "COVERED $head"
        exit 0
    fi
fi

# Filter exact commits only after the walk. Pruning a ranged head would also
# drop parent commits that the child never reviewed.
rev_list_unreviewed() {
    local candidates
    if [ -z "$reviewed_commits" ]; then
        git rev-list "$@" "${exclude[@]}"
        return
    fi
    candidates=$(git rev-list "$@" "${exclude[@]}") || return 1
    grep -Fvx -f <(printf '%s' "$reviewed_commits") <<< "$candidates" || [ "$?" -eq 1 ]
}

git rev-parse --verify --quiet "$base^{commit}" >/dev/null || full "base not found: $base"
exclude=("^$base")
reviewed_commits=""
for entry in ${HARDEN_REVIEWED_HEADS:-}; do
    case "$entry" in
        *..*)
            range_fork=$(git rev-parse --verify --quiet --end-of-options "${entry%%..*}^{commit}") || continue
            range_head=$(git rev-parse --verify --quiet --end-of-options "${entry#*..}^{commit}") || continue
            git merge-base --is-ancestor "$range_fork" "$range_head" || continue
            git merge-base --is-ancestor "$range_head" HEAD || continue
            commits=$(git rev-list "$range_fork..$range_head") || full "git rev-list failed for $entry"
            [ -z "$commits" ] || reviewed_commits+="$commits"$'\n'
            ;;
        *)
            resolved=$(git rev-parse --verify --quiet "$entry^{commit}") && exclude+=("^$resolved")
            ;;
    esac
done

fork=""
if [ -z "$sha" ]; then
    [ "${#exclude[@]}" -gt 1 ] || [ -n "$reviewed_commits" ] || full "no harden marker"
    sha=$(git merge-base "$base" HEAD) || full "no fork point with $base"
    fork=$sha
fi
git rev-parse --verify --quiet "$sha^{commit}" >/dev/null || full "hardened commit not found: $sha"
git merge-base --is-ancestor "$sha" HEAD || full "hardened commit is not in HEAD's history"
git show --remerge-diff --format= -s HEAD >/dev/null 2>&1 || full "this git has no --remerge-diff"

merges=$(rev_list_unreviewed --merges --reverse "$sha..HEAD") || full "git rev-list failed"
for m in $merges; do
    # Every parent after the first must bring only reviewed history, or the
    # merge brought in commits nobody reviewed that this script cannot list.
    side=$(git rev-parse "$m^@" | tail -n +2 | rev_list_unreviewed --stdin "^$m^1") ||
        full "git rev-list failed for $m"
    [ -z "$side" ] || full "a merge brought in commits no hardening reviewed"
done
own=$(rev_list_unreviewed --no-merges --reverse "$sha..HEAD") || full "git rev-list failed"
[ -n "$fork$own$merges" ] || full "no commit since the last hardening"

# A file both sides of a merge changed since they parted. A semantic conflict
# can merge clean there.
overlap=""
for m in $merges; do
    first=$(git rev-parse "$m^1") || full "git rev-parse failed for $m"
    for other in $(git rev-parse "$m^@" | tail -n +2); do
        mb=$(git merge-base "$first" "$other") || full "no merge base for $m"
        ours=$(git diff --no-renames --ignore-submodules=none --name-only "$mb" "$first" | sort -u) || full "git diff failed for $m"
        theirs=$(git diff --no-renames --ignore-submodules=none --name-only "$mb" "$other" | sort -u) || full "git diff failed for $m"
        overlap="$overlap$(comm -12 <(printf '%s\n' "$ours") <(printf '%s\n' "$theirs"))
"
    done
done

# Discovery after a main catch-up should not review already landed commits.
if [ "${1:-}" = --coverage ] && [ "$base" = main ] && git merge-base --is-ancestor "$sha" "$base"; then
    sha=$(git merge-base "$base" HEAD) || full "no upstream merge base"
fi

if [ -n "$own" ]; then echo INCREMENTAL; else echo MERGE_ONLY; fi
for c in $own; do
    echo "commit $c"
done
for m in $merges; do
    echo "merge $m"
done
printf '%s' "$overlap" | sort -u | sed -n 's/^\(..*\)$/overlap \1/p'
# Merge context focuses the reviewer without narrowing the proof of read.
if [ "${1:-}" = --coverage ] || { [ -n "$own" ] && [ -z "$merges" ]; }; then
    echo "other-model-base $sha"
fi
[ -n "$fork" ] && echo "fork-point $fork"
exit 0

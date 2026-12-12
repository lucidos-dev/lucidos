#!/usr/bin/env bash
# archive-landed-plans.sh: move landed implementation plans from docs/plans/ to
# the private `plans-archive` branch (ADR 0837).
#
# Defaults to --dry-run. Landing evidence comes from Postgres
# ($LUCIDOS_DATABASE_URL: events, changes, planned_branches), never by hand.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/lib/plan_archive.sh
source "$SCRIPT_DIR/lib/plan_archive.sh"

usage() {
    cat <<'EOF'
Usage: scripts/archive-landed-plans.sh [OPTIONS]

Classify files under docs/plans/ from Postgres landing evidence and archive
landed plans to the private `plans-archive` branch (ADR 0837).

Options:
  --dry-run              Preview classification without modifying git (default)
  --apply                Append landed plans to plans-archive, push to origin,
                         verify, and commit removal from the current branch
  --push                 Explicitly push plans-archive to origin (default with --apply)
  --local-only           With --apply, skip pushing plans-archive to origin
                         (for local testing only; do not push main without pushing plans-archive)
  --settle-hours <N>     Keep plans landed within the last N hours (default: 24)
  --include-git-legacy   Also archive pre-DB plans untouched 30+ days that
                         landed alongside non-plan files (one-time backfill)
  --repo <dir>           Git repository root (default: current checkout root)
  --ref <ref>            Git ref to classify (default: HEAD)
  --db-url <url>         Postgres URL (default: $LUCIDOS_DATABASE_URL)
  -v, --verbose          Print every kept file and its keep reason
  -h, --help             Show this help
EOF
}

MODE="dry-run"
DO_PUSH=1
EXPLICIT_PUSH=0
EXPLICIT_LOCAL_ONLY=0
SETTLE_HOURS=24
INCLUDE_GIT_LEGACY=0
REPO_DIR=""
TARGET_REF="HEAD"
DB_URL="${LUCIDOS_DATABASE_URL:-}"
VERBOSE=0

while [ $# -gt 0 ]; do
    case "$1" in
        --dry-run)
            MODE="dry-run"
            shift
            ;;
        --apply)
            MODE="apply"
            shift
            ;;
        --push)
            DO_PUSH=1
            EXPLICIT_PUSH=1
            shift
            ;;
        --local-only)
            DO_PUSH=0
            EXPLICIT_LOCAL_ONLY=1
            shift
            ;;
        --settle-hours)
            [ $# -ge 2 ] || { echo "ERROR: --settle-hours requires an argument" >&2; exit 2; }
            SETTLE_HOURS="$2"
            shift 2
            ;;
        --include-git-legacy)
            INCLUDE_GIT_LEGACY=1
            shift
            ;;
        --repo)
            [ $# -ge 2 ] || { echo "ERROR: --repo requires an argument" >&2; exit 2; }
            REPO_DIR="$2"
            shift 2
            ;;
        --ref)
            [ $# -ge 2 ] || { echo "ERROR: --ref requires an argument" >&2; exit 2; }
            TARGET_REF="$2"
            shift 2
            ;;
        --db-url)
            [ $# -ge 2 ] || { echo "ERROR: --db-url requires an argument" >&2; exit 2; }
            DB_URL="$2"
            shift 2
            ;;
        -v | --verbose)
            VERBOSE=1
            shift
            ;;
        -h | --help)
            usage
            exit 0
            ;;
        *)
            echo "ERROR: unknown option: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

case "$SETTLE_HOURS" in
    '' | *[!0-9]*)
        echo "ERROR: --settle-hours must be a non-negative integer (got '$SETTLE_HOURS')" >&2
        exit 2
        ;;
esac

if [ "$EXPLICIT_PUSH" -eq 1 ] && [ "$EXPLICIT_LOCAL_ONLY" -eq 1 ]; then
    echo "ERROR: --push and --local-only cannot be used together" >&2
    exit 2
fi

if [ "$EXPLICIT_PUSH" -eq 1 ] && [ "$MODE" != "apply" ]; then
    echo "ERROR: --push requires --apply" >&2
    exit 2
fi

if [ "$EXPLICIT_LOCAL_ONLY" -eq 1 ] && [ "$MODE" != "apply" ]; then
    echo "ERROR: --local-only requires --apply" >&2
    exit 2
fi

if [ -z "$REPO_DIR" ]; then
    REPO_DIR="$(git -C "$SCRIPT_DIR" rev-parse --show-toplevel 2>/dev/null || true)"
fi
if [ -z "$REPO_DIR" ] || ! git -C "$REPO_DIR" rev-parse --git-dir >/dev/null 2>&1; then
    echo "ERROR: not inside a git repository" >&2
    exit 1
fi

if [ "$MODE" = "apply" ] && [ "$TARGET_REF" != "HEAD" ]; then
    echo "ERROR: --apply only operates on --ref HEAD" >&2
    exit 2
fi

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/plan-archive-run.XXXXXX")"
trap 'rm -rf "$TMP_DIR"' EXIT

DB_TSV="$TMP_DIR/db.tsv"
CLASS_TSV="$TMP_DIR/classified.tsv"
ARCHIVE_PATHS="$TMP_DIR/archive-paths.txt"

plan_archive_query_db "$DB_URL" "$DB_TSV"

NOW_EPOCH="$(date +%s)"
plan_archive_classify "$REPO_DIR" "$TARGET_REF" "$DB_TSV" "$SETTLE_HOURS" "$INCLUDE_GIT_LEGACY" "$NOW_EPOCH" "$CLASS_TSV"

awk -F '\t' '$2 == "archive" { print $1 }' "$CLASS_TSV" > "$ARCHIVE_PATHS"

ARCHIVE_COUNT="$(awk 'END { print NR + 0 }' "$ARCHIVE_PATHS")"
KEEP_COUNT="$(awk -F '\t' '$2 == "keep" { c++ } END { print c + 0 }' "$CLASS_TSV")"
TOTAL_COUNT=$((ARCHIVE_COUNT + KEEP_COUNT))

echo "docs/plans/ classification ($TOTAL_COUNT files: $ARCHIVE_COUNT archive, $KEEP_COUNT keep; settle=${SETTLE_HOURS}h, git-legacy=$INCLUDE_GIT_LEGACY):"
awk -F '\t' '{ counts[$2 "\t" $3]++ } END { for (k in counts) printf "  %-8s %-22s %d\n", substr(k, 1, index(k, "\t") - 1), substr(k, index(k, "\t") + 1), counts[k] }' "$CLASS_TSV" | sort

if [ "$VERBOSE" -eq 1 ]; then
    echo ""
    echo "Kept files:"
    awk -F '\t' '$2 == "keep" { printf "  [%-18s] %s\n", $3, $1 }' "$CLASS_TSV"
fi

if [ "$ARCHIVE_COUNT" -eq 0 ]; then
    echo "No landed plans eligible to archive."
    exit 0
fi

if [ "$MODE" = "dry-run" ]; then
    echo ""
    echo "Dry run complete: $ARCHIVE_COUNT file(s) would move to $PLAN_ARCHIVE_BRANCH. Re-run with --apply to execute."
    exit 0
fi

plan_archive_preflight_worktree "$REPO_DIR" "$ARCHIVE_PATHS"

if [ "$DO_PUSH" -eq 1 ]; then
    plan_archive_fetch_remote_ref "$REPO_DIR" "$PLAN_ARCHIVE_BRANCH"
fi

plan_archive_ensure_local_ref "$REPO_DIR" "$PLAN_ARCHIVE_BRANCH"
PREV_ARCHIVE_SHA="$(git -C "$REPO_DIR" rev-parse --verify "refs/heads/$PLAN_ARCHIVE_BRANCH" 2>/dev/null || true)"

ARCHIVE_COMMIT="$(plan_archive_append_commit "$REPO_DIR" HEAD "$ARCHIVE_PATHS" "$PLAN_ARCHIVE_BRANCH")"
if ! plan_archive_verify_archived "$REPO_DIR" HEAD "$ARCHIVE_COMMIT" "$ARCHIVE_PATHS"; then
    plan_archive_rollback_local_ref "$REPO_DIR" "$PLAN_ARCHIVE_BRANCH" "$ARCHIVE_COMMIT" "$PREV_ARCHIVE_SHA"
    exit 1
fi

if [ "$DO_PUSH" -eq 1 ]; then
    if ! plan_archive_push "$REPO_DIR" "$PLAN_ARCHIVE_BRANCH"; then
        plan_archive_rollback_local_ref "$REPO_DIR" "$PLAN_ARCHIVE_BRANCH" "$ARCHIVE_COMMIT" "$PREV_ARCHIVE_SHA"
        exit 1
    fi
else
    echo "WARNING: --local-only set; $PLAN_ARCHIVE_BRANCH ($ARCHIVE_COMMIT) has not been pushed to $ORIGIN_REMOTE." >&2
fi

plan_archive_remove_from_worktree "$REPO_DIR" "$ARCHIVE_PATHS" "$ARCHIVE_COMMIT"

echo "Archived $ARCHIVE_COUNT file(s) to $PLAN_ARCHIVE_BRANCH ($ARCHIVE_COMMIT) and committed removal on $(git -C "$REPO_DIR" rev-parse --abbrev-ref HEAD)."

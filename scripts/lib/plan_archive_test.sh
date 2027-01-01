#!/usr/bin/env bash
# Hermetic unit tests for scripts/lib/plan_archive.sh (ADR 0837).
#
# Uses throwaway git repositories and fixture DB TSV files — no network, no
# live Postgres, and nothing outside its own temp directory is touched.
#
# Run: bash scripts/lib/plan_archive_test.sh

set -u

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/lib/plan_archive.sh
source "$SCRIPT_DIR/plan_archive.sh"

PASS=0
FAIL=0
pass() { echo "  ok:   $*"; PASS=$((PASS + 1)); }
fail() { echo "  FAIL: $*"; FAIL=$((FAIL + 1)); }

assert_eq() {
    local actual="$1" expected="$2" label="$3"
    if [ "$actual" = "$expected" ]; then
        pass "$label"
    else
        fail "$label (expected '$expected', got '$actual')"
    fi
}

WORK="$(mktemp -d "${TMPDIR:-/tmp}/plan-archive-test.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

NOW=1800000000
OLD_EPOCH=$((NOW - 40 * 86400))     # 40 days ago
RECENT_EPOCH=$((NOW - 2 * 3600))    # 2 hours ago (inside 24h settle window)
SETTLED_EPOCH=$((NOW - 48 * 3600))  # 48 hours ago (outside 24h settle window)

# Build a throwaway repo with representative docs/plans/ files.
new_test_repo() {
    local dir="$1"
    mkdir -p "$dir/docs/plans/rung-estimate-inputs" \
             "$dir/docs/plans/2026-10-01-event-landed" \
             "$dir/docs/plans/2026-10-01-event-landed-mockups" \
             "$dir/docs/plans/2026-10-02-open-marker-mockups" \
             "$dir/docs/plans/2026-10-03-open-change" \
             "$dir/src"
    git -C "$dir" init -q -b main
    git -C "$dir" config user.email "test@example.com"
    git -C "$dir" config user.name "Test"

    # Commit 1 (40 days ago): legacy plan landed WITH code, plus legacy plan-only commit.
    printf '# Legacy With Code\n' > "$dir/docs/plans/2026-09-01-legacy-code.md"
    printf 'fn main() {}\n' > "$dir/src/main.rs"
    git -C "$dir" add -A
    GIT_AUTHOR_DATE="$OLD_EPOCH +0000" GIT_COMMITTER_DATE="$OLD_EPOCH +0000" \
        git -C "$dir" commit -qm "legacy plan with code"

    # Commit 2 (40 days ago): legacy plan landed WITHOUT any non-plan file.
    printf '# Legacy Plan Only\n' > "$dir/docs/plans/2026-09-02-legacy-plan-only.md"
    git -C "$dir" add -A
    GIT_AUTHOR_DATE="$OLD_EPOCH +0000" GIT_COMMITTER_DATE="$OLD_EPOCH +0000" \
        git -C "$dir" commit -qm "legacy plan only"

    # Commit 3 (2 hours ago): recent git-only plan with code (too fresh for 30d legacy).
    printf '# Fresh Legacy\n' > "$dir/docs/plans/2026-11-28-fresh-legacy.md"
    printf 'fn fresh() {}\n' > "$dir/src/fresh.rs"
    git -C "$dir" add -A
    GIT_AUTHOR_DATE="$RECENT_EPOCH +0000" GIT_COMMITTER_DATE="$RECENT_EPOCH +0000" \
        git -C "$dir" commit -qm "fresh plan with code"

    # Commit 4: all other test plans and protected/companion files.
    printf '# Plans README\n' > "$dir/docs/plans/README.md"
    printf '{"model":"test"}\n' > "$dir/docs/plans/rung-estimate-inputs/sample.json"
    printf '# Event Landed\n- **Status**: Approved\n' > "$dir/docs/plans/2026-10-01-event-landed.md"
    printf '# Verification\n' > "$dir/docs/plans/2026-10-01-event-landed/verification.md"
    printf '# Separate V2 Plan\n' > "$dir/docs/plans/2026-10-01-event-landed.v2.md"
    printf '<html>v2 viz</html>\n' > "$dir/docs/plans/2026-10-01-event-landed.v2.viz.html"
    printf '<html>viz</html>\n' > "$dir/docs/plans/2026-10-01-event-landed.viz.html"
    printf 'png-bytes\n' > "$dir/docs/plans/2026-10-01-event-landed-mockups/card.png"
    printf '<svg/>\n' > "$dir/docs/plans/2026-10-01-event-landed-mockups/plan-only.svg"
    printf '# Applied Change Landed\n' > "$dir/docs/plans/2026-10-01-change-landed.md"
    printf '# Open Marker\n' > "$dir/docs/plans/2026-10-02-open-marker.md"
    printf 'png-bytes\n' > "$dir/docs/plans/2026-10-02-open-marker-mockups/card.png"
    printf '# Open Change\n' > "$dir/docs/plans/2026-10-03-open-change.md"
    printf '# Open Verification\n' > "$dir/docs/plans/2026-10-03-open-change/verification.md"
    printf 'col\tval\n' > "$dir/docs/plans/2026-10-03-open-change.layout.tsv"
    printf '# Unlanded Approval\n' > "$dir/docs/plans/2026-10-04-unlanded-approval.md"
    printf '# Plan Only DB\n' > "$dir/docs/plans/2026-10-05-plan-only-db.md"
    printf '# Living Plan\n- **Status**: Living\n' > "$dir/docs/plans/2026-10-06-living.md"
    printf '# Multi-Phase Plan\n- **Status**: Approved\n- **Archive**: keep\n' > "$dir/docs/plans/2026-10-06-multi-phase.md"
    printf '# Sibling Active Plan\n- **Status**: Approved\n' > "$dir/docs/plans/2026-10-06-sibling-active.md"
    printf '# Settling Plan\n' > "$dir/docs/plans/2026-10-07-settling.md"
    printf '# Unknown Plan\n' > "$dir/docs/plans/2026-10-08-unknown.md"
    git -C "$dir" add -A
    GIT_AUTHOR_DATE="$RECENT_EPOCH +0000" GIT_COMMITTER_DATE="$RECENT_EPOCH +0000" \
        git -C "$dir" commit -qm "add plan fixtures"
}

verdict_for() { # <tsv> <path>
    awk -F '\t' -v p="$2" '$1 == p { print $2 ":" $3 }' "$1"
}

echo "=== 1. Classification invariants ==="
REPO1="$WORK/repo1"
new_test_repo "$REPO1"

# Create an active unmerged branch for the sibling-active plan test.
git -C "$REPO1" checkout -qb active-sibling-branch
printf 'wip\n' > "$REPO1/src/wip.rs"
git -C "$REPO1" add src/wip.rs
git -C "$REPO1" commit -qm "wip on sibling branch"
git -C "$REPO1" checkout -q main

# Columns: path, open_marker, open_change, event_landed, event_unlanded, applied_code, only_plan_only, latest_epoch, unapplied_marker_branches
DB_TSV="$WORK/db1.tsv"
cat > "$DB_TSV" <<EOF
docs/plans/README.md	0	0	1	0	1	0	$SETTLED_EPOCH	
docs/plans/rung-estimate-inputs/sample.json	0	0	1	0	1	0	$SETTLED_EPOCH	
docs/plans/2026-10-01-event-landed.md	0	0	1	0	0	0	$SETTLED_EPOCH	
docs/plans/2026-10-01-event-landed/verification.md	0	0	0	0	0	1	0	
docs/plans/2026-10-01-event-landed-mockups/plan-only.svg	0	0	0	0	0	1	0	
docs/plans/2026-10-01-change-landed.md	0	0	0	0	1	0	$SETTLED_EPOCH	
docs/plans/2026-10-02-open-marker.md	1	0	1	0	1	0	$SETTLED_EPOCH	
docs/plans/2026-10-03-open-change.md	0	1	1	0	1	0	$SETTLED_EPOCH	
docs/plans/2026-10-03-open-change/verification.md	0	0	0	0	1	0	$SETTLED_EPOCH	
docs/plans/2026-10-03-open-change.layout.tsv	0	0	0	0	1	0	$SETTLED_EPOCH	
docs/plans/2026-10-04-unlanded-approval.md	0	0	0	1	0	0	0	
docs/plans/2026-10-05-plan-only-db.md	0	0	0	0	0	1	0	
docs/plans/2026-10-06-living.md	0	0	1	0	1	0	$SETTLED_EPOCH	
docs/plans/2026-10-06-multi-phase.md	0	0	1	0	1	0	$SETTLED_EPOCH	
docs/plans/2026-10-06-sibling-active.md	0	0	1	0	1	0	$SETTLED_EPOCH	active-sibling-branch
docs/plans/2026-10-07-settling.md	0	0	1	0	0	0	$RECENT_EPOCH	
EOF

OUT1="$WORK/out1.tsv"
plan_archive_classify "$REPO1" HEAD "$DB_TSV" 24 0 "$NOW" "$OUT1"

assert_eq "$(verdict_for "$OUT1" "docs/plans/README.md")" "keep:protected" "README.md is protected"
assert_eq "$(verdict_for "$OUT1" "docs/plans/rung-estimate-inputs/sample.json")" "keep:protected" "rung-estimate-inputs is protected"
assert_eq "$(verdict_for "$OUT1" "docs/plans/2026-10-01-event-landed.md")" "archive:event_backed" "event-backed plan is archived"
assert_eq "$(verdict_for "$OUT1" "docs/plans/2026-10-01-event-landed/verification.md")" "archive:companion" "subdir .md companion moves with archived plan"
assert_eq "$(verdict_for "$OUT1" "docs/plans/2026-10-01-event-landed.v2.md")" "keep:unknown" "separate .v2.md plan is not archived as companion"
assert_eq "$(verdict_for "$OUT1" "docs/plans/2026-10-01-event-landed.v2.viz.html")" "keep:unknown" "dotted-stem companion of kept v2 plan is not grabbed by archived base stem"
assert_eq "$(verdict_for "$OUT1" "docs/plans/2026-10-01-event-landed.viz.html")" "archive:companion" "companion .viz.html moves with archived plan"
assert_eq "$(verdict_for "$OUT1" "docs/plans/2026-10-01-event-landed-mockups/card.png")" "archive:companion" "companion -mockups/ moves with archived plan"
assert_eq "$(verdict_for "$OUT1" "docs/plans/2026-10-01-event-landed-mockups/plan-only.svg")" "archive:companion" "plan-only companion in -mockups/ moves with archived plan"
assert_eq "$(verdict_for "$OUT1" "docs/plans/2026-10-01-change-landed.md")" "archive:applied_change_backed" "applied-change-backed plan is archived"
assert_eq "$(verdict_for "$OUT1" "docs/plans/2026-10-02-open-marker.md")" "keep:open_marker" "open marker plan stays open"
assert_eq "$(verdict_for "$OUT1" "docs/plans/2026-10-02-open-marker-mockups/card.png")" "keep:unknown" "companion of kept plan stays open"
assert_eq "$(verdict_for "$OUT1" "docs/plans/2026-10-03-open-change.md")" "keep:open_change" "open change plan stays open"
assert_eq "$(verdict_for "$OUT1" "docs/plans/2026-10-03-open-change/verification.md")" "keep:companion_kept" "applied subdir .md companion of kept plan stays open"
assert_eq "$(verdict_for "$OUT1" "docs/plans/2026-10-03-open-change.layout.tsv")" "keep:companion_kept" "applied companion of kept plan stays open"
assert_eq "$(verdict_for "$OUT1" "docs/plans/2026-10-04-unlanded-approval.md")" "keep:unlanded_approval" "unlanded PlanApproved stays open"
assert_eq "$(verdict_for "$OUT1" "docs/plans/2026-10-05-plan-only-db.md")" "keep:plan_only" "plan-only landing stays open"
assert_eq "$(verdict_for "$OUT1" "docs/plans/2026-10-06-living.md")" "keep:living" "Living plan stays open even if DB says landed"
assert_eq "$(verdict_for "$OUT1" "docs/plans/2026-10-06-multi-phase.md")" "keep:living" "Archive: keep plan stays open across multi-phase applies"
assert_eq "$(verdict_for "$OUT1" "docs/plans/2026-10-06-sibling-active.md")" "keep:open_marker" "unmerged marker branch keeps plan open despite other branch edits"
assert_eq "$(verdict_for "$OUT1" "docs/plans/2026-10-07-settling.md")" "keep:settle_window" "recently landed plan waits in 24h settle window"
assert_eq "$(verdict_for "$OUT1" "docs/plans/2026-10-08-unknown.md")" "keep:unknown" "unknown plan stays open (fail-safe)"
assert_eq "$(verdict_for "$OUT1" "docs/plans/2026-09-01-legacy-code.md")" "keep:unknown" "git-legacy stays open unless opted in"

echo "=== 2. Backfill mode (--settle-hours 0 --include-git-legacy) ==="
OUT2="$WORK/out2.tsv"
plan_archive_classify "$REPO1" HEAD "$DB_TSV" 0 1 "$NOW" "$OUT2"

assert_eq "$(verdict_for "$OUT2" "docs/plans/2026-10-07-settling.md")" "archive:event_backed" "settle-hours 0 archives recently landed plan"
assert_eq "$(verdict_for "$OUT2" "docs/plans/2026-09-01-legacy-code.md")" "archive:git_legacy" "git-legacy archives 30d+ plan landed with code"
assert_eq "$(verdict_for "$OUT2" "docs/plans/2026-09-02-legacy-plan-only.md")" "keep:unknown" "git-legacy keeps 30d+ plan-only commit"
assert_eq "$(verdict_for "$OUT2" "docs/plans/2026-11-28-fresh-legacy.md")" "keep:unknown" "git-legacy keeps <30d plan"
assert_eq "$(verdict_for "$OUT2" "docs/plans/2026-10-05-plan-only-db.md")" "keep:plan_only" "git-legacy never overrides DB plan_only"

echo "=== 3. Append-only plans-archive, blob preservation, no main rewrite ==="
BATCH1="$WORK/batch1.txt"
cat > "$BATCH1" <<'EOF'
docs/plans/2026-10-01-event-landed.md
docs/plans/2026-10-01-event-landed.viz.html
docs/plans/2026-10-01-event-landed-mockups/card.png
EOF

MAIN_BEFORE="$(git -C "$REPO1" rev-parse main)"
BLOB1_BEFORE="$(git -C "$REPO1" rev-parse HEAD:docs/plans/2026-10-01-event-landed.md)"

ARCH1="$(plan_archive_append_commit "$REPO1" HEAD "$BATCH1" plans-archive)"
ARCH1_PARENTS="$(git -C "$REPO1" rev-list --parents -n 1 "$ARCH1" | awk '{ print NF - 1 }')"
assert_eq "$ARCH1_PARENTS" "0" "first plans-archive commit is an orphan root"

BLOB1_ARCH="$(git -C "$REPO1" rev-parse "$ARCH1:docs/plans/2026-10-01-event-landed.md")"
assert_eq "$BLOB1_ARCH" "$BLOB1_BEFORE" "archived blob SHA matches main exactly"

if plan_archive_verify_archived "$REPO1" HEAD "$ARCH1" "$BATCH1"; then
    pass "verify_archived succeeds on matching archive commit"
else
    fail "verify_archived should succeed on matching archive commit"
fi

plan_archive_remove_from_worktree "$REPO1" "$BATCH1" "$ARCH1"
MAIN_AFTER1="$(git -C "$REPO1" rev-parse main)"
MAIN_AFTER1_PARENT="$(git -C "$REPO1" rev-parse main^)"
assert_eq "$MAIN_AFTER1_PARENT" "$MAIN_BEFORE" "main removal is a normal forward commit (no history rewrite)"

if [ ! -e "$REPO1/docs/plans/2026-10-01-event-landed.md" ] && [ -f "$REPO1/docs/plans/README.md" ]; then
    pass "archived file removed from main while protected files remain"
else
    fail "main working tree state after removal is wrong"
fi

# Second sweep appends on top of ARCH1 without losing BATCH1 files.
BATCH2="$WORK/batch2.txt"
printf 'docs/plans/2026-10-01-change-landed.md\n' > "$BATCH2"
ARCH2="$(plan_archive_append_commit "$REPO1" HEAD "$BATCH2" plans-archive)"
ARCH2_PARENT="$(git -C "$REPO1" rev-parse "$ARCH2^")"
assert_eq "$ARCH2_PARENT" "$ARCH1" "second plans-archive commit appends on first commit"

if git -C "$REPO1" rev-parse --verify "$ARCH2:docs/plans/2026-10-01-event-landed.md" >/dev/null 2>&1 \
    && git -C "$REPO1" rev-parse --verify "$ARCH2:docs/plans/2026-10-01-change-landed.md" >/dev/null 2>&1; then
    pass "second plans-archive commit preserves batch 1 and adds batch 2"
else
    fail "second plans-archive commit lost batch 1 or missed batch 2"
fi

plan_archive_remove_from_worktree "$REPO1" "$BATCH2" "$ARCH2"
assert_eq "$(git -C "$REPO1" rev-parse main^)" "$MAIN_AFTER1" "second removal is also a normal forward commit"

echo "=== 4. Archive-before-delete guard ==="
MISSING_BATCH="$WORK/missing.txt"
printf 'docs/plans/2026-10-08-unknown.md\n' > "$MISSING_BATCH"
if plan_archive_remove_from_worktree "$REPO1" "$MISSING_BATCH" "$ARCH2" 2>/dev/null; then
    fail "remove_from_worktree should abort when file is not in archive commit"
else
    pass "remove_from_worktree aborts when file is missing from archive commit"
fi
if [ -f "$REPO1/docs/plans/2026-10-08-unknown.md" ]; then
    pass "file stays untouched on main after aborted removal"
else
    fail "file was deleted despite archive verification failure"
fi

echo "=== 5. Origin-only push and mirror refusal ==="
BARE_ORIGIN="$WORK/origin.git"
git init -q --bare -b main "$BARE_ORIGIN"
git -C "$REPO1" remote add origin "$BARE_ORIGIN"

if ORIGIN_REMOTE=origin plan_archive_push "$REPO1" plans-archive; then
    pass "plan_archive_push succeeds to origin"
else
    fail "plan_archive_push failed to origin"
fi
assert_eq "$(git -C "$BARE_ORIGIN" rev-parse refs/heads/plans-archive)" "$ARCH2" "origin received exact plans-archive tip"

if ORIGIN_REMOTE=lucidos plan_archive_push "$REPO1" plans-archive 2>/dev/null; then
    fail "plan_archive_push must refuse non-origin remote 'lucidos'"
else
    pass "plan_archive_push refuses non-origin remote 'lucidos'"
fi

git -C "$REPO1" remote set-url origin "https://github.com/lucidos-dev/lucidos.git"
if ORIGIN_REMOTE=origin plan_archive_push "$REPO1" plans-archive 2>/dev/null; then
    fail "plan_archive_push must refuse public mirror URL"
else
    pass "plan_archive_push refuses public mirror URL"
fi

git -C "$REPO1" remote set-url origin "https://github.com/Lucidos-Dev/Lucidos.git"
if ORIGIN_REMOTE=origin plan_archive_push "$REPO1" plans-archive 2>/dev/null; then
    fail "plan_archive_push must refuse uppercase public mirror URL"
else
    pass "plan_archive_push refuses uppercase public mirror URL"
fi

git -C "$REPO1" remote set-url origin "$BARE_ORIGIN"
git -C "$REPO1" remote set-url --add --push origin "$BARE_ORIGIN"
git -C "$REPO1" remote set-url --add --push origin "https://github.com/lucidos-dev/lucidos.git"
if ORIGIN_REMOTE=origin plan_archive_push "$REPO1" plans-archive 2>/dev/null; then
    fail "plan_archive_push must refuse secondary mirror push URL"
else
    pass "plan_archive_push refuses secondary mirror push URL"
fi
git -C "$REPO1" remote set-url --delete --push origin "https://github.com/lucidos-dev/lucidos.git"
git -C "$REPO1" remote set-url --delete --push origin "$BARE_ORIGIN"

echo "=== 6. Fresh clone & stale local plans-archive sync from origin ==="
CLONE2="$WORK/clone2"
git -C "$REPO1" remote set-url origin "$BARE_ORIGIN"
git -C "$REPO1" push -q origin main
git clone -q "$BARE_ORIGIN" "$CLONE2"
git -C "$CLONE2" config user.email "test@example.com"
git -C "$CLONE2" config user.name "Test"
ORIGIN_REMOTE=origin plan_archive_fetch_remote_ref "$CLONE2" plans-archive

BATCH3="$WORK/batch3.txt"
printf 'docs/plans/2026-09-01-legacy-code.md\n' > "$BATCH3"
ARCH3="$(plan_archive_append_commit "$CLONE2" HEAD "$BATCH3" plans-archive)"
assert_eq "$(git -C "$CLONE2" rev-parse "$ARCH3^")" "$ARCH2" "fresh clone appends to origin/plans-archive instead of forking"
ORIGIN_REMOTE=origin plan_archive_push "$CLONE2" plans-archive

# REPO1 has stale local plans-archive at ARCH2 while origin is now at ARCH3.
ORIGIN_REMOTE=origin plan_archive_fetch_remote_ref "$REPO1" plans-archive
BATCH4="$WORK/batch4.txt"
printf 'docs/plans/2026-09-02-legacy-plan-only.md\n' > "$BATCH4"
ARCH4="$(plan_archive_append_commit "$REPO1" HEAD "$BATCH4" plans-archive)"
assert_eq "$(git -C "$REPO1" rev-parse "$ARCH4^")" "$ARCH3" "stale local plans-archive fast-forwards to origin before appending"

echo "=== 7. Preflight rejects staged changes and dirty target plan files ==="
printf 'dirty edit\n' >> "$REPO1/docs/plans/2026-10-08-unknown.md"
if plan_archive_preflight_worktree "$REPO1" "$MISSING_BATCH" 2>/dev/null; then
    fail "preflight should reject unstaged edits to target plan file"
else
    pass "preflight rejects unstaged edits to target plan file"
fi
git -C "$REPO1" checkout -- docs/plans/2026-10-08-unknown.md
printf 'staged\n' > "$REPO1/staged.txt"
git -C "$REPO1" add staged.txt
if plan_archive_preflight_worktree "$REPO1" "$MISSING_BATCH" 2>/dev/null; then
    fail "preflight should reject staged index changes"
else
    pass "preflight rejects staged index changes"
fi
git -C "$REPO1" reset -q HEAD staged.txt
rm -f "$REPO1/staged.txt"

echo "=== 8. Diverged local ref refusal, rollback, and merged sibling release ==="
# Roll back ARCH4 to ARCH3 cleanly.
plan_archive_rollback_local_ref "$REPO1" plans-archive "$ARCH4" "$ARCH3"
assert_eq "$(git -C "$REPO1" rev-parse refs/heads/plans-archive)" "$ARCH3" "rollback restores previous local plans-archive tip"

# Force a diverged local plans-archive vs origin/plans-archive.
DIVERGED_TREE="$(git -C "$REPO1" rev-parse "$ARCH1^{tree}")"
DIVERGED_SHA="$(printf 'diverged\n' | git -C "$REPO1" commit-tree "$DIVERGED_TREE")"
git -C "$REPO1" update-ref refs/heads/plans-archive "$DIVERGED_SHA"
if plan_archive_ensure_local_ref "$REPO1" plans-archive 2>/dev/null; then
    fail "ensure_local_ref should refuse diverged local plans-archive"
else
    pass "ensure_local_ref refuses diverged local plans-archive"
fi

# Once active-sibling-branch merges into main, its plan can archive.
git -C "$REPO1" merge -q --no-edit active-sibling-branch
OUT3="$WORK/out3.tsv"
plan_archive_classify "$REPO1" HEAD "$DB_TSV" 24 0 "$NOW" "$OUT3"
assert_eq "$(verdict_for "$OUT3" "docs/plans/2026-10-06-sibling-active.md")" "archive:event_backed" "merged sibling marker branch releases plan for archive"

echo ""
echo "Results: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]

#!/usr/bin/env bash
# plan_archive.sh: classify landed implementation plans and archive them
# append-only to the private `plans-archive` branch (ADR 0837).
#
# Sourced by scripts/archive-landed-plans.sh and scripts/lib/plan_archive_test.sh.
# Defines functions only.

PLAN_ARCHIVE_BRANCH="${PLAN_ARCHIVE_BRANCH:-plans-archive}"
ORIGIN_REMOTE="${ORIGIN_REMOTE:-origin}"

# plan_archive_is_protected <path>
# Return 0 if <path> must never be archived.
plan_archive_is_protected() {
    local path="$1"
    case "$path" in
        docs/plans/README.md | docs/plans/rung-estimate-inputs | docs/plans/rung-estimate-inputs/*)
            return 0
            ;;
    esac
    return 1
}

# plan_archive_is_living <repo> <ref> <path>
# Return 0 if <ref>:<path> is a markdown plan carrying `- **Status**: Living`
# or `- **Archive**: keep` (for multi-phase plans that stay open across applies).
plan_archive_is_living() {
    local repo="$1" ref="$2" path="$3"
    case "$path" in
        *.md) ;;
        *) return 1 ;;
    esac
    git -C "$repo" show "$ref:$path" 2>/dev/null \
        | grep -q -i -E '^[[:space:]]*-[[:space:]]+(\*\*Status\*\*:[[:space:]]*Living|\*\*Archive\*\*:[[:space:]]*keep)([[:space:]]|$)'
}

# plan_archive_has_unmerged_branch <repo> <ref> <comma_separated_branches>
# Return 0 if any named branch still exists locally and is not merged into <ref>.
plan_archive_has_unmerged_branch() {
    local repo="$1" ref="$2" branches="$3"
    [ -n "$branches" ] || return 1
    local old_ifs="$IFS" branch
    IFS=','
    for branch in $branches; do
        [ -n "$branch" ] || continue
        if git -C "$repo" show-ref --verify --quiet "refs/heads/$branch" 2>/dev/null \
            && ! git -C "$repo" merge-base --is-ancestor "refs/heads/$branch" "$ref" 2>/dev/null; then
            IFS="$old_ifs"
            return 0
        fi
    done
    IFS="$old_ifs"
    return 1
}

# plan_archive_query_db <db_url> <out_tsv>
# Query Postgres (planned_branches, changes, events) and write one TSV row per
# docs/plans/ path with columns:
#   path
#   has_open_marker
#   has_open_change
#   has_event_landed
#   has_event_unlanded
#   has_applied_code_change
#   has_only_plan_only_applied
#   latest_code_applied_epoch
#   unapplied_marker_branches (comma-separated branches not applied on own branch)
plan_archive_query_db() {
    local db_url="$1" out_tsv="$2"
    if [ -z "$db_url" ]; then
        echo "ERROR: database URL is empty (set LUCIDOS_DATABASE_URL or pass --db-url)" >&2
        return 1
    fi
    if ! command -v psql >/dev/null 2>&1; then
        echo "ERROR: psql is required to query plan landing evidence" >&2
        return 1
    fi

    psql "$db_url" -v ON_ERROR_STOP=1 -At -F $'\t' <<'SQL' > "$out_tsv"
WITH applied_events AS (
    SELECT
        e.sequence,
        e.created,
        e.thread_id,
        COALESCE(e.payload->>'content', 'code') AS content,
        e.payload->>'change_id' AS change_id,
        COALESCE(c.branch_name, e.payload->>'branch_name') AS branch_name,
        c.files
    FROM events e
    LEFT JOIN changes c ON c.id::text = e.payload->>'change_id'
    WHERE e.event_type = 'ChangeApplied'
      AND COALESCE(c.status, 'applied') = 'applied'
      AND NOT EXISTS (
          SELECT 1 FROM events r
          WHERE r.event_type = 'ChangeReverted'
            AND r.payload->>'change_id' = e.payload->>'change_id'
      )
),
applied_code_changes AS (
    SELECT
        c.id,
        c.branch_name,
        c.files,
        COALESCE(c.resolved_at, c.created_at) AS applied_at
    FROM changes c
    LEFT JOIN applied_events ae ON ae.change_id = c.id::text
    WHERE c.status = 'applied'
      AND COALESCE(ae.content, 'code') <> 'plan-only'
      AND EXISTS (
          SELECT 1 FROM unnest(c.files) AS other
          WHERE other NOT LIKE 'docs/plans/%'
      )
),
open_markers AS (
    SELECT DISTINCT pb.plan_path AS path
    FROM planned_branches pb
    WHERE pb.plan_path LIKE 'docs/plans/%'
      AND pb.state IN ('proposed', 'planned', 'plan_only')
      AND NOT EXISTS (
          SELECT 1 FROM applied_code_changes acc
          WHERE acc.applied_at >= pb.planned_at
            AND (acc.branch_name = pb.branch_name OR pb.plan_path = ANY(acc.files))
      )
      AND NOT EXISTS (
          SELECT 1 FROM changes c_dead
          WHERE c_dead.branch_name = pb.branch_name
            AND c_dead.status = 'discarded'
            AND COALESCE(c_dead.resolved_at, c_dead.created_at) >= pb.planned_at
      )
),
unapplied_marker_branches AS (
    SELECT
        pb.plan_path AS path,
        string_agg(DISTINCT pb.branch_name, ',' ORDER BY pb.branch_name) AS branches
    FROM planned_branches pb
    WHERE pb.plan_path LIKE 'docs/plans/%'
      AND pb.state IN ('proposed', 'planned', 'plan_only')
      AND NOT EXISTS (
          SELECT 1 FROM applied_code_changes acc
          WHERE acc.applied_at >= pb.planned_at
            AND acc.branch_name = pb.branch_name
      )
      AND NOT EXISTS (
          SELECT 1 FROM changes c_dead
          WHERE c_dead.branch_name = pb.branch_name
            AND c_dead.status = 'discarded'
            AND COALESCE(c_dead.resolved_at, c_dead.created_at) >= pb.planned_at
      )
    GROUP BY pb.plan_path
),
open_changes AS (
    SELECT DISTINCT f AS path
    FROM changes c, LATERAL unnest(c.files) AS f
    WHERE f LIKE 'docs/plans/%'
      AND c.status IN ('pending', 'set_aside')
),
latest_approvals AS (
    SELECT DISTINCT ON (payload->>'plan_path')
        payload->>'plan_path' AS path,
        payload->>'branch_name' AS branch_name,
        thread_id,
        sequence,
        created
    FROM events
    WHERE event_type = 'PlanApproved'
      AND payload->>'scope' = 'implement'
      AND payload->>'plan_path' LIKE 'docs/plans/%'
    ORDER BY payload->>'plan_path', sequence DESC
),
approval_status AS (
    SELECT
        l.path,
        MAX(EXTRACT(EPOCH FROM a.created)::bigint) AS event_code_epoch
    FROM latest_approvals l
    LEFT JOIN applied_events a
      ON a.sequence > l.sequence
     AND a.content <> 'plan-only'
     AND (
         a.branch_name = l.branch_name
         OR a.thread_id = l.thread_id
         OR (a.files IS NOT NULL AND l.path = ANY(a.files))
     )
    GROUP BY l.path
),
applied_change_files AS (
    SELECT
        f AS path,
        c.id,
        COALESCE(c.resolved_at, c.created_at) AS applied_at,
        EXISTS (
            SELECT 1 FROM unnest(c.files) AS other
            WHERE other NOT LIKE 'docs/plans/%'
        ) AS has_non_plan_file,
        COALESCE(ae.content, '') AS event_content
    FROM changes c
    CROSS JOIN LATERAL unnest(c.files) AS f
    LEFT JOIN applied_events ae ON ae.change_id = c.id::text
    WHERE f LIKE 'docs/plans/%'
      AND c.status = 'applied'
),
change_summary AS (
    SELECT
        path,
        BOOL_OR(has_non_plan_file AND event_content <> 'plan-only') AS has_applied_code_change,
        BOOL_AND(NOT has_non_plan_file OR event_content = 'plan-only') AS has_only_plan_only_applied,
        MAX(
            CASE
                WHEN has_non_plan_file AND event_content <> 'plan-only'
                THEN EXTRACT(EPOCH FROM applied_at)::bigint
                ELSE 0
            END
        ) AS change_code_epoch
    FROM applied_change_files
    GROUP BY path
),
all_paths AS (
    SELECT path FROM open_markers
    UNION
    SELECT path FROM unapplied_marker_branches
    UNION
    SELECT path FROM open_changes
    UNION
    SELECT path FROM approval_status
    UNION
    SELECT path FROM change_summary
)
SELECT
    p.path,
    CASE WHEN om.path IS NOT NULL THEN 1 ELSE 0 END AS has_open_marker,
    CASE WHEN oc.path IS NOT NULL THEN 1 ELSE 0 END AS has_open_change,
    CASE WHEN ap.path IS NOT NULL AND ap.event_code_epoch IS NOT NULL THEN 1 ELSE 0 END AS has_event_landed,
    CASE WHEN ap.path IS NOT NULL AND ap.event_code_epoch IS NULL THEN 1 ELSE 0 END AS has_event_unlanded,
    CASE WHEN COALESCE(cs.has_applied_code_change, false) THEN 1 ELSE 0 END AS has_applied_code_change,
    CASE WHEN COALESCE(cs.has_only_plan_only_applied, false) THEN 1 ELSE 0 END AS has_only_plan_only_applied,
    GREATEST(COALESCE(ap.event_code_epoch, 0), COALESCE(cs.change_code_epoch, 0)) AS latest_code_applied_epoch,
    COALESCE(umb.branches, '') AS unapplied_marker_branches
FROM all_paths p
LEFT JOIN open_markers om ON om.path = p.path
LEFT JOIN unapplied_marker_branches umb ON umb.path = p.path
LEFT JOIN open_changes oc ON oc.path = p.path
LEFT JOIN approval_status ap ON ap.path = p.path
LEFT JOIN change_summary cs ON cs.path = p.path
ORDER BY p.path;
SQL
}

# plan_archive_git_legacy_landed <repo> <ref> <path> <now_epoch> [min_age_days]
# Return 0 if <path> on <ref> is untouched for at least <min_age_days> (default 30)
# and at least one commit touching <path> also modified a non-docs/plans/ file.
plan_archive_git_legacy_landed() {
    local repo="$1" ref="$2" path="$3" now_epoch="$4" min_age_days="${5:-30}"
    local last_epoch min_age_secs sha shas

    last_epoch="$(git -C "$repo" log -1 --format=%ct "$ref" -- "$path" 2>/dev/null || true)"
    [ -n "$last_epoch" ] || return 1

    min_age_secs=$((min_age_days * 86400))
    if [ $((now_epoch - last_epoch)) -lt "$min_age_secs" ]; then
        return 1
    fi

    shas="$(git -C "$repo" log --first-parent --format=%H "$ref" -- "$path" 2>/dev/null || true)"
    [ -n "$shas" ] || return 1

    while IFS= read -r sha; do
        [ -n "$sha" ] || continue
        if git -C "$repo" diff-tree --root --no-commit-id --name-only -r -m --first-parent "$sha" 2>/dev/null \
            | grep -q -v '^docs/plans/'; then
            return 0
        fi
    done <<EOF
$shas
EOF
    return 1
}

# plan_archive_classify <repo> <ref> <db_tsv> <settle_hours> <include_git_legacy> <now_epoch> <out_tsv>
# Classify every file under docs/plans/ on <ref>.
# Writes TSV rows: path<TAB>verdict<TAB>reason
# where verdict is `archive` or `keep`.
plan_archive_classify() {
    local repo="$1" ref="$2" db_tsv="$3" settle_hours="$4" include_git_legacy="$5" now_epoch="$6" out_tsv="$7"
    local settle_secs=$((settle_hours * 3600))
    local files_tmp pass1_tmp stems_tmp
    files_tmp="$(mktemp "${TMPDIR:-/tmp}/plan-archive-files.XXXXXX")" || return 1
    pass1_tmp="$(mktemp "${TMPDIR:-/tmp}/plan-archive-pass1.XXXXXX")" || { rm -f "$files_tmp"; return 1; }
    stems_tmp="$(mktemp "${TMPDIR:-/tmp}/plan-archive-stems.XXXXXX")" || { rm -f "$files_tmp" "$pass1_tmp"; return 1; }

    if ! git -C "$repo" -c core.quotePath=false ls-tree -r --name-only "$ref" -- docs/plans > "$files_tmp"; then
        rm -f "$files_tmp" "$pass1_tmp" "$stems_tmp"
        return 1
    fi

    # Pass 1: apply DB evidence and settle-window rules.
    awk -F '\t' -v OFS='\t' -v settle_secs="$settle_secs" -v now_epoch="$now_epoch" '
        NR == FNR {
            open_marker[$1] = $2 + 0
            open_change[$1] = $3 + 0
            event_landed[$1] = $4 + 0
            event_unlanded[$1] = $5 + 0
            applied_code[$1] = $6 + 0
            only_plan_only[$1] = $7 + 0
            latest_epoch[$1] = $8 + 0
            unapplied_branches[$1] = $9
            next
        }
        {
            p = $0
            ub = unapplied_branches[p]
            if (open_marker[p]) {
                print p, "keep", "open_marker", ub
                next
            }
            if (open_change[p]) {
                print p, "keep", "open_change", ub
                next
            }
            if (event_unlanded[p]) {
                print p, "keep", "unlanded_approval", ub
                next
            }
            if (only_plan_only[p] && !event_landed[p] && !applied_code[p]) {
                print p, "keep", "plan_only", ub
                next
            }
            if (event_landed[p] || applied_code[p]) {
                if (settle_secs > 0 && latest_epoch[p] > 0 && (now_epoch - latest_epoch[p]) < settle_secs) {
                    print p, "keep", "settle_window", ub
                    next
                }
                if (event_landed[p]) {
                    print p, "archive", "event_backed", ub
                } else {
                    print p, "archive", "applied_change_backed", ub
                }
                next
            }
            print p, "keep", "unknown", ub
        }
    ' "$db_tsv" "$files_tmp" > "$pass1_tmp"

    # Pass 2: apply protected-path predicate (single source of truth), active
    # unmerged marker branches, Living/keep status, and `--include-git-legacy`.
    local path verdict reason branches
    : > "$stems_tmp"
    local pass2_tmp
    pass2_tmp="$(mktemp "${TMPDIR:-/tmp}/plan-archive-pass2.XXXXXX")" || {
        rm -f "$files_tmp" "$pass1_tmp" "$stems_tmp"
        return 1
    }

    while IFS=$'\t' read -r path verdict reason branches; do
        [ -n "$path" ] || continue
        if plan_archive_is_protected "$path"; then
            verdict="keep"
            reason="protected"
        elif [ "$verdict" = "archive" ]; then
            if plan_archive_has_unmerged_branch "$repo" "$ref" "$branches"; then
                verdict="keep"
                reason="open_marker"
            elif plan_archive_is_living "$repo" "$ref" "$path"; then
                verdict="keep"
                reason="living"
            fi
        elif [ "$verdict" = "keep" ] && [ "$reason" = "unknown" ]; then
            if plan_archive_has_unmerged_branch "$repo" "$ref" "$branches"; then
                reason="open_marker"
            elif plan_archive_is_living "$repo" "$ref" "$path"; then
                reason="living"
            elif [ "$include_git_legacy" = "1" ] && plan_archive_git_legacy_landed "$repo" "$ref" "$path" "$now_epoch"; then
                verdict="archive"
                reason="git_legacy"
            fi
        fi

        printf '%s\t%s\t%s\n' "$path" "$verdict" "$reason" >> "$pass2_tmp"

        case "$path" in
            docs/plans/*.md)
                # Only top-level docs/plans/<stem>.md contributes a stem.
                local base="${path#docs/plans/}"
                case "$base" in
                    */*) ;;
                    *) printf '%s\t%s\n' "${base%.md}" "$verdict" >> "$stems_tmp" ;;
                esac
                ;;
        esac
    done < "$pass1_tmp"

    # Pass 3: reconcile companion artifacts (subdirectories, -mockups/,
    # .viz.html, .layout.tsv, -visuals.html, etc.) with their longest-matching
    # parent plan stem:
    # - Never archive a companion of a kept plan, even if an earlier code apply
    #   touched the companion file.
    # - Move unknown or plan_only companions of an archived plan alongside it.
    # - Subdirectory .md files (e.g. <stem>/verification.md) reconcile with
    #   their parent; top-level .md files keep their own verdict.
    awk -F '\t' -v OFS='\t' '
        NR == FNR {
            if ($1 != "") stem_verdict[$1] = $2
            next
        }
        {
            p = $1; v = $2; r = $3
            if (r != "protected" && index(p, "docs/plans/") == 1) {
                rest = substr(p, 12)
                in_subdir = (index(rest, "/") > 0)
                is_top_md = (!in_subdir && (rest ~ /\.md$/))
                if (!is_top_md) {
                    best_s = ""
                    best_len = 0
                    for (s in stem_verdict) {
                        matched = 0
                        if (in_subdir) {
                            if (index(rest, s "/") == 1 || index(rest, s "-mockups/") == 1) matched = 1
                        } else {
                            if (index(rest, s ".") == 1 || rest == s "-visuals.html") matched = 1
                        }
                        if (matched && length(s) > best_len) {
                            best_s = s
                            best_len = length(s)
                        }
                    }
                    if (best_s != "") {
                        if (stem_verdict[best_s] == "keep") {
                            if (v == "archive") {
                                v = "keep"
                                r = "companion_kept"
                            }
                        } else if (stem_verdict[best_s] == "archive") {
                            if (v == "keep" && (r == "unknown" || r == "plan_only")) {
                                v = "archive"
                                r = "companion"
                            }
                        }
                    }
                }
            }
            print p, v, r
        }
    ' "$stems_tmp" "$pass2_tmp" > "$out_tsv"

    rm -f "$files_tmp" "$pass1_tmp" "$pass2_tmp" "$stems_tmp"
}

# plan_archive_ensure_local_ref <repo> [archive_branch]
# Synchronize refs/heads/<archive_branch> with refs/remotes/<ORIGIN_REMOTE>/<archive_branch>
# before appending: create it if absent, fast-forward if behind, keep if ahead,
# and fail closed if the two histories diverged.
plan_archive_ensure_local_ref() {
    local repo="$1" branch="${2:-$PLAN_ARCHIVE_BRANCH}"
    local local_sha remote_sha
    local_sha="$(git -C "$repo" rev-parse --verify "refs/heads/$branch" 2>/dev/null || true)"
    remote_sha="$(git -C "$repo" rev-parse --verify "refs/remotes/$ORIGIN_REMOTE/$branch" 2>/dev/null || true)"

    if [ -z "$local_sha" ]; then
        if [ -n "$remote_sha" ]; then
            git -C "$repo" update-ref "refs/heads/$branch" "$remote_sha" "0000000000000000000000000000000000000000"
        fi
        return 0
    fi

    if [ -z "$remote_sha" ] || [ "$local_sha" = "$remote_sha" ]; then
        return 0
    fi

    if git -C "$repo" merge-base --is-ancestor "$local_sha" "$remote_sha"; then
        git -C "$repo" update-ref "refs/heads/$branch" "$remote_sha" "$local_sha"
        return 0
    fi

    if git -C "$repo" merge-base --is-ancestor "$remote_sha" "$local_sha"; then
        return 0
    fi

    echo "ERROR: local $branch ($local_sha) diverged from $ORIGIN_REMOTE/$branch ($remote_sha)" >&2
    return 1
}

# plan_archive_append_commit <repo> <source_ref> <paths_file> [archive_branch]
# Append the files listed in <paths_file> (from <source_ref>) to <archive_branch>
# using a throwaway GIT_INDEX_FILE. Prints the new commit SHA.
plan_archive_append_commit() {
    local repo="$1" source_ref="$2" paths_file="$3" branch="${4:-$PLAN_ARCHIVE_BRANCH}"
    local count
    count="$(awk 'NF > 0 { c++ } END { print c + 0 }' "$paths_file")"
    if [ "$count" -eq 0 ]; then
        echo "ERROR: plan_archive_append_commit requires at least one path" >&2
        return 1
    fi

    plan_archive_ensure_local_ref "$repo" "$branch" || return 1

    local parent=""
    if git -C "$repo" rev-parse --verify "refs/heads/$branch" >/dev/null 2>&1; then
        parent="$(git -C "$repo" rev-parse --verify "refs/heads/$branch")" || return 1
    fi

    local source_sha
    source_sha="$(git -C "$repo" rev-parse --verify "$source_ref")" || return 1

    local idx tree new_commit path entry mode sha
    idx="$(mktemp "${TMPDIR:-/tmp}/plan-archive-index.XXXXXX")" || return 1
    rm -f "$idx"

    if [ -n "$parent" ]; then
        if ! GIT_INDEX_FILE="$idx" git -C "$repo" read-tree "$parent"; then
            rm -f "$idx"
            return 1
        fi
    fi

    while IFS= read -r path; do
        [ -n "$path" ] || continue
        entry="$(git -C "$repo" ls-tree "$source_sha" -- "$path")"
        if [ -z "$entry" ]; then
            echo "ERROR: $path not found on $source_ref" >&2
            rm -f "$idx"
            return 1
        fi
        mode="${entry%% *}"
        sha="${entry#* }"
        sha="${sha#* }"
        sha="${sha%%	*}"
        if ! GIT_INDEX_FILE="$idx" git -C "$repo" update-index --add --cacheinfo "$mode,$sha,$path"; then
            rm -f "$idx"
            return 1
        fi
    done < "$paths_file"

    tree="$(GIT_INDEX_FILE="$idx" git -C "$repo" write-tree)" || { rm -f "$idx"; return 1; }
    rm -f "$idx"

    local msg
    msg="$(printf 'archive: move %d landed plan file(s) from %s\n' "$count" "${source_sha:0:12}")"

    if [ -n "$parent" ]; then
        new_commit="$(printf '%s' "$msg" | git -C "$repo" commit-tree "$tree" -p "$parent")" || return 1
        git -C "$repo" update-ref "refs/heads/$branch" "$new_commit" "$parent" || return 1
    else
        new_commit="$(printf '%s' "$msg" | git -C "$repo" commit-tree "$tree")" || return 1
        git -C "$repo" update-ref "refs/heads/$branch" "$new_commit" "0000000000000000000000000000000000000000" || return 1
    fi

    printf '%s\n' "$new_commit"
}

# plan_archive_verify_archived <repo> <source_ref> <archive_commit> <paths_file>
# Verify every path in <paths_file> exists in <archive_commit> with the exact
# same blob SHA as on <source_ref>.
plan_archive_verify_archived() {
    local repo="$1" source_ref="$2" archive_commit="$3" paths_file="$4"
    local path src_sha arch_sha

    while IFS= read -r path; do
        [ -n "$path" ] || continue
        src_sha="$(git -C "$repo" rev-parse --verify "$source_ref:$path" 2>/dev/null || true)"
        arch_sha="$(git -C "$repo" rev-parse --verify "$archive_commit:$path" 2>/dev/null || true)"
        if [ -z "$src_sha" ] || [ -z "$arch_sha" ] || [ "$src_sha" != "$arch_sha" ]; then
            echo "ERROR: archive verification failed for $path (source=${src_sha:-missing}, archive=${arch_sha:-missing})" >&2
            return 1
        fi
    done < "$paths_file"
    return 0
}

# plan_archive_preflight_worktree <repo> <paths_file>
# Verify the index is clean and no target path has unstaged working-tree edits
# before mutating or pushing plans-archive.
plan_archive_preflight_worktree() {
    local repo="$1" paths_file="$2"
    if ! git -C "$repo" diff --cached --quiet; then
        echo "ERROR: index has staged changes; commit or unstage before archiving plans" >&2
        return 1
    fi

    local dirty_tmp overlap
    dirty_tmp="$(mktemp "${TMPDIR:-/tmp}/plan-archive-dirty.XXXXXX")" || return 1
    if ! git -C "$repo" -c core.quotePath=false diff --name-only -- docs/plans > "$dirty_tmp"; then
        rm -f "$dirty_tmp"
        return 1
    fi
    overlap="$(awk 'NR == FNR { dirty[$0] = 1; next } dirty[$0] { print; exit }' "$dirty_tmp" "$paths_file")"
    rm -f "$dirty_tmp"
    if [ -n "$overlap" ]; then
        echo "ERROR: working tree has unstaged edits to plan file being archived: $overlap" >&2
        return 1
    fi
    return 0
}

# plan_archive_remove_from_worktree <repo> <paths_file> <archive_commit>
# After verifying every file is present in <archive_commit>, remove them from
# the working tree and create a normal forward commit on the current branch.
plan_archive_remove_from_worktree() {
    local repo="$1" paths_file="$2" archive_commit="$3"
    local count
    count="$(awk 'NF > 0 { c++ } END { print c + 0 }' "$paths_file")"
    if [ "$count" -eq 0 ]; then
        echo "ERROR: plan_archive_remove_from_worktree requires at least one path" >&2
        return 1
    fi

    plan_archive_preflight_worktree "$repo" "$paths_file" || return 1

    plan_archive_verify_archived "$repo" HEAD "$archive_commit" "$paths_file" || return 1

    # Remove in batches to stay well under ARG_MAX even for 2,000+ files.
    local batch=() path
    while IFS= read -r path; do
        [ -n "$path" ] || continue
        batch+=("$path")
        if [ "${#batch[@]}" -ge 200 ]; then
            git -C "$repo" rm -q -- "${batch[@]}" || return 1
            batch=()
        fi
    done < "$paths_file"
    if [ "${#batch[@]}" -gt 0 ]; then
        git -C "$repo" rm -q -- "${batch[@]}" || return 1
    fi

    git -C "$repo" commit -q -m "chore(plans): archive $count landed plan file(s) to $PLAN_ARCHIVE_BRANCH" \
        -m "Archived in $PLAN_ARCHIVE_BRANCH commit $archive_commit."
}

# plan_archive_check_origin_remote <repo> [archive_branch]
# Verify $ORIGIN_REMOTE is strictly `origin` and none of its push URLs point at
# the public mirror.
plan_archive_check_origin_remote() {
    local repo="$1" branch="${2:-$PLAN_ARCHIVE_BRANCH}"
    if [ "$ORIGIN_REMOTE" != "origin" ]; then
        echo "ERROR: refusing to use non-origin remote '$ORIGIN_REMOTE' for $branch" >&2
        return 1
    fi

    local push_urls url lower_url
    push_urls="$(git -C "$repo" remote get-url --push --all "$ORIGIN_REMOTE" 2>/dev/null || true)"
    if [ -z "$push_urls" ]; then
        echo "ERROR: remote '$ORIGIN_REMOTE' is not configured" >&2
        return 1
    fi

    while IFS= read -r url; do
        [ -n "$url" ] || continue
        lower_url="$(printf '%s' "$url" | tr '[:upper:]' '[:lower:]')"
        case "$lower_url" in
            *lucidos-dev/lucidos*)
                echo "ERROR: refusing to push $branch to public mirror URL: $url" >&2
                return 1
                ;;
        esac
    done <<EOF
$push_urls
EOF
    return 0
}

# plan_archive_fetch_remote_ref <repo> [archive_branch]
# Fetch refs/heads/<archive_branch> from $ORIGIN_REMOTE if it already exists on
# the remote, without fetching tags (ADR 0029).
plan_archive_fetch_remote_ref() {
    local repo="$1" branch="${2:-$PLAN_ARCHIVE_BRANCH}"
    plan_archive_check_origin_remote "$repo" "$branch" || return 1

    local rc=0
    git -C "$repo" ls-remote --exit-code --heads "$ORIGIN_REMOTE" "$branch" >/dev/null 2>&1 || rc=$?
    if [ "$rc" -eq 0 ]; then
        git -C "$repo" fetch --no-tags -q "$ORIGIN_REMOTE" "refs/heads/$branch:refs/remotes/$ORIGIN_REMOTE/$branch" || return 1
        return 0
    fi
    if [ "$rc" -eq 2 ]; then
        return 0
    fi
    echo "ERROR: failed to query $ORIGIN_REMOTE for $branch (exit $rc)" >&2
    return 1
}

# plan_archive_rollback_local_ref <repo> <archive_branch> <new_sha> [prev_sha]
# Roll back refs/heads/<archive_branch> from <new_sha> to <prev_sha> (or delete
# it if <prev_sha> is empty) when a push fails so no stranded commit remains.
plan_archive_rollback_local_ref() {
    local repo="$1" branch="$2" new_sha="$3" prev_sha="${4:-}"
    if [ -n "$prev_sha" ]; then
        git -C "$repo" update-ref "refs/heads/$branch" "$prev_sha" "$new_sha" 2>/dev/null || true
    else
        git -C "$repo" update-ref -d "refs/heads/$branch" "$new_sha" 2>/dev/null || true
    fi
}

# plan_archive_push <repo> [archive_branch]
# Push <archive_branch> fast-forward only to $ORIGIN_REMOTE (origin).
# Refuses any non-origin remote or any URL pointing at the public mirror.
plan_archive_push() {
    local repo="$1" branch="${2:-$PLAN_ARCHIVE_BRANCH}"
    plan_archive_check_origin_remote "$repo" "$branch" || return 1

    git -C "$repo" push "$ORIGIN_REMOTE" "refs/heads/$branch:refs/heads/$branch"
}

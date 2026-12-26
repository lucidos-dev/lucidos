#!/usr/bin/env bash
set -eo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$script_dir/../.." && pwd)"
# shellcheck source=scripts/lib/e2e_github.sh
source "$script_dir/../lib/e2e_github.sh"

# The probe, lookup and settlement must read the same public mirror.
export GH_HOST=github.com

# A raw record separator cannot appear in a JSON body.
page_boundary=$'\036'

require_account() {
    : "${GH_ACCOUNT_GITHUB_COM:?Set github_account in the main check trigger config}"
    unset GH_TOKEN
    export GIT_TERMINAL_PROMPT=0
}

mirror_receives_checks() {
    local repo="$1" urls url destination probe="factory-coverage-$$" seen=""
    # shellcheck source=scripts/lib/release_tree.sh
    source "$script_dir/../lib/release_tree.sh"
    urls="$(release_mirror_push_urls "$repo" "$E2E_GITHUB_REMOTE")" || return 1
    while IFS= read -r url; do
        [ -n "$url" ] || continue
        destination="$(LC_ALL=C git -C "$repo" -c "remote.$probe.url=$url" remote -v |
            awk -v probe="$probe" '$1 == probe && $NF == "(push)" { print $2 }')" || return 1
        destination="${destination%/}"
        case "${destination%.git}" in
            "https://github.com/$E2E_GITHUB_REPO" | "git@github.com:$E2E_GITHUB_REPO" | \
                "ssh://git@github.com/$E2E_GITHUB_REPO" | "ssh://git@github.com:22/$E2E_GITHUB_REPO" | \
                "ssh://git@ssh.github.com:443/$E2E_GITHUB_REPO")
                seen=1 ;;
            *) return 1 ;;
        esac
    done <<<"$urls"
    [ -n "$seen" ]
}

preflight_refuse() {
    printf 'reason: %s\n%s\n' "$1" "$2" >&2
    exit 1
}

coverage_http() {
    LC_ALL=C awk -v output="$1" -v page_boundary="$page_boundary" '
        { sub(/\r$/, "") }
        /^HTTP\/[0-9.]+ [0-9][0-9][0-9]([[:space:]]|$)/ {
            status = $2; in_headers = 1; limited = 0
            if (status != 200) failure = status
            if (output == "pages") printf "%s", page_boundary
            next
        }
        in_headers {
            if ($0 == "") in_headers = 0
            header = tolower($0)
            if (header ~ /^x-ratelimit-remaining:[[:space:]]*0[[:space:]]*$/ ||
                header ~ /^retry-after:[[:space:]]*[^[:space:]]/) limited = 1
            next
        }
        status {
            if (tolower($0) ~ /rate limit exceeded|secondary rate limit/) limited = 1
            if (output != "status") print
        }
        END {
            if (output != "status") exit
            if (status == 403 && limited) print 429
            else if (failure) print failure
            else if (!in_headers) print status
        }
    '
}

coverage_api() {
    local endpoint="$1" response status output=body rc=0
    shift
    [[ "${1:-}" != --paginate ]] || output=pages
    response="$(gh api "$endpoint" --include "$@" 2>/dev/null)" || rc=$?
    status="$(coverage_http status <<<"$response")"
    case "$status" in
        429) preflight_refuse github-rate-limited 'GitHub rate-limited the main check probe.' ;;
        401 | 403 | 404) preflight_refuse workflow-access-denied 'GitHub denied read access for the main check probe.' ;;
        200) [ "$rc" = 0 ] || preflight_refuse github-api-unavailable 'The GitHub API request did not complete.' ;;
        *) preflight_refuse github-api-unavailable 'The GitHub API did not return a usable response.' ;;
    esac
    coverage_http "$output" <<<"$response"
}

check_branch_rulesets() {
    local endpoint="repos/$E2E_GITHUB_REPO/rulesets" pages active id target detail
    pages="$(coverage_api "$endpoint?includes_parents=true" --paginate)" || exit 1
    if ! active="$(jq -eRrs --arg page_boundary "$page_boundary" '
        def summary:
            (.id | type == "number" and . > 0 and . == floor) and
            (.target | IN("branch", "tag", "push")) and
            (.enforcement | IN("active", "disabled", "evaluate"));
        split($page_boundary)[1:] | map(fromjson) |
        if length > 0 and all(.[]; type == "array" and all(.[]; summary)) then
            [.[][] | select(.enforcement == "active" and .target != "tag") | [.id, .target] | @tsv]
            | unique | join("\n")
        else error("unreadable rulesets") end
    ' 2>/dev/null <<<"$pages")"; then
        preflight_refuse branch-rules-restrict 'Could not verify the branch ruleset list.'
    fi
    while IFS=$'\t' read -r id target; do
        [ -n "$id" ] || continue
        detail="$(coverage_api "$endpoint/$id")" || exit 1
        if ! jq -es --argjson id "$id" --arg target "$target" \
            --arg namespace "refs/heads/$E2E_GITHUB_BRANCH_PREFIX" -f "$script_dir/coverage-rules.jq" \
            >/dev/null 2>&1 <<<"$detail"; then
            preflight_refuse branch-rules-restrict 'An active ruleset could restrict a main check push.'
        fi
    done <<<"$active"
}

case "$1" in
    reserve)
        e2e_github_branch "$(e2e_github_run_id)"
        ;;
    preflight)
        preflight_repo="${2:-$root}"
        if [[ -z "${GH_ACCOUNT_GITHUB_COM:-}" ]]; then
            preflight_refuse github-token-unavailable 'Set github_account in the main check trigger config.'
        fi
        if ! reason="$(e2e_github_unavailable_reason "$preflight_repo" refs/heads/main 2>/dev/null)" || [[ -n "$reason" ]]; then
            preflight_refuse github-unavailable 'GitHub mode lacks a local prerequisite.'
        fi
        if ! mirror_receives_checks "$preflight_repo" >/dev/null 2>&1; then
            preflight_refuse mirror-destination-mismatch 'The mirror remote does not push to the main check workflow repository.'
        fi
        if ! main_check_git_credentials >/dev/null 2>&1; then
            preflight_refuse github-token-unavailable 'Could not fetch the configured GitHub token.'
        fi
        workflow_endpoint="repos/$E2E_GITHUB_REPO/actions/workflows/$E2E_GITHUB_WORKFLOW"
        workflow="$(coverage_api "$workflow_endpoint")" || exit 1
        if ! jq -es 'length == 1 and .[0].state == "active"' >/dev/null 2>&1 <<<"$workflow"; then
            preflight_refuse workflow-inactive 'The named GitHub account could not verify an active main check workflow.'
        fi
        runs="$(coverage_api "$workflow_endpoint/runs?per_page=1")" || exit 1
        if ! jq -es 'length == 1 and (.[0].workflow_runs | type == "array")' >/dev/null 2>&1 <<<"$runs"; then
            preflight_refuse runs-unreadable 'The main check workflow run list was unreadable.'
        fi
        check_branch_rulesets
        probe_branch="$(e2e_github_branch "$(e2e_github_run_id)")"
        if ! _release_mirror_push "$preflight_repo" "$E2E_GITHUB_REMOTE" \
            --dry-run --no-verify -- "refs/heads/main:refs/heads/$probe_branch" >/dev/null 2>&1; then
            preflight_refuse git-push-refused 'Git could not authenticate a push to the main check workflow repository.'
        fi
        printf 'verified\n'
        ;;
    dispatch)
        require_account
        log="$(mktemp)"
        trap 'rm -f "$log"' EXIT
        "$root/scripts/e2e-github.sh" main-check --commit "$2" --dispatch-only --branch "$3" >"$log" 2>&1 || {
            # Never forward scan matches, paths or credential diagnostics.
            case "$?" in
                "$E2E_GITHUB_SCAN_EXIT") echo refused:private-data ;;
                "$E2E_GITHUB_PRE_PUSH_EXIT") echo refused:preflight ;;
                *)
                    echo "Dispatch outcome unknown. Factory will look up the reserved run." >&2
                    exit 1 ;;
            esac
            exit 0
        }
        awk -v mark="$E2E_GITHUB_LINKED_MARK" -v branch="$3" '
            index($0, mark) == 1 && $NF == branch {print $(NF - 1)}
        ' "$log"
        ;;
    lookup)
        require_account
        if ! id="$(e2e_github_lookup_run "$2" 2>/dev/null)"; then
            echo "Could not look up the reserved GitHub run." >&2
            exit 1
        fi
        if [[ "$id" =~ ^[0-9]+$ ]]; then
            e2e_github_run_url "$id"
        fi
        ;;
    settle)
        require_account
        exec bash "$script_dir/../lib/main-check-read-run.sh" "$2" "$3" "$4" "$5"
        ;;
    cleanup)
        require_account
        e2e_github_is_run_branch "$2"
        # shellcheck source=scripts/lib/release_tree.sh
        source "$script_dir/../lib/release_tree.sh"
        refs="$(release_mirror_ls_remote "$root" "$E2E_GITHUB_REMOTE" "refs/heads/$2")"
        if [[ -n "$refs" ]]; then
            e2e_github_delete_branch "$root" "$2"
        fi
        ;;
    *)
        echo "Unknown main check GitHub operation." >&2
        exit 2
        ;;
esac

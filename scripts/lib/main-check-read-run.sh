#!/usr/bin/env bash

set -eo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/lib/main_check.sh
source "$script_dir/main_check.sh"
# shellcheck source=scripts/lib/e2e.sh
source "$script_dir/e2e.sh"

workflow_path=".github/workflows/$E2E_GITHUB_WORKFLOW"
if [[ "$1" == --workflow ]]; then
    jq -cn --arg repo "$E2E_GITHUB_REPO" --arg path "$workflow_path" \
        --arg branch_prefix "$E2E_GITHUB_BRANCH_PREFIX" \
        --arg run_base "$(e2e_github_run_url '')" \
        '{repo: $repo, path: $path, branch_prefix: $branch_prefix, run_base: $run_base}'
    exit 0
fi

run_url="$1"
run_id="${run_url##*/}"
branch="$2"
output="$3"
source_commit="${4:-}"
if [[ ! "$run_id" =~ ^[0-9]+$ || "$run_url" != "$(e2e_github_run_url "$run_id")" || "$branch" != "$E2E_GITHUB_BRANCH_PREFIX"* ]]; then
    echo "Main check reader received an invalid run link." >&2
    exit 1
fi
if [[ -n "$source_commit" ]] && ! e2e_github_is_run_branch "$branch"; then
    echo "Main check reader received an invalid Factory branch." >&2
    exit 1
fi
: "${GH_ACCOUNT_GITHUB_COM:?Set GH_ACCOUNT_GITHUB_COM for the main check reader}"

endpoint="repos/$E2E_GITHUB_REPO/actions/runs/$run_id"
# GitHub CLI diagnostics can contain signed artifact URLs.
main_check_github_api() (
    local failure="$1" diagnostics response hint='' http_status='\(HTTP ([45][0-9][0-9])\)'
    shift
    diagnostics="$(mktemp)" || return 1
    trap 'rm -f -- "$diagnostics"' EXIT
    if response="$(e2e_github_gh api "$@" 2>"$diagnostics")"; then
        printf '%s\n' "$response"
        return
    fi
    if [[ $(<"$diagnostics") =~ $http_status ]]; then
        hint=" (HTTP ${BASH_REMATCH[1]})"
    fi
    printf 'Main check reader could not %s%s.\n' "$failure" "$hint" >&2
    return 1
)

run="$(main_check_github_api 'read workflow run metadata' "$endpoint")"
if ! jq -e --arg branch "$branch" --arg repo "$E2E_GITHUB_REPO" --arg path "$workflow_path" '
    .head_branch == $branch and .repository.full_name == $repo and
    .head_repository.full_name == $repo and .event == "push" and
    .path == $path
' <<<"$run" >/dev/null; then
    echo "Main check reader could not verify the workflow run identity." >&2
    exit 1
fi

status="$(jq -er '.status | strings | select(length > 0)' <<<"$run")"
if [[ "$status" != completed ]]; then
    printf '%s\n' 'main-check pending'
    exit 0
fi

conclusion="$(jq -r '.conclusion' <<<"$run")"
case "$conclusion" in
    success|failure|cancelled|timed_out|action_required|neutral|skipped|stale|startup_failure) ;;
    *)
        echo "Main check reader saw an unrecognized workflow conclusion." >&2
        exit 1
        ;;
esac

report="$output/report.log"
rc=0
artifact_status=downloaded
if e2e_github_download "$run_id" "$output" >/dev/null 2>&1; then
    if [[ -s "$output/e2e-plan/entries" ]]; then
        e2e_github_report "$output" >"$report" 2>&1 || rc=$?
    else
        artifact_status=unavailable
        unavailable_summary='The shard plan is missing or empty.'
    fi
else
    available="$(main_check_github_api 'check artifact availability' "$endpoint/artifacts" --paginate --jq '
        .artifacts[] | select(.expired == false) |
        select(.name == "e2e-plan" or (.name | startswith("e2e-out-"))) | .id
    ')"
    if [[ -n "$available" ]]; then
        artifact_status=retry
    else
        artifact_status=unavailable
        unavailable_summary='No shard artifacts remain for the run.'
    fi
fi

if [[ -n "$source_commit" && "$artifact_status" != retry ]]; then
    jobs="$(main_check_github_api 'read workflow jobs' "$endpoint/attempts/$(jq -er '.run_attempt | numbers' <<<"$run")/jobs" \
        --paginate --slurp)"
    state="$(jq -ce --argjson pages "$jobs" '. + {jobs: [$pages[].jobs[]]}' <<<"$run")"
fi

latest="$(main_check_github_api 'recheck the workflow attempt' "$endpoint" --jq '[.status, .run_attempt] | @tsv')"
if [[ "$latest" != "$(jq -r '[.status, .run_attempt] | @tsv' <<<"$run")" ]]; then
    echo "Main check reader saw a new attempt while reading the report." >&2
    exit 1
fi

if [[ -n "$source_commit" && "$artifact_status" != retry ]]; then
    downloaded=
    if [[ "$artifact_status" == downloaded ]]; then
        downloaded=1
    else
        rc="$E2E_GITHUB_NO_VERDICT_EXIT"
    fi
    LUCIDOS_E2E_TIMINGS_ONCE=1 e2e_github_record_settlement "$script_dir/../.." "$output" "$run_id" main-check \
        "$source_commit" "$(e2e_github_branch_started "$branch")" "$rc" "$state" "$downloaded" >&2
fi

case "$artifact_status" in
    retry) printf '%s\n' 'main-check artifact download retry' ;;
    unavailable)
        printf '%s{"verdict": "unavailable", "summary": "%s"}\n' \
            "$MAIN_CHECK_VERDICT_PREFIX" "$unavailable_summary"
        ;;
    downloaded) main_check_verdict_line "$(main_check_verdict "$rc")" "$rc" "$report" ;;
esac

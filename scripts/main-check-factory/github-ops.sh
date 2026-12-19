#!/usr/bin/env bash
set -eo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$script_dir/../.." && pwd)"
# shellcheck source=scripts/lib/e2e_github.sh
source "$script_dir/../lib/e2e_github.sh"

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

case "$1" in
    reserve)
        e2e_github_branch "$(e2e_github_run_id)"
        ;;
    preflight)
        require_account
        reason="$(e2e_github_unavailable_reason "${2:-$root}" refs/heads/main)"
        if [[ -n "$reason" ]]; then
            printf '%s\n' "$reason" >&2
            exit 1
        fi
        if ! mirror_receives_checks "${2:-$root}"; then
            echo "The mirror remote does not push to the main check workflow repository." >&2
            exit 1
        fi
        if [[ "$(e2e_github_gh api "repos/$E2E_GITHUB_REPO" --jq '.permissions.push' 2>/dev/null)" != true ]]; then
            echo "The named GitHub account needs push access to the workflow repository." >&2
            exit 1
        fi
        if [[ "$(e2e_github_gh api "repos/$E2E_GITHUB_REPO/actions/workflows/$E2E_GITHUB_WORKFLOW" --jq '.state' 2>/dev/null)" != active ]]; then
            echo "The named GitHub account could not verify an active main check workflow." >&2
            exit 1
        fi
        probe_branch="$(e2e_github_branch "$(e2e_github_run_id)")"
        if ! _release_mirror_push "${2:-$root}" "$E2E_GITHUB_REMOTE" \
            --dry-run --no-verify -- "refs/heads/main:refs/heads/$probe_branch" >/dev/null 2>&1; then
            echo "Git could not authenticate a push to the main check workflow repository." >&2
            exit 1
        fi
        ;;
    dispatch)
        require_account
        log="$(mktemp)"
        trap 'rm -f "$log"' EXIT
        if ! "$root/scripts/e2e-github.sh" main-check --commit "$2" --dispatch-only --branch "$3" >"$log" 2>&1; then
            cat "$log" >&2
            exit 1
        fi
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

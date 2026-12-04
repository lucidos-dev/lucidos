//! `POST /api/v1/review/spawn` — fan out read-only review sub-threads across
//! installed and servable coding-agent families with `wake-when-all-done`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, OnceLock, Weak};

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::api::review_policy::{
    classify_diff_tier, collect_diff_stats, is_whitespace_only_diff, parse_cycle_outcomes,
    reassess_delta_round, DeltaDecision,
};
use crate::api::{ApiError, AppState};
use crate::core::repositories::RepositoryStore;
use crate::engine::git_ops::main_worktree;
use crate::engine::review_verdict::REVIEW_FINDINGS_SCHEMA_JSON;
use crate::engine::thread_events::{ActorMode, MessageOrigin, ReviewRange, WakeMode};
use crate::engine::thread_queue::ThreadQueueRequest;
use crate::runtime::agent_runtime::CodingAgent;
use crate::runtime::review_roster::{
    resolve_review_roster, ReviewAuthor, ReviewScope, ReviewTier, UnavailableReviewFamily,
};

pub(crate) const DEFAULT_MAX_REVIEW_ROUNDS: u32 = 6;

/// Serializes review admission and queueing per parent thread so concurrent
/// `POST /review/spawn` calls cannot race past the round cap or share a
/// duplicate `#N` round number. Uses weak references so dropped locks are
/// reclaimed without growing unboundedly on invalid or one-off UUIDs.
fn parent_spawn_lock(parent_thread_id: Uuid) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: OnceLock<StdMutex<HashMap<Uuid, Weak<tokio::sync::Mutex<()>>>>> = OnceLock::new();
    let map = LOCKS.get_or_init(|| StdMutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    guard.retain(|_, weak| weak.strong_count() > 0);
    if let Some(existing) = guard.get(&parent_thread_id).and_then(Weak::upgrade) {
        return existing;
    }
    let lock = Arc::new(tokio::sync::Mutex::new(()));
    guard.insert(parent_thread_id, Arc::downgrade(&lock));
    lock
}

pub(super) fn router() -> Router<AppState> {
    Router::new().route("/review/spawn", post(spawn_review_threads))
}

#[derive(Debug, Deserialize)]
pub(crate) struct ReviewSpawnRequest {
    pub parent_thread_id: String,
    pub base: String,
    #[serde(default)]
    pub head: Option<String>,
    #[serde(default)]
    pub repo_id: Option<String>,
    #[serde(default)]
    pub folder: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub families: Option<Vec<CodingAgent>>,
    #[serde(default)]
    pub scope: Option<ReviewScope>,
    /// Optional upward-only review tier override (`light`, `standard`, `deep`).
    /// The engine computes a deterministic floor and takes `floor.max(tier)`.
    #[serde(default)]
    pub tier: Option<ReviewTier>,
    #[serde(default)]
    pub max_rounds: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SpawnedReviewThread {
    pub thread_id: Uuid,
    pub coding_agent: CodingAgent,
    pub agent_id: String,
    pub display_name: String,
    pub title: String,
    pub model: String,
    pub effort: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ReviewSpawnResponse {
    pub parent_thread_id: Uuid,
    pub base_sha: String,
    pub head_sha: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
    pub tier: ReviewTier,
    pub tier_reason: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub skipped: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_reason: Option<String>,
    pub spawned: Vec<SpawnedReviewThread>,
    pub unavailable: Vec<UnavailableReviewFamily>,
}

pub(crate) fn default_review_prompt(base_sha: &str, head_sha: &str) -> String {
    format!(
        "Review the git diff `{base_sha}...{head_sha}` in this repository.\n\n\
         1. Run `git -c core.quotePath=false diff --no-renames --name-only {base_sha}...{head_sha} --` \
            to list every changed file. Then inspect the patch with \
            `git diff --no-ext-diff --no-textconv {base_sha}...{head_sha} --` and directly read the surrounding code.\n\
         2. This is a read-only review. Do not edit files, run repository scripts, or ask for approval. \
            If the repository defines a code-review skill (such as `.agents/skills/code-review/SKILL.md` \
            or `.claude/skills/code-review/SKILL.md`), use its review criteria without running its workflow.\n\
         3. Focus on real correctness, security, data-loss, concurrency, and contract bugs.\n\
         4. If the `submit_review_verdict` tool is available, call it once with your final verdict \
            matching this schema and stop. Otherwise end with ONLY a valid JSON object matching this \
            schema (no markdown fences or extra prose outside the JSON):\n\n\
         {REVIEW_FINDINGS_SCHEMA_JSON}"
    )
}

pub(crate) fn delta_review_prompt(base_sha: &str, head_sha: &str) -> String {
    format!(
        "Verify the fix delta `{base_sha}...{head_sha}` in this repository.\n\n\
         1. Run `git -c core.quotePath=false diff --no-renames --name-only {base_sha}...{head_sha} --` \
            to list every changed file. Then inspect the patch with \
            `git diff --no-ext-diff --no-textconv {base_sha}...{head_sha} --` and directly read the surrounding code.\n\
         2. This is a read-only verify-only delta pass. Do not edit files, run repository scripts, \
            or ask for approval.\n\
         3. Report ONLY regressions, broken contracts, or incomplete fixes introduced by the changed lines \
            in `{base_sha}...{head_sha}`. Do NOT flag pre-existing issues outside this delta, style nitpicks, \
            or speculative edge cases. If the delta cleanly fixes its target without introducing new bugs, \
            return an empty findings array.\n\
         4. If the `submit_review_verdict` tool is available, call it once with your final verdict \
            matching this schema and stop. Otherwise end with ONLY a valid JSON object matching this \
            schema (no markdown fences or extra prose outside the JSON):\n\n\
         {REVIEW_FINDINGS_SCHEMA_JSON}"
    )
}

fn format_review_round_title(base_title: &str, round: u32) -> String {
    if let Some(rest) = base_title.strip_prefix("Review ") {
        format!("Review #{round} {rest}")
    } else {
        format!("{base_title} #{round}")
    }
}

fn is_app_folder_path(workspace_path: &Path, candidate: &Path) -> bool {
    let apps_root = workspace_path.join("data").join("apps");
    let canonical_apps = std::fs::canonicalize(&apps_root).unwrap_or(apps_root);
    let canonical_candidate =
        std::fs::canonicalize(candidate).unwrap_or_else(|_| candidate.to_path_buf());
    canonical_candidate.starts_with(&canonical_apps)
}

async fn resolve_commit_sha(repo_root: &Path, rev: &str) -> Result<String, String> {
    let trimmed = rev.trim();
    if trimmed.is_empty() {
        return Err("Commit ref must not be empty.".to_string());
    }
    if trimmed.starts_with('-') {
        return Err(format!(
            "Invalid commit ref '{trimmed}': must not start with '-'."
        ));
    }
    let spec = format!("{trimmed}^{{commit}}");
    let output = crate::core::git::git_cmd(&["rev-parse", "--verify", &spec], repo_root)
        .await
        .map_err(|e| format!("git rev-parse failed: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "Could not resolve commit '{trimmed}' in {}: {}",
            repo_root.display(),
            stderr.trim()
        ));
    }
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if sha.is_empty() {
        return Err(format!("git rev-parse returned empty SHA for '{trimmed}'"));
    }
    Ok(sha)
}

async fn lookup_registered_repo(
    pool: &sqlx::PgPool,
    raw: &str,
) -> Result<Option<crate::core::repositories::Repository>, ApiError> {
    let result = if let Ok(uuid) = Uuid::parse_str(raw) {
        RepositoryStore::get(pool, uuid).await
    } else {
        RepositoryStore::get_by_name(pool, raw).await
    };
    result.map_err(|e| ApiError::internal(format!("Repository lookup failed: {e}")))
}

async fn resolve_review_repo(
    state: &AppState,
    requested_repo_id: Option<&str>,
    parent_cc_repo_id: Option<&str>,
) -> Result<(Option<String>, PathBuf), ApiError> {
    let pool = state.engine.pool();
    let workspace_path = state.engine.workspace_path();

    let repo = if let Some(raw) = requested_repo_id.map(str::trim).filter(|s| !s.is_empty()) {
        let Some(found) = lookup_registered_repo(pool, raw).await? else {
            return Err(ApiError::bad_request(format!(
                "Repository '{raw}' is not registered."
            )));
        };
        Some(found)
    } else if let Some(raw) = parent_cc_repo_id.map(str::trim).filter(|s| !s.is_empty()) {
        let Some(found) = lookup_registered_repo(pool, raw).await? else {
            return Err(ApiError::bad_request(format!(
                "Parent thread repository '{raw}' is not registered."
            )));
        };
        Some(found)
    } else {
        RepositoryStore::get_by_name(pool, "lucidos")
            .await
            .map_err(|e| ApiError::internal(format!("Repository lookup failed: {e}")))?
    };

    let (repo_id, repo_root) = if let Some(repo) = repo {
        (Some(repo.id.to_string()), PathBuf::from(&repo.path))
    } else if crate::paths::has_lucidos_source() {
        (None, main_worktree().await)
    } else {
        return Err(ApiError::bad_request(
            "No registered git repository found for review. Pass `repo_id` for a registered repository.",
        ));
    };

    if !repo_root.exists() {
        return Err(ApiError::bad_request(format!(
            "Repository path does not exist: {}",
            repo_root.display()
        )));
    }
    if is_app_folder_path(workspace_path, &repo_root) {
        return Err(ApiError::bad_request(
            "App folders under data/apps/ have no repository commit range and cannot spawn review sub-threads.",
        ));
    }

    Ok((repo_id, repo_root))
}

async fn spawn_review_threads(
    State(state): State<AppState>,
    Json(request): Json<ReviewSpawnRequest>,
) -> Result<Json<ReviewSpawnResponse>, ApiError> {
    Box::pin(spawn_review_threads_inner(state, request)).await
}

async fn spawn_review_threads_inner(
    state: AppState,
    request: ReviewSpawnRequest,
) -> Result<Json<ReviewSpawnResponse>, ApiError> {
    if request
        .folder
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty())
    {
        return Err(ApiError::bad_request(
            "Review sub-threads target a registered git repository, not a sparse folder.",
        ));
    }

    let scope = request.scope.unwrap_or(ReviewScope::Full);
    let max_rounds = match request.max_rounds {
        Some(0) => {
            return Err(ApiError::bad_request("max_rounds must be at least 1."));
        }
        Some(n) => n,
        None => DEFAULT_MAX_REVIEW_ROUNDS,
    };

    let parent_thread_id = Uuid::parse_str(request.parent_thread_id.trim())
        .map_err(|_| ApiError::bad_request("parent_thread_id must be a valid UUID."))?;

    let spawn_lock = parent_spawn_lock(parent_thread_id);
    let _spawn_guard = spawn_lock.lock().await;

    type ParentThreadRow = (Option<String>, Option<String>, bool, Option<String>);
    let parent_row: Option<ParentThreadRow> = sqlx::query_as(
        "SELECT cc_repo_id, coding_agent_kind, coding_agent_review, coding_agent \
         FROM thread_summaries WHERE thread_id = $1",
    )
    .bind(parent_thread_id)
    .fetch_optional(state.engine.pool())
    .await
    .map_err(|e| ApiError::internal(format!("Failed to inspect parent thread: {e}")))?;

    let Some((parent_cc_repo_id, parent_kind, parent_is_review, parent_coding_agent)) = parent_row
    else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            format!("Parent thread {parent_thread_id} not found."),
        ));
    };

    if parent_is_review {
        return Err(ApiError::bad_request(
            "A review sub-thread cannot spawn nested review sub-threads.",
        ));
    }

    if parent_kind.as_deref() == Some("app") && request.repo_id.is_none() {
        return Err(ApiError::bad_request(
            "App coding-agent threads target a sparse data/apps/<id> folder and cannot spawn repository review sub-threads.",
        ));
    }

    let parent_agent = parent_coding_agent
        .as_deref()
        .and_then(|s| s.parse::<CodingAgent>().ok());

    let (resolved_repo_id, repo_root) = resolve_review_repo(
        &state,
        request.repo_id.as_deref(),
        parent_cc_repo_id.as_deref(),
    )
    .await?;

    let base_ref = request.base.trim().to_string();
    let head_ref = request
        .head
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("HEAD")
        .to_string();

    let base_sha = resolve_commit_sha(&repo_root, &base_ref)
        .await
        .map_err(ApiError::bad_request)?;
    let head_sha = resolve_commit_sha(&repo_root, &head_ref)
        .await
        .map_err(ApiError::bad_request)?;

    let diff_stats = collect_diff_stats(&repo_root, &base_sha, &head_sha).await;
    let explicit_override = request.tier.is_some()
        || request
            .families
            .as_ref()
            .is_some_and(|families| !families.is_empty());

    let (floor_tier, preferred_family, floor_reason) = match scope {
        ReviewScope::Full => match &diff_stats {
            Ok(stats) => {
                let (tier, reason) = classify_diff_tier(stats);
                (tier, None, reason)
            }
            Err(_) => (
                ReviewTier::Standard,
                None,
                "diff stats unavailable; defaulting to standard".to_string(),
            ),
        },
        ReviewScope::Delta => {
            let prior_rows = crate::core::store::review::cycle_review_outcomes(
                state.engine.pool(),
                parent_thread_id,
            )
            .await
            .map_err(|e| {
                ApiError::internal(format!("Failed to inspect prior review verdicts: {e}"))
            })?;
            let prior = parse_cycle_outcomes(&prior_rows);
            let whitespace_only = if diff_stats.is_ok() {
                is_whitespace_only_diff(&repo_root, &base_sha, &head_sha).await
            } else {
                false
            };
            match reassess_delta_round(
                &base_sha,
                diff_stats.as_deref().ok(),
                whitespace_only,
                &prior,
                parent_agent,
                explicit_override,
            ) {
                DeltaDecision::Skip { reason } => {
                    return Ok(Json(ReviewSpawnResponse {
                        parent_thread_id,
                        base_sha,
                        head_sha,
                        repo_id: resolved_repo_id,
                        tier: ReviewTier::Light,
                        tier_reason: reason.clone(),
                        skipped: true,
                        skip_reason: Some(reason),
                        spawned: Vec::new(),
                        unavailable: Vec::new(),
                    }));
                }
                DeltaDecision::Run {
                    tier,
                    preferred_family,
                    reason,
                } => (tier, preferred_family, reason),
            }
        }
    };

    let rounds_in_cycle = crate::core::store::review::review_rounds_in_current_cycle(
        state.engine.pool(),
        parent_thread_id,
    )
    .await
    .map_err(|e| ApiError::internal(format!("Failed to count review rounds: {e}")))?;
    if rounds_in_cycle >= max_rounds {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            format!(
                "Review round limit reached ({rounds_in_cycle}/{max_rounds} rounds in the current \
                 hardening cycle). Escalate to the user or pass `max_rounds` to explicitly \
                 extend the limit."
            ),
        ));
    }

    let effective_tier = request
        .tier
        .map_or(floor_tier, |requested| floor_tier.max(requested));
    let tier_reason = if effective_tier > floor_tier {
        format!(
            "{floor_reason} (escalated to {} by caller)",
            effective_tier.as_str()
        )
    } else {
        floor_reason
    };

    let parent_model: Option<String> = sqlx::query_scalar::<_, Option<String>>(
        "SELECT payload->>'model' FROM events \
         WHERE thread_id = $1 \
           AND ( \
             (event_type = 'ContextCaptured' AND payload->>'channel' = 'claude_code') \
             OR event_type = 'MessageReceived' \
           ) \
           AND payload->>'model' IS NOT NULL \
         ORDER BY (event_type = 'ContextCaptured') DESC, sequence DESC LIMIT 1",
    )
    .bind(parent_thread_id)
    .fetch_optional(state.engine.pool())
    .await
    .map_err(|e| ApiError::internal(format!("Failed to inspect parent thread model: {e}")))?
    .flatten();

    let roster = Box::pin(resolve_review_roster(
        state.engine.pool(),
        state.engine.agent_registry(),
        &state.engine.model_routes(),
        request.families.as_deref(),
        effective_tier,
        ReviewAuthor {
            agent: parent_agent,
            model: parent_model.as_deref(),
        },
        preferred_family,
    ))
    .await;

    let prompt = request
        .prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| match scope {
            ReviewScope::Full => default_review_prompt(&base_sha, &head_sha),
            ReviewScope::Delta => delta_review_prompt(&base_sha, &head_sha),
        });

    let review_range = ReviewRange {
        base_sha: base_sha.clone(),
        head_sha: head_sha.clone(),
    };
    let round =
        crate::core::store::review::next_review_round(state.engine.pool(), parent_thread_id)
            .await
            .map_err(|e| ApiError::internal(format!("Failed to determine review round: {e}")))?;

    let mut spawned = Vec::with_capacity(roster.available.len());
    for entry in roster.available {
        let child_thread_id = Uuid::new_v4();
        let event_id = Uuid::new_v4().to_string();
        let title = format_review_round_title(&entry.thread_title, round);
        let origin = MessageOrigin::Api {
            user_agent: None,
            mode: ActorMode::Agent,
            source_thread_id: Some(parent_thread_id),
            emitting_trigger_id: None,
        };
        let queue_request = ThreadQueueRequest::AgentChat {
            hook_args: Default::default(),
            user_addressing: None,
            depth: 0,
            message: prompt.clone(),
            thread_id: child_thread_id,
            event_id: Some(event_id),
            image_hashes: Vec::new(),
            device_id: None,
            app_context: None,
            file_context: None,
            url_context: None,
            conflict_change_id: None,
            model: None,
            reasoning_effort: Some(entry.effort.clone()),
            provider: None,
            use_coding_agent: Some(true),
            repo_id: resolved_repo_id.clone(),
            cc_model: Some(entry.model.clone()),
            coding_agent: Some(entry.coding_agent),
            title: Some(title.clone()),
            mode: ActorMode::Agent,
            origin: Some(origin.clone()),
            parent_thread_id: Some(parent_thread_id),
            spawning_event_id: None,
            wake_mode: Some(WakeMode::WakeWhenAllDone),
            app_id: None,
            integrated: false,
            review: Some(Box::new(review_range.clone())),
            spawning_trigger_id: None,
        };
        let _outcome = Box::pin(
            state
                .engine
                .thread_queue
                .submit(queue_request, Some(origin)),
        )
        .await;
        spawned.push(SpawnedReviewThread {
            thread_id: child_thread_id,
            coding_agent: entry.coding_agent,
            agent_id: entry.agent_id,
            display_name: entry.display_name,
            title,
            model: entry.model,
            effort: entry.effort,
        });
    }

    Ok(Json(ReviewSpawnResponse {
        parent_thread_id,
        base_sha,
        head_sha,
        repo_id: resolved_repo_id,
        tier: effective_tier,
        tier_reason,
        skipped: false,
        skip_reason: None,
        spawned,
        unavailable: roster.unavailable,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn init_temp_repo() -> (tempfile::TempDir, String, String) {
        let dir = tempfile::tempdir().expect("tempdir");
        git(dir.path(), &["init", "-b", "main"]);
        git(dir.path(), &["config", "user.email", "test@example.com"]);
        git(dir.path(), &["config", "user.name", "Test"]);
        std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        git(dir.path(), &["add", "a.txt"]);
        git(dir.path(), &["commit", "-m", "base"]);
        let base = git(dir.path(), &["rev-parse", "HEAD"]);
        std::fs::write(dir.path().join("a.txt"), "two\n").unwrap();
        git(dir.path(), &["add", "a.txt"]);
        git(dir.path(), &["commit", "-m", "head"]);
        let head = git(dir.path(), &["rev-parse", "HEAD"]);
        (dir, base, head)
    }

    #[test]
    fn format_review_round_title_inserts_round_number() {
        assert_eq!(
            format_review_round_title("Review (Claude)", 1),
            "Review #1 (Claude)"
        );
        assert_eq!(
            format_review_round_title("Review (Codex)", 2),
            "Review #2 (Codex)"
        );
        assert_eq!(
            format_review_round_title("Review (Pi)", 3),
            "Review #3 (Pi)"
        );
        assert_eq!(
            format_review_round_title("Audit (Custom)", 2),
            "Audit (Custom) #2"
        );
    }

    #[tokio::test]
    async fn next_review_round_counts_projected_and_queued_rounds_per_parent() {
        let (pool, db) = crate::test_support::setup_test_db().await;
        let parent = Uuid::new_v4();
        let other_parent = Uuid::new_v4();
        let base = "a".repeat(40);
        let head = "b".repeat(40);
        assert_eq!(
            crate::core::store::review::next_review_round(&pool, parent)
                .await
                .unwrap(),
            1
        );
        // Round 1 projected across two families, plus a non-review child and another parent.
        let claude_r1 = Uuid::new_v4();
        let pi_r1 = Uuid::new_v4();
        for (child, parent_id, review, agent) in [
            (claude_r1, parent, true, "claude-code"),
            (pi_r1, parent, true, "pi"),
            (Uuid::new_v4(), parent, false, "claude-code"),
            (Uuid::new_v4(), other_parent, true, "claude-code"),
        ] {
            sqlx::query(
                "INSERT INTO thread_summaries \
                 (thread_id, parent_thread_id, coding_agent_review, review_base_sha, review_head_sha, coding_agent) \
                 VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(child)
            .bind(parent_id)
            .bind(review)
            .bind(review.then_some(base.as_str()))
            .bind(review.then_some(head.as_str()))
            .bind(agent)
            .execute(&pool)
            .await
            .unwrap();
        }
        assert_eq!(
            crate::core::store::review::next_review_round(&pool, parent)
                .await
                .unwrap(),
            2
        );
        // Deduplicates the same thread_id across thread_summaries and thread_queue,
        // while a new queued review thread for Round 2 advances the next round to 3.
        sqlx::query(
            "INSERT INTO thread_queue (id, kind, thread_id, request) VALUES ($1, 'coding-agent', $2, $3)",
        )
        .bind(Uuid::new_v4())
        .bind(claude_r1)
        .bind(serde_json::json!({
            "type": "AgentChat",
            "parent_thread_id": parent,
            "coding_agent": "claude-code",
            "title": "Review #1 (Claude)",
            "review": { "base_sha": base, "head_sha": head }
        }))
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            crate::core::store::review::next_review_round(&pool, parent)
                .await
                .unwrap(),
            2
        );
        sqlx::query(
            "INSERT INTO thread_queue (id, kind, thread_id, request) VALUES ($1, 'coding-agent', $2, $3)",
        )
        .bind(Uuid::new_v4())
        .bind(Uuid::new_v4())
        .bind(serde_json::json!({
            "type": "AgentChat",
            "parent_thread_id": parent,
            "coding_agent": "codex",
            "title": "Review #2 (Codex)",
            "review": { "base_sha": base, "head_sha": head }
        }))
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            crate::core::store::review::next_review_round(&pool, parent)
                .await
                .unwrap(),
            3
        );
        crate::test_support::teardown_test_db(&db).await;
    }

    #[test]
    fn default_review_prompt_includes_range_and_schema() {
        let prompt = default_review_prompt("aaa111", "bbb222");
        assert!(prompt.contains("aaa111...bbb222"));
        assert!(prompt.contains("changed_files"));
        assert!(prompt.contains("\"reviewed\""));
    }

    #[test]
    fn delta_review_prompt_includes_regression_fence_and_schema() {
        let prompt = delta_review_prompt("aaa111", "bbb222");
        assert!(prompt.contains("aaa111...bbb222"));
        assert!(prompt.contains("verify-only delta pass"));
        assert!(prompt.contains("changed_files"));
        assert!(prompt.contains("\"reviewed\""));
    }

    #[tokio::test]
    async fn review_rounds_in_current_cycle_resets_after_apply_or_passing_harden() {
        let (pool, db) = crate::test_support::setup_test_db().await;
        let parent = Uuid::new_v4();
        let base = "a".repeat(40);
        let head = "b".repeat(40);

        // Two prior rounds: Round 1 across two families, Round 2 across one family.
        for (title, agent) in [
            ("Review #1 (Claude)", "claude-code"),
            ("Review #1 (Codex)", "codex"),
            ("Review #2 (Codex)", "codex"),
        ] {
            sqlx::query(
                "INSERT INTO thread_summaries \
                 (thread_id, parent_thread_id, title, coding_agent_review, review_base_sha, \
                  review_head_sha, coding_agent, created_at) \
                 VALUES ($1, $2, $3, TRUE, $4, $5, $6, NOW() - interval '10 seconds')",
            )
            .bind(Uuid::new_v4())
            .bind(parent)
            .bind(title)
            .bind(&base)
            .bind(&head)
            .bind(agent)
            .execute(&pool)
            .await
            .unwrap();
        }
        assert_eq!(
            crate::core::store::review::review_rounds_in_current_cycle(&pool, parent)
                .await
                .unwrap(),
            2
        );
        assert_eq!(
            crate::core::store::review::next_review_round(&pool, parent)
                .await
                .unwrap(),
            3
        );

        // A failing HardenRunCompleted does NOT reset the cycle.
        sqlx::query(
            "INSERT INTO events (id, event_type, thread_id, payload, created) \
             VALUES ($1, 'HardenRunCompleted', $2, $3, NOW() - interval '5 seconds')",
        )
        .bind(Uuid::new_v4())
        .bind(parent)
        .bind(serde_json::json!({ "thread_id": parent.to_string(), "verdict": "fail" }))
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            crate::core::store::review::review_rounds_in_current_cycle(&pool, parent)
                .await
                .unwrap(),
            2
        );

        // ChangeApplied resets the cycle count to 0 while next_review_round stays monotonic (3).
        sqlx::query(
            "INSERT INTO events (id, event_type, thread_id, payload, created) \
             VALUES ($1, 'ChangeApplied', $2, '{}'::jsonb, NOW() - interval '2 seconds')",
        )
        .bind(Uuid::new_v4())
        .bind(parent)
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            crate::core::store::review::review_rounds_in_current_cycle(&pool, parent)
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            crate::core::store::review::next_review_round(&pool, parent)
                .await
                .unwrap(),
            3
        );

        // A new round #3 after ChangeApplied counts as 1 in the new cycle.
        sqlx::query(
            "INSERT INTO thread_summaries \
             (thread_id, parent_thread_id, title, coding_agent_review, review_base_sha, \
              review_head_sha, coding_agent, created_at) \
             VALUES ($1, $2, 'Review #3 (Claude)', TRUE, $3, $4, 'claude-code', NOW())",
        )
        .bind(Uuid::new_v4())
        .bind(parent)
        .bind(&base)
        .bind(&head)
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            crate::core::store::review::review_rounds_in_current_cycle(&pool, parent)
                .await
                .unwrap(),
            1
        );

        // Passing HardenRunCompleted (stored with payload->>'thread_id') also resets the cycle.
        sqlx::query(
            "INSERT INTO events (id, event_type, payload, created) \
             VALUES ($1, 'HardenRunCompleted', $2, NOW() + interval '1 second')",
        )
        .bind(Uuid::new_v4())
        .bind(serde_json::json!({ "thread_id": parent.to_string(), "verdict": "pass" }))
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            crate::core::store::review::review_rounds_in_current_cycle(&pool, parent)
                .await
                .unwrap(),
            0
        );

        // Legacy or renamed review threads without `#N` do not inflate the round count.
        for (title, agent) in [
            ("Review (Claude)", "claude-code"),
            ("Review (Codex)", "codex"),
            ("Custom renamed review", "pi"),
        ] {
            sqlx::query(
                "INSERT INTO thread_summaries \
                 (thread_id, parent_thread_id, title, coding_agent_review, review_base_sha, \
                  review_head_sha, coding_agent, created_at) \
                 VALUES ($1, $2, $3, TRUE, $4, $5, $6, NOW() + interval '2 seconds')",
            )
            .bind(Uuid::new_v4())
            .bind(parent)
            .bind(title)
            .bind(&base)
            .bind(&head)
            .bind(agent)
            .execute(&pool)
            .await
            .unwrap();
        }
        assert_eq!(
            crate::core::store::review::review_rounds_in_current_cycle(&pool, parent)
                .await
                .unwrap(),
            1
        );

        // Adding a numbered round for the same family counts 2 rounds even when
        // the earlier review was renamed without `#N`.
        sqlx::query(
            "INSERT INTO thread_summaries \
             (thread_id, parent_thread_id, title, coding_agent_review, review_base_sha, \
              review_head_sha, coding_agent, created_at) \
             VALUES ($1, $2, 'Review #4 (Claude)', TRUE, $3, $4, 'claude-code', NOW() + interval '2 seconds')",
        )
        .bind(Uuid::new_v4())
        .bind(parent)
        .bind(&base)
        .bind(&head)
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            crate::core::store::review::review_rounds_in_current_cycle(&pool, parent)
                .await
                .unwrap(),
            2
        );

        // Escalated HardenRunCompleted resets the cycle so the next /harden starts fresh.
        sqlx::query(
            "INSERT INTO events (id, event_type, payload, created) \
             VALUES ($1, 'HardenRunCompleted', $2, NOW() + interval '3 seconds')",
        )
        .bind(Uuid::new_v4())
        .bind(serde_json::json!({
            "thread_id": parent.to_string(),
            "verdict": "fail",
            "failed_phase": "escalation"
        }))
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            crate::core::store::review::review_rounds_in_current_cycle(&pool, parent)
                .await
                .unwrap(),
            0
        );

        // A human device MessageReceived also resets the cycle.
        sqlx::query(
            "INSERT INTO thread_summaries \
             (thread_id, parent_thread_id, title, coding_agent_review, review_base_sha, \
              review_head_sha, coding_agent, created_at) \
             VALUES ($1, $2, 'Review #4 (Claude)', TRUE, $3, $4, 'claude-code', NOW() + interval '4 seconds')",
        )
        .bind(Uuid::new_v4())
        .bind(parent)
        .bind(&base)
        .bind(&head)
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            crate::core::store::review::review_rounds_in_current_cycle(&pool, parent)
                .await
                .unwrap(),
            1
        );
        sqlx::query(
            "INSERT INTO events (id, event_type, thread_id, payload, created) \
             VALUES ($1, 'MessageReceived', $2, $3, NOW() + interval '5 seconds')",
        )
        .bind(Uuid::new_v4())
        .bind(parent)
        .bind(serde_json::json!({ "origin": { "kind": "device", "device_id": "d1" } }))
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            crate::core::store::review::review_rounds_in_current_cycle(&pool, parent)
                .await
                .unwrap(),
            0
        );

        crate::test_support::teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn review_spawn_returns_409_at_round_cap_unless_max_rounds_raises_it() {
        if !crate::test_support::in_engine_child(
            "api::review::tests::review_spawn_returns_409_at_round_cap_unless_max_rounds_raises_it",
        )
        .await
        {
            return;
        }
        let (_pool, db) = crate::test_support::setup_test_db().await;
        let (engine, workspace) = crate::test_support::boot_mock_engine(&db).await;
        let state = crate::api::permission_requests::tests::permission_test_state(
            engine.clone(),
            workspace.path().to_path_buf(),
        )
        .await;
        let app = router().with_state(state);

        let (repo_dir, base, head) = init_temp_repo();
        let repo = crate::core::repositories::RepositoryStore::register(
            engine.pool(),
            &engine.event_bus,
            "review-cap-repo",
            repo_dir.path().to_str().unwrap(),
            None,
            None,
            None,
        )
        .await
        .unwrap();

        let parent = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO thread_summaries \
             (thread_id, title, state, source, cc_repo_id, coding_agent) \
             VALUES ($1, 'Parent', 'completed', 'coding_agent', $2, 'claude-code')",
        )
        .bind(parent)
        .bind(repo.id.to_string())
        .execute(engine.pool())
        .await
        .unwrap();

        // Seed 6 review rounds in the current cycle (DEFAULT_MAX_REVIEW_ROUNDS).
        for round in 1..=DEFAULT_MAX_REVIEW_ROUNDS {
            let title = format!("Review #{round} (Claude)");
            sqlx::query(
                "INSERT INTO thread_summaries \
                 (thread_id, parent_thread_id, title, coding_agent_review, review_base_sha, \
                  review_head_sha, coding_agent) \
                 VALUES ($1, $2, $3, TRUE, $4, $5, 'claude-code')",
            )
            .bind(Uuid::new_v4())
            .bind(parent)
            .bind(&title)
            .bind(&base)
            .bind(&head)
            .execute(engine.pool())
            .await
            .unwrap();
        }

        async fn post_spawn(app: &Router, payload: serde_json::Value) -> StatusCode {
            Box::pin(
                app.clone().oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/review/spawn")
                        .header("content-type", "application/json")
                        .body(Body::from(payload.to_string()))
                        .unwrap(),
                ),
            )
            .await
            .unwrap()
            .status()
        }

        // Default max_rounds (6) refuses round 7 with 409 Conflict even when
        // scope and max_rounds are omitted (ADR 0846, ADR 0857).
        let status = post_spawn(
            &app,
            serde_json::json!({
                "parent_thread_id": parent.to_string(),
                "base": base,
                "head": head,
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);

        // Explicit scope with omitted max_rounds also hits the default cap.
        let status = post_spawn(
            &app,
            serde_json::json!({
                "parent_thread_id": parent.to_string(),
                "base": base,
                "head": head,
                "scope": "delta",
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);

        // max_rounds: 0 returns 400 Bad Request.
        let status = post_spawn(
            &app,
            serde_json::json!({
                "parent_thread_id": parent.to_string(),
                "base": base,
                "head": head,
                "max_rounds": 0,
            }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        // Explicit max_rounds: 7 bypasses the 409 cap and succeeds (200 OK).
        let status = post_spawn(
            &app,
            serde_json::json!({
                "parent_thread_id": parent.to_string(),
                "base": base,
                "head": head,
                "scope": "delta",
                "max_rounds": DEFAULT_MAX_REVIEW_ROUNDS + 1,
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        crate::test_support::teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn resolve_commit_sha_validates_real_git_repo_and_rejects_bad_ref() {
        let (dir, base, head) = init_temp_repo();
        assert_eq!(resolve_commit_sha(dir.path(), "HEAD").await.unwrap(), head);
        assert_eq!(
            resolve_commit_sha(dir.path(), "HEAD~1").await.unwrap(),
            base
        );
        let err = resolve_commit_sha(dir.path(), "does-not-exist")
            .await
            .unwrap_err();
        assert!(err.contains("Could not resolve commit"));
        let flag_err = resolve_commit_sha(dir.path(), "--all").await.unwrap_err();
        assert!(flag_err.contains("must not start with '-'"), "{flag_err}");
    }

    #[tokio::test]
    async fn review_spawn_refuses_app_parent_and_folder_param() {
        let (_pool, db) = crate::test_support::setup_test_db().await;
        let (engine, workspace) = crate::test_support::boot_mock_engine(&db).await;
        let state = crate::api::permission_requests::tests::permission_test_state(
            engine.clone(),
            workspace.path().to_path_buf(),
        )
        .await;
        let app = router().with_state(state);

        let app_parent = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO thread_summaries \
             (thread_id, title, state, source, coding_agent_kind) \
             VALUES ($1, 'App thread', 'completed', 'coding_agent', 'app')",
        )
        .bind(app_parent)
        .execute(engine.pool())
        .await
        .unwrap();

        let body = serde_json::json!({
            "parent_thread_id": app_parent.to_string(),
            "base": "HEAD~1",
            "head": "HEAD",
        });
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/review/spawn")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        let folder_body = serde_json::json!({
            "parent_thread_id": app_parent.to_string(),
            "base": "HEAD~1",
            "folder": "data/apps/demo",
        });
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/review/spawn")
                    .header("content-type", "application/json")
                    .body(Body::from(folder_body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        drop(engine);
        crate::test_support::teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn review_spawn_resolves_external_repo_commits_and_reports_roster() {
        if !crate::test_support::in_engine_child(
            "api::review::tests::review_spawn_resolves_external_repo_commits_and_reports_roster",
        )
        .await
        {
            return;
        }
        let (_pool, db) = crate::test_support::setup_test_db().await;
        let (engine, workspace) = crate::test_support::boot_mock_engine(&db).await;
        let (ext_repo, base, head) = init_temp_repo();
        let repo = RepositoryStore::register(
            engine.pool(),
            &engine.event_bus,
            "ext-review-fixture",
            ext_repo.path().to_str().unwrap(),
            None,
            None,
            None,
        )
        .await
        .expect("register external repo");

        let parent_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO thread_summaries \
             (thread_id, title, state, source, cc_repo_id, coding_agent_kind) \
             VALUES ($1, 'External repo thread', 'completed', 'coding_agent', $2, 'external')",
        )
        .bind(parent_id)
        .bind(repo.id.to_string())
        .execute(engine.pool())
        .await
        .unwrap();

        let state = crate::api::permission_requests::tests::permission_test_state(
            engine.clone(),
            workspace.path().to_path_buf(),
        )
        .await;
        let app = router().with_state(state);

        let body = serde_json::json!({
            "parent_thread_id": parent_id.to_string(),
            "base": base,
            "head": head,
            "tier": "deep",
        });
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/review/spawn")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let parsed: ReviewSpawnResponse = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(parsed.parent_thread_id, parent_id);
        assert_eq!(parsed.base_sha, base);
        assert_eq!(parsed.head_sha, head);
        assert_eq!(parsed.tier, ReviewTier::Deep);
        assert!(!parsed.skipped);
        assert_eq!(
            parsed.repo_id.as_deref(),
            Some(repo.id.to_string().as_str())
        );
        assert_eq!(
            parsed.spawned.len() + parsed.unavailable.len(),
            CodingAgent::ALL.len()
        );
        assert_eq!(
            parsed
                .unavailable
                .iter()
                .find(|reviewer| reviewer.coding_agent == CodingAgent::Codex)
                .map(|reviewer| reviewer.reason.as_str()),
            Some(crate::runtime::review_roster::CODEX_REVIEW_UNAVAILABLE)
        );
        for item in &parsed.spawned {
            assert!(
                item.title.starts_with("Review #1 ("),
                "expected round 1 title, got {}",
                item.title
            );
        }
        drop(engine);
        crate::test_support::teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn review_spawn_enforces_tier_floor_upward_override_and_clean_delta_skip() {
        if !crate::test_support::in_engine_child(
            "api::review::tests::review_spawn_enforces_tier_floor_upward_override_and_clean_delta_skip",
        )
        .await
        {
            return;
        }
        let (_pool, db) = crate::test_support::setup_test_db().await;
        let (engine, workspace) = crate::test_support::boot_mock_engine(&db).await;
        let (ext_repo, base, head_doc) = init_temp_repo();

        // Add a migration commit on top of head_doc to test Deep floor enforcement.
        std::fs::create_dir_all(ext_repo.path().join("migrations")).unwrap();
        std::fs::write(
            ext_repo.path().join("migrations/0001_init.sql"),
            "CREATE TABLE demo (id INT);\n",
        )
        .unwrap();
        git(ext_repo.path(), &["add", "migrations/0001_init.sql"]);
        git(ext_repo.path(), &["commit", "-m", "add migration"]);
        let head_migration = git(ext_repo.path(), &["rev-parse", "HEAD"]);

        let repo = RepositoryStore::register(
            engine.pool(),
            &engine.event_bus,
            "tier-policy-fixture",
            ext_repo.path().to_str().unwrap(),
            None,
            None,
            None,
        )
        .await
        .expect("register repo");

        let state = crate::api::permission_requests::tests::permission_test_state(
            engine.clone(),
            workspace.path().to_path_buf(),
        )
        .await;
        let app = router().with_state(state);

        let post = |payload: serde_json::Value| {
            let app = app.clone();
            async move {
                let resp = app
                    .oneshot(
                        Request::builder()
                            .method("POST")
                            .uri("/review/spawn")
                            .header("content-type", "application/json")
                            .body(Body::from(payload.to_string()))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(resp.status(), StatusCode::OK);
                let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                    .await
                    .unwrap();
                serde_json::from_slice::<ReviewSpawnResponse>(&bytes).unwrap()
            }
        };

        // 1. Docs-only diff defaults to Light (at most 1 spawned reviewer).
        let p_doc = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO thread_summaries \
             (thread_id, title, state, source, cc_repo_id, coding_agent) \
             VALUES ($1, 'Doc thread', 'completed', 'coding_agent', $2, 'claude-code')",
        )
        .bind(p_doc)
        .bind(repo.id.to_string())
        .execute(engine.pool())
        .await
        .unwrap();
        let doc_resp = post(serde_json::json!({
            "parent_thread_id": p_doc.to_string(),
            "base": base,
            "head": head_doc,
        }))
        .await;
        assert_eq!(doc_resp.tier, ReviewTier::Light);
        assert!(doc_resp.spawned.len() <= 1);
        assert!(!doc_resp.skipped);

        // 2. Migration diff enforces Deep floor even when caller requests `light`.
        let p_mig = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO thread_summaries \
             (thread_id, title, state, source, cc_repo_id, coding_agent) \
             VALUES ($1, 'Migration thread', 'completed', 'coding_agent', $2, 'claude-code')",
        )
        .bind(p_mig)
        .bind(repo.id.to_string())
        .execute(engine.pool())
        .await
        .unwrap();
        let mig_resp = post(serde_json::json!({
            "parent_thread_id": p_mig.to_string(),
            "base": base,
            "head": head_migration,
            "tier": "light",
        }))
        .await;
        assert_eq!(mig_resp.tier, ReviewTier::Deep);

        // 3. Clean prior review + small doc delta skips re-review on scope=delta.
        let p_skip = Uuid::new_v4();
        let child_clean = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO thread_summaries \
             (thread_id, title, state, source, cc_repo_id, coding_agent) \
             VALUES ($1, 'Skip thread', 'completed', 'coding_agent', $2, 'claude-code')",
        )
        .bind(p_skip)
        .bind(repo.id.to_string())
        .execute(engine.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO thread_summaries \
             (thread_id, parent_thread_id, title, state, status, coding_agent_review, \
              review_base_sha, review_head_sha, coding_agent) \
             VALUES ($1, $2, 'Review #1 (Codex)', 'active', 'idle', TRUE, $3, $4, 'codex')",
        )
        .bind(child_clean)
        .bind(p_skip)
        .bind(&base)
        .bind(&base)
        .execute(engine.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO events (id, event_type, thread_id, payload) \
             VALUES ($1, 'ResponseGenerated', $2, $3)",
        )
        .bind(Uuid::new_v4())
        .bind(child_clean)
        .bind(serde_json::json!({
            "text": "Codex review: verdict returned (1 changed files, 0 findings)\nSummary: clean.\nNo findings."
        }))
        .execute(engine.pool())
        .await
        .unwrap();

        let skip_resp = post(serde_json::json!({
            "parent_thread_id": p_skip.to_string(),
            "base": base,
            "head": head_doc,
            "scope": "delta",
        }))
        .await;
        assert!(skip_resp.skipped);
        assert!(skip_resp.spawned.is_empty());
        assert!(skip_resp.skip_reason.is_some());

        drop(engine);
        crate::test_support::teardown_test_db(&db).await;
    }
}

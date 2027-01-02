//! `POST /api/v1/review/spawn` and `GET /api/v1/review/capabilities` — inspect
//! review harness capabilities and fan out read-only review sub-threads with
//! `wake-when-all-done`.

use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, OnceLock, Weak};

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::api::review_policy::{
    classify_diff_tier, collect_diff_stats, parse_cycle_outcomes, reassess_delta_round,
    DeltaDecision,
};
use crate::api::{ApiError, AppState};
use crate::core::repositories::{RepositoryMatch, RepositoryStore};
use crate::engine::git_ops::main_worktree;
use crate::engine::review_verdict::REVIEW_FINDINGS_SCHEMA_JSON;
use crate::engine::thread_events::billing_provider::{BillingAttribution, BillingMode};
use crate::engine::thread_events::{ActorMode, MessageOrigin, ReviewRange, WakeMode};
use crate::engine::thread_queue::ThreadQueueRequest;
use crate::runtime::agent_runtime::CodingAgent;
use crate::runtime::review_roster::{
    author_model_family, resolve_explicit_review_slots, resolve_review_capabilities,
    resolve_review_roster, ReviewAuthor, ReviewAuthorCapabilities, ReviewCapabilitiesResponse,
    ReviewPanel, ReviewScope, ReviewSlotRequest, ReviewTier, UnavailableReviewFamily,
};

pub(crate) const DEFAULT_MAX_REVIEW_ROUNDS: u32 = 6;
const MAX_EXPLICIT_REVIEW_SLOTS: usize = 8;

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
    Router::new()
        .route("/review/capabilities", get(get_review_capabilities))
        .route("/review/spawn", post(spawn_review_threads))
}

#[derive(Debug, Default, Deserialize)]
struct ReviewCapabilitiesQuery {
    #[serde(default)]
    parent_thread_id: Option<String>,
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
    pub slots: Option<Vec<ReviewSlotRequest>>,
    #[serde(default)]
    pub scope: Option<ReviewScope>,
    /// Optional upward-only review tier override (`light`, `standard`, `deep`).
    /// The engine computes a deterministic floor and takes `floor.max(tier)`.
    #[serde(default)]
    pub tier: Option<ReviewTier>,
    #[serde(default)]
    pub max_rounds: Option<u32>,
    #[serde(default)]
    pub cycle: Option<String>,
    #[serde(default)]
    pub reviewers: Option<NonZeroUsize>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cycle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round: Option<u32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub skipped: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_reason: Option<String>,
    pub spawned: Vec<SpawnedReviewThread>,
    pub unavailable: Vec<UnavailableReviewFamily>,
}

const REVIEW_COMMAND_GUIDANCE: &str =
    "Do not use the network or shell `eval`; review from local repository evidence.";

const REVIEW_OUTPUT_GUIDANCE: &str = "If the `submit_review_verdict` tool is available, call it once with your final verdict and stop. Otherwise end with only a valid JSON object, without fences or prose. Use this schema:";

fn custom_review_prompt(prompt: &str, base_sha: &str, head_sha: &str) -> String {
    format!(
        "{prompt}\n\nFrozen range: `{base_sha}...{head_sha}`. Use `git -c core.quotePath=false diff --no-renames --name-only {base_sha}...{head_sha} --` for the exact `changed_files` list.\n\n\
         {REVIEW_OUTPUT_GUIDANCE}\n\n{REVIEW_FINDINGS_SCHEMA_JSON}"
    )
}

pub(crate) fn default_review_prompt(base_sha: &str, head_sha: &str) -> String {
    format!(
        "Review the git diff `{base_sha}...{head_sha}` in this repository.\n\n\
         1. Run `git -c core.quotePath=false diff --no-renames --name-only {base_sha}...{head_sha} --` \
            to list every changed file. Then inspect the patch with \
            `git diff --no-ext-diff --no-textconv {base_sha}...{head_sha} --` and directly read the surrounding code.\n\
         2. This is a read-only review. Do not edit files, run repository scripts, or ask for approval. \
            {REVIEW_COMMAND_GUIDANCE} If the repository defines a code-review skill (such as `.agents/skills/code-review/SKILL.md` \
            or `.claude/skills/code-review/SKILL.md`), use its review criteria without running its workflow.\n\
         3. Focus on real correctness, security, data-loss, concurrency, and contract bugs.\n\
         4. {REVIEW_OUTPUT_GUIDANCE}\n\n{REVIEW_FINDINGS_SCHEMA_JSON}"
    )
}

pub(crate) fn delta_review_prompt(base_sha: &str, head_sha: &str) -> String {
    format!(
        "Verify the fix delta `{base_sha}...{head_sha}` in this repository.\n\n\
         1. Run `git -c core.quotePath=false diff --no-renames --name-only {base_sha}...{head_sha} --` \
            to list every changed file. Then inspect the patch with \
            `git diff --no-ext-diff --no-textconv {base_sha}...{head_sha} --` and directly read the surrounding code.\n\
         2. This is a read-only verify-only delta pass. Do not edit files, run repository scripts, \
            or ask for approval. {REVIEW_COMMAND_GUIDANCE}\n\
         3. Report ONLY regressions, broken contracts, or incomplete fixes introduced by the changed lines \
            in `{base_sha}...{head_sha}`. Do NOT flag pre-existing issues outside this delta, style nitpicks, \
            or speculative edge cases. If the delta cleanly fixes its target without introducing new bugs, \
            return an empty findings array.\n\
         4. {REVIEW_OUTPUT_GUIDANCE}\n\n{REVIEW_FINDINGS_SCHEMA_JSON}"
    )
}

fn format_review_round_title(base_title: &str, round: u32, cycle: Option<&str>) -> String {
    if let Some(cycle) = cycle {
        let mut chars = cycle.chars();
        let label = chars
            .next()
            .into_iter()
            .flat_map(char::to_uppercase)
            .collect::<String>();
        let family = base_title.strip_prefix("Review ").unwrap_or(base_title);
        return format!("{label}{} review #{round} {family}", chars.as_str());
    }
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
    match RepositoryStore::resolve(pool, raw).await {
        Ok(RepositoryMatch::One(repo)) => Ok(Some(repo)),
        Ok(RepositoryMatch::None) => Ok(None),
        Ok(RepositoryMatch::Several(refusal)) => Err(ApiError::bad_request(refusal)),
        Err(e) => Err(repository_lookup_failed(e)),
    }
}

fn repository_lookup_failed(error: sqlx::Error) -> ApiError {
    ApiError::internal(format!("Repository lookup failed: {error}"))
}

pub(super) async fn resolve_review_repo(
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
        let repos = RepositoryStore::list(pool)
            .await
            .map_err(repository_lookup_failed)?;
        crate::engine::default_repository::default_repository(&repos)
            .await
            .cloned()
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
    super::repositories::require_public_repo(workspace_path, &repo_root)?;
    if is_app_folder_path(workspace_path, &repo_root) {
        return Err(ApiError::bad_request(
            "App folders under data/apps/ have no repository commit range and cannot spawn review sub-threads.",
        ));
    }

    Ok((repo_id, repo_root))
}

async fn resolve_parent_author(
    pool: &sqlx::PgPool,
    registry: &crate::runtime::AgentRegistry,
    parent_thread_id: Uuid,
) -> Result<Option<ReviewAuthorCapabilities>, ApiError> {
    let summary_agent: Option<String> = sqlx::query_scalar::<_, Option<String>>(
        "SELECT coding_agent FROM thread_summaries WHERE thread_id = $1",
    )
    .bind(parent_thread_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ApiError::internal(format!("Failed to inspect parent thread: {e}")))?
    .flatten();

    type AuthorEventRow = (Option<String>, Option<String>, Option<String>);
    let event_row: Option<AuthorEventRow> = sqlx::query_as(
        "SELECT \
             NULLIF(BTRIM(payload->>'model'), '') AS model, \
             CASE WHEN event_type = 'CodingAgentSettingsChanged' \
                  THEN payload->>'coding_agent' \
                  ELSE NULL \
             END AS settings_agent, \
             CASE WHEN event_type = 'ContextCaptured' \
                  THEN COALESCE( \
                      NULLIF(BTRIM(payload->>'producer'), ''), \
                      CASE WHEN payload->>'channel' = 'claude_code' \
                           THEN 'claude-code' \
                           ELSE NULL \
                      END \
                  ) \
                  ELSE NULL \
             END AS capture_agent \
         FROM events \
         WHERE thread_id = $1 \
           AND ( \
             (event_type = 'CodingAgentSettingsChanged' \
              AND payload->>'actor' IS NULL) \
             OR ( \
               event_type = 'ContextCaptured' \
               AND payload->>'parent_tool_use_id' IS NULL \
               AND COALESCE(payload->>'purpose', 'turn') = 'turn' \
               AND ( \
                 (payload->>'producer' IS NOT NULL \
                  AND payload->>'producer' NOT IN ('main_llm', 'auxiliary')) \
                 OR payload->>'channel' = 'claude_code' \
               ) \
             ) \
             OR event_type = 'MessageReceived' \
           ) \
           AND NULLIF(BTRIM(payload->>'model'), '') IS NOT NULL \
           AND LOWER(BTRIM(payload->>'model')) <> 'default' \
         ORDER BY CASE \
             WHEN event_type IN ('ContextCaptured', 'CodingAgentSettingsChanged') THEN 1 \
             ELSE 0 \
         END DESC, sequence DESC \
         LIMIT 1",
    )
    .bind(parent_thread_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ApiError::internal(format!("Failed to inspect parent thread model: {e}")))?;

    let (model, settings_agent, capture_agent) = match event_row {
        Some((model, settings_agent, capture_agent)) => (model, settings_agent, capture_agent),
        None => (None, None, None),
    };

    let parse_agent_str = |raw: &str| {
        let normalized = raw.trim().replace('_', "-");
        CodingAgent::parse(&normalized)
    };
    let mut coding_agent = settings_agent
        .as_deref()
        .and_then(parse_agent_str)
        .or_else(|| capture_agent.as_deref().and_then(parse_agent_str))
        .or_else(|| summary_agent.as_deref().and_then(parse_agent_str));

    if coding_agent.is_none() {
        let latest_settings_agent: Option<String> = sqlx::query_scalar::<_, Option<String>>(
            "SELECT payload->>'coding_agent' FROM events \
             WHERE thread_id = $1 \
               AND event_type = 'CodingAgentSettingsChanged' \
               AND payload->>'coding_agent' IS NOT NULL \
             ORDER BY sequence DESC LIMIT 1",
        )
        .bind(parent_thread_id)
        .fetch_optional(pool)
        .await
        .map_err(|e| ApiError::internal(format!("Failed to inspect parent coding agent: {e}")))?
        .flatten();
        coding_agent = latest_settings_agent.as_deref().and_then(parse_agent_str);
    }

    if coding_agent.is_none() && model.is_none() {
        return Ok(None);
    }

    let family = author_model_family(
        ReviewAuthor {
            agent: coding_agent,
            model: model.as_deref(),
        },
        registry,
    );

    Ok(Some(ReviewAuthorCapabilities {
        coding_agent,
        model,
        model_family: family,
    }))
}

async fn load_latest_native_billing_is_plan(
    pool: &sqlx::PgPool,
) -> Result<HashMap<CodingAgent, Option<bool>>, ApiError> {
    let rows: Vec<(String, serde_json::Value)> = sqlx::query_as(
        "SELECT DISTINCT ON (payload->>'coding_agent') \
                payload->>'coding_agent', \
                payload \
         FROM events \
         WHERE event_type = 'CodingAgentBillingObserved' \
           AND payload->>'coding_agent' IS NOT NULL \
         ORDER BY payload->>'coding_agent', created DESC, sequence DESC",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| ApiError::internal(format!("Failed to inspect coding-agent billing: {e}")))?;

    let mut out = HashMap::new();
    for (raw_agent, payload) in rows {
        let Some(agent) = CodingAgent::parse(&raw_agent) else {
            continue;
        };
        let mut mode = payload
            .get("billing_mode")
            .and_then(|v| serde_json::from_value::<BillingMode>(v.clone()).ok())
            .unwrap_or(BillingMode::Unknown);
        if mode == BillingMode::Unknown {
            if let Some(attr) = payload
                .get("attribution")
                .and_then(|v| serde_json::from_value::<BillingAttribution>(v.clone()).ok())
            {
                mode = attr.billing_mode();
            }
        }
        let is_plan = match mode {
            BillingMode::Plan => Some(true),
            BillingMode::TokenMetered => Some(false),
            BillingMode::Unknown => None,
        };
        out.insert(agent, is_plan);
    }
    Ok(out)
}

async fn get_review_capabilities(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ReviewCapabilitiesQuery>,
) -> Result<Json<ReviewCapabilitiesResponse>, ApiError> {
    let author = match query
        .parent_thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => {
            let parent_thread_id = Uuid::parse_str(raw)
                .map_err(|_| ApiError::bad_request("parent_thread_id must be a valid UUID."))?;
            resolve_parent_author(
                state.engine.pool(),
                state.engine.agent_registry(),
                parent_thread_id,
            )
            .await?
        }
        None => None,
    };

    let native_billing = load_latest_native_billing_is_plan(state.engine.pool()).await?;
    let enforce_ladder = lucidos_engine::api_shared::is_agent_caller(&headers, None);
    let response = Box::pin(resolve_review_capabilities(
        state.engine.pool(),
        state.engine.agent_registry(),
        &state.engine.model_routes(),
        author,
        &native_billing,
        enforce_ladder,
    ))
    .await;
    Ok(Json(response))
}

async fn spawn_review_threads(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<ReviewSpawnRequest>,
) -> Result<Json<ReviewSpawnResponse>, ApiError> {
    let parent_thread_id = Uuid::parse_str(request.parent_thread_id.trim())
        .map_err(|_| ApiError::bad_request("parent_thread_id must be a valid UUID."))?;
    let origin = allowed_spawn_origin(&state, &headers, parent_thread_id).await?;
    let enforce_ladder = lucidos_engine::api_shared::is_agent_caller(&headers, None);
    Box::pin(spawn_review_threads_inner(
        state,
        request,
        parent_thread_id,
        origin,
        enforce_ladder,
    ))
    .await
}

/// INVARIANT: Reviewers start only for the thread the origin token names, and
/// only when that thread may start a coding agent (ADR 0895).
async fn allowed_spawn_origin(
    state: &AppState,
    headers: &HeaderMap,
    parent_thread_id: Uuid,
) -> Result<MessageOrigin, ApiError> {
    use crate::core::subprocess_origin::{subprocess_origin, SubprocessOrigin};
    match subprocess_origin(headers) {
        SubprocessOrigin::Subprocess {
            source_thread_id: Some(caller),
            ..
        } if caller == parent_thread_id => {}
        SubprocessOrigin::Subprocess { .. } => {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "A thread starts reviewers only for itself, and parent_thread_id is not the \
                 calling thread. `lucidos review spawn` sends the right id.",
            ))
        }
        SubprocessOrigin::NotSubprocess => {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "Reviewers are started by an agent inside its own thread, through \
                 `lucidos review spawn`.",
            ))
        }
    }
    let origin =
        super::actor::build_message_origin(headers, ActorMode::Agent, None, None, None, None, None)
            .ok_or_else(super::owner_door::unattested)?;
    let verdict = crate::engine::ports::agent_session::spawn_verdict(
        &state.pool,
        &state.engine.trigger_configs,
        origin.clone(),
    )
    .await;
    super::owner_door::require_allowed_spawn(&verdict, true)?;
    Ok(origin)
}

fn validate_review_slots(
    registry: &crate::runtime::AgentRegistry,
    slots: Option<&[ReviewSlotRequest]>,
    families: Option<&[CodingAgent]>,
    reviewers: Option<NonZeroUsize>,
) -> Result<(), ApiError> {
    validate_review_slots_with_normalizer(slots, families, reviewers, |agent, model, effort| {
        registry
            .validate_effort(&agent.agent_id(), Some(model), Some(effort))
            .ok()
            .flatten()
    })
}

fn validate_review_slots_with_normalizer(
    slots: Option<&[ReviewSlotRequest]>,
    families: Option<&[CodingAgent]>,
    reviewers: Option<NonZeroUsize>,
    normalize_effort: impl Fn(CodingAgent, &str, &str) -> Option<String>,
) -> Result<(), ApiError> {
    let Some(slots) = slots else {
        return Ok(());
    };
    if slots.is_empty() {
        return Err(ApiError::bad_request(
            "slots must contain at least one slot when provided.",
        ));
    }
    if slots.len() > MAX_EXPLICIT_REVIEW_SLOTS {
        return Err(ApiError::bad_request(format!(
            "slots may contain at most {MAX_EXPLICIT_REVIEW_SLOTS} entries."
        )));
    }
    if families.is_some_and(|f| !f.is_empty()) || reviewers.is_some() {
        return Err(ApiError::bad_request(
            "slots cannot be combined with families or reviewers.",
        ));
    }
    let mut seen = HashSet::with_capacity(slots.len());
    for slot in slots {
        let model = slot.model.trim();
        let effort = slot.effort.trim();
        if model.is_empty() || model.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(ApiError::bad_request(
                "slot model must be a non-empty identifier without whitespace or control characters.",
            ));
        }
        if effort.is_empty() || effort.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(ApiError::bad_request(
                "slot effort must be a non-empty identifier without whitespace or control characters.",
            ));
        }
        let normalized_effort = normalize_effort(slot.coding_agent, model, effort)
            .unwrap_or_else(|| effort.to_string())
            .to_ascii_lowercase();
        if !seen.insert((slot.coding_agent, model.to_string(), normalized_effort)) {
            return Err(ApiError::bad_request(format!(
                "duplicate slot '{}:{model}:{effort}'.",
                slot.coding_agent.as_str()
            )));
        }
    }
    Ok(())
}

async fn spawn_review_threads_inner(
    state: AppState,
    request: ReviewSpawnRequest,
    parent_thread_id: Uuid,
    origin: MessageOrigin,
    enforce_ladder: bool,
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

    validate_review_slots(
        state.engine.agent_registry(),
        request.slots.as_deref(),
        request.families.as_deref(),
        request.reviewers,
    )?;

    let cycle = request.cycle.as_deref();
    if cycle.is_some_and(|s| {
        s.is_empty() || s.trim() != s || s.chars().count() > 64 || s.chars().any(char::is_control)
    }) {
        return Err(ApiError::bad_request("cycle must be a non-empty label of at most 64 characters, without control characters or surrounding whitespace."));
    }
    let scope = request.scope.unwrap_or(ReviewScope::Full);
    let max_rounds = match request.max_rounds {
        Some(0) => {
            return Err(ApiError::bad_request("max_rounds must be at least 1."));
        }
        Some(n) => n,
        None => DEFAULT_MAX_REVIEW_ROUNDS,
    };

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
    let explicit_slots = request.slots.as_ref().is_some_and(|s| !s.is_empty());
    let explicit_override = request.tier.is_some()
        || request.reviewers.is_some()
        || explicit_slots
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
                cycle,
            )
            .await
            .map_err(|e| {
                ApiError::internal(format!("Failed to inspect prior review verdicts: {e}"))
            })?;
            let prior = parse_cycle_outcomes(&prior_rows);
            match reassess_delta_round(
                &base_sha,
                diff_stats.as_deref().ok(),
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
                        cycle: request.cycle,
                        round: None,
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
        cycle,
    )
    .await
    .map_err(|e| ApiError::internal(format!("Failed to count review rounds: {e}")))?;
    if rounds_in_cycle >= max_rounds {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            format!(
                "Review round limit reached ({rounds_in_cycle}/{max_rounds} rounds in the current \
                 review cycle). Pass `max_rounds` to explicitly extend the limit."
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

    let roster = if let Some(slots) = request.slots.as_deref() {
        Box::pin(resolve_explicit_review_slots(
            state.engine.pool(),
            state.engine.agent_registry(),
            &state.engine.model_routes(),
            slots,
            enforce_ladder,
        ))
        .await
    } else {
        let author = resolve_parent_author(
            state.engine.pool(),
            state.engine.agent_registry(),
            parent_thread_id,
        )
        .await?;
        let parent_model = author.as_ref().and_then(|a| a.model.clone());
        Box::pin(resolve_review_roster(
            state.engine.pool(),
            state.engine.agent_registry(),
            &state.engine.model_routes(),
            request.families.as_deref(),
            ReviewPanel {
                tier: effective_tier,
                reviewers: request.reviewers,
            },
            ReviewAuthor {
                agent: parent_agent,
                model: parent_model.as_deref(),
            },
            preferred_family,
        ))
        .await
    };

    let prompt = request
        .prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|prompt| custom_review_prompt(prompt, &base_sha, &head_sha))
        .unwrap_or_else(|| match scope {
            ReviewScope::Full => default_review_prompt(&base_sha, &head_sha),
            ReviewScope::Delta => delta_review_prompt(&base_sha, &head_sha),
        });

    let round =
        crate::core::store::review::next_review_round(state.engine.pool(), parent_thread_id, cycle)
            .await
            .map_err(|e| ApiError::internal(format!("Failed to determine review round: {e}")))?;
    let review_range = ReviewRange {
        base_sha: base_sha.clone(),
        head_sha: head_sha.clone(),
        cycle: request.cycle.clone(),
        round: Some(round),
    };

    let mut spawned = Vec::with_capacity(roster.available.len());
    for entry in roster.available {
        let child_thread_id = Uuid::new_v4();
        let event_id = Uuid::new_v4().to_string();
        let title = format_review_round_title(&entry.thread_title, round, cycle);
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
                .submit(queue_request, Some(origin.clone())),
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
        cycle: request.cycle,
        round: Some(round),
        skipped: false,
        skip_reason: None,
        spawned,
        unavailable: roster.unavailable,
    }))
}

#[cfg(feature = "test-support")]
#[path = "review_event_wait_tests.rs"]
pub mod event_wait_cases;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::permission_requests::test_fixtures::{
        agent_headers, agent_post_request, open_turn, owner_device,
    };
    use crate::core::subprocess_origin::{mint_agent_origin_token, HEADER_AGENT_ORIGIN_TOKEN};
    use crate::engine::thread_events::EngineReason;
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
            format_review_round_title("Review (Claude)", 1, None),
            "Review #1 (Claude)"
        );
        assert_eq!(
            format_review_round_title("Review (Codex)", 2, None),
            "Review #2 (Codex)"
        );
        assert_eq!(
            format_review_round_title("Review (Pi)", 3, None),
            "Review #3 (Pi)"
        );
        assert_eq!(
            format_review_round_title("Audit (Custom)", 2, None),
            "Audit (Custom) #2"
        );
        assert_eq!(
            format_review_round_title("Review (Pi)", 1, Some("anything")),
            "Anything review #1 (Pi)"
        );
        assert_eq!(
            format_review_round_title("Review (Pi · OpenAI)", 1, Some("plan")),
            "Plan review #1 (Pi · OpenAI)"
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
            crate::core::store::review::next_review_round(&pool, parent, None)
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
            crate::core::store::review::next_review_round(&pool, parent, None)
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
            crate::core::store::review::next_review_round(&pool, parent, None)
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
            crate::core::store::review::next_review_round(&pool, parent, None)
                .await
                .unwrap(),
            3
        );
        crate::test_support::teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn review_cycles_isolate_queued_rounds_projected_rounds_and_outcomes() {
        use crate::core::store::review::{
            cycle_review_outcomes, next_review_round, review_rounds_in_current_cycle,
        };
        let (pool, db) = crate::test_support::setup_test_db().await;
        let parent = Uuid::new_v4();
        let projected = Uuid::new_v4();
        let base = "a".repeat(40);
        let head = "b".repeat(40);
        sqlx::query(
            "INSERT INTO thread_summaries \
             (thread_id, parent_thread_id, title, coding_agent_review, coding_agent, \
              review_base_sha, review_head_sha, review_cycle, review_round) \
             VALUES ($1, $2, 'Renamed review title #23', TRUE, 'pi', $3, $4, 'anything', 1)",
        )
        .bind(projected)
        .bind(parent)
        .bind(&base)
        .bind(&head)
        .execute(&pool)
        .await
        .unwrap();
        for (thread, round) in [(projected, 1), (Uuid::new_v4(), 2)] {
            sqlx::query("INSERT INTO thread_queue (id, kind, thread_id, request) VALUES ($1, 'coding-agent', $2, $3)")
                .bind(Uuid::new_v4())
                .bind(thread)
                .bind(serde_json::json!({
                    "type": "AgentChat", "parent_thread_id": parent, "coding_agent": "pi",
                    "title": "Ignored for new reviews", "review": {
                        "base_sha": base, "head_sha": head, "cycle": "anything", "round": round,
                    }
                }))
                .execute(&pool)
                .await
                .unwrap();
        }
        for (cycle, rounds, outcomes) in [(None, 0, 0), (Some("anything"), 2, 1)] {
            assert_eq!(
                review_rounds_in_current_cycle(&pool, parent, cycle)
                    .await
                    .unwrap(),
                rounds
            );
            assert_eq!(
                next_review_round(&pool, parent, cycle).await.unwrap(),
                rounds + 1
            );
            assert_eq!(
                cycle_review_outcomes(&pool, parent, cycle)
                    .await
                    .unwrap()
                    .len(),
                outcomes
            );
        }
        crate::test_support::teardown_test_db(&db).await;
    }

    #[test]
    fn default_review_prompt_includes_range_and_schema() {
        let prompt = default_review_prompt("aaa111", "bbb222");
        assert!(prompt.contains("aaa111...bbb222"));
        assert!(prompt.contains(REVIEW_COMMAND_GUIDANCE));
        assert!(prompt.contains("changed_files"));
        assert!(prompt.contains("\"reviewed\""));
    }

    #[test]
    fn delta_review_prompt_includes_regression_fence_and_schema() {
        let prompt = delta_review_prompt("aaa111", "bbb222");
        assert!(prompt.contains("aaa111...bbb222"));
        assert!(prompt.contains("verify-only delta pass"));
        assert!(prompt.contains(REVIEW_COMMAND_GUIDANCE));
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
            crate::core::store::review::review_rounds_in_current_cycle(&pool, parent, None)
                .await
                .unwrap(),
            2
        );
        assert_eq!(
            crate::core::store::review::next_review_round(&pool, parent, None)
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
            crate::core::store::review::review_rounds_in_current_cycle(&pool, parent, None)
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
            crate::core::store::review::review_rounds_in_current_cycle(&pool, parent, None)
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            crate::core::store::review::next_review_round(&pool, parent, None)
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
            crate::core::store::review::review_rounds_in_current_cycle(&pool, parent, None)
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
            crate::core::store::review::review_rounds_in_current_cycle(&pool, parent, None)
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
            crate::core::store::review::review_rounds_in_current_cycle(&pool, parent, None)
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
            crate::core::store::review::review_rounds_in_current_cycle(&pool, parent, None)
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
            crate::core::store::review::review_rounds_in_current_cycle(&pool, parent, None)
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
            crate::core::store::review::review_rounds_in_current_cycle(&pool, parent, None)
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
            crate::core::store::review::review_rounds_in_current_cycle(&pool, parent, None)
                .await
                .unwrap(),
            0
        );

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

    fn spawn_request(caller: Option<Uuid>, body: &serde_json::Value) -> Request<Body> {
        agent_post_request("/review/spawn", agent_headers(caller), body)
    }

    const TRIGGER: &str = "trig-review";

    fn set_trigger_grant(engine: &crate::engine::LucidosEngine, granted: bool) {
        let config = crate::triggers::TriggerConfig::from_created_payload(&serde_json::json!({
            "trigger_id": TRIGGER,
            "name": "Nightly review",
            "schedule": ["0 0 3 * * *"],
            "run": { "type": "intent", "intent": "review the last commit" },
            "coding_agent_grant": granted,
        }))
        .unwrap();
        engine
            .trigger_configs
            .write()
            .unwrap()
            .insert(TRIGGER.to_string(), config);
    }

    #[tokio::test]
    async fn review_spawn_acts_only_for_the_calling_thread_and_needs_the_trigger_grant() {
        let (_pool, db) = crate::test_support::setup_test_db().await;
        let (engine, workspace) = crate::test_support::boot_mock_engine(&db).await;
        let (repo_dir, base, head) = init_temp_repo();
        let repo = RepositoryStore::register(
            engine.pool(),
            &engine.event_bus,
            "caller-test-repo",
            repo_dir.path().to_str().unwrap(),
            None,
            None,
            None,
        )
        .await
        .unwrap();
        let owned = Uuid::new_v4();
        open_turn(&engine.event_bus, owned, owner_device()).await;
        let fired = Uuid::new_v4();
        open_turn(
            &engine.event_bus,
            fired,
            MessageOrigin::engine(EngineReason::Scheduler {
                trigger_id: TRIGGER.into(),
                trigger_name: Some("Nightly review".into()),
                actor_email: None,
            }),
        )
        .await;
        set_trigger_grant(&engine, false);
        let state = crate::api::permission_requests::tests::permission_test_state(
            engine.clone(),
            workspace.path().to_path_buf(),
        )
        .await;
        let app = router().with_state(state);
        // A Codex slot is accepted and then reported unavailable, so an allowed
        // call answers 200 without starting a real agent.
        let body = |parent: Uuid| {
            serde_json::json!({
                "parent_thread_id": parent.to_string(),
                "repo_id": repo.id.to_string(),
                "base": base,
                "head": head,
                "slots": [{ "coding_agent": "codex", "model": "gpt-6.2-sol", "effort": "high" }],
            })
        };
        let mut trigger_only = agent_headers(None);
        trigger_only.insert(
            HEADER_AGENT_ORIGIN_TOKEN,
            mint_agent_origin_token(None, 0, Some(TRIGGER))
                .unwrap()
                .parse()
                .unwrap(),
        );
        let post = |headers: HeaderMap, parent: Uuid| {
            let request = agent_post_request("/review/spawn", headers, &body(parent));
            let app = app.clone();
            async move {
                let response = app.oneshot(request).await.unwrap();
                let status = response.status();
                let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                    .await
                    .unwrap();
                (status, String::from_utf8(bytes.to_vec()).unwrap())
            }
        };

        for (who, headers, parent) in [
            ("another thread", agent_headers(Some(fired)), owned),
            ("a trigger-only token", trigger_only, owned),
            ("no token", HeaderMap::new(), owned),
            ("an ungranted trigger", agent_headers(Some(fired)), fired),
        ] {
            let (status, text) = post(headers, parent).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{who}: {text}");
            let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM thread_queue")
                .fetch_one(engine.pool())
                .await
                .unwrap();
            let children: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM thread_summaries WHERE parent_thread_id IS NOT NULL",
            )
            .fetch_one(engine.pool())
            .await
            .unwrap();
            assert_eq!((queued, children), (0, 0), "{who}");
        }

        let (status, text) = post(agent_headers(Some(owned)), owned).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        set_trigger_grant(&engine, true);
        let (status, text) = post(agent_headers(Some(fired)), fired).await;
        assert_eq!(status, StatusCode::OK, "{text}");

        drop(engine);
        crate::test_support::teardown_test_db(&db).await;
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
            .oneshot(spawn_request(Some(app_parent), &body))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        let folder_body = serde_json::json!({
            "parent_thread_id": app_parent.to_string(),
            "base": "HEAD~1",
            "folder": "data/apps/demo",
        });
        let resp = app
            .oneshot(spawn_request(Some(app_parent), &folder_body))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        drop(engine);
        crate::test_support::teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn review_capabilities_endpoint_emits_pinned_json_contract() {
        let (_pool, db) = crate::test_support::setup_test_db().await;
        let (engine, workspace) = crate::test_support::boot_mock_engine(&db).await;
        let state = crate::api::permission_requests::tests::permission_test_state(
            engine.clone(),
            workspace.path().to_path_buf(),
        )
        .await;
        let app = router().with_state(state);

        // Invalid parent_thread_id returns 400.
        let bad_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/review/capabilities?parent_thread_id=not-a-uuid")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);

        // Without parent_thread_id, author is null.
        let no_author_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/review/capabilities")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(no_author_resp.status(), StatusCode::OK);
        let no_author_bytes = axum::body::to_bytes(no_author_resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let no_author_json: serde_json::Value = serde_json::from_slice(&no_author_bytes).unwrap();
        assert!(no_author_json["author"].is_null());

        // Author resolution across CodingAgentSettingsChanged, ContextCaptured (producer/channel),
        // and MessageReceived, plus CodingAgentBillingObserved -> native_billing_is_plan.
        let pi_parent = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO thread_summaries (thread_id, title, state, source, coding_agent) \
             VALUES ($1, 'Pi parent', 'active', 'coding_agent', 'pi')",
        )
        .bind(pi_parent)
        .execute(engine.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO events (id, event_type, thread_id, payload) \
             VALUES ($1, 'MessageReceived', $2, $3)",
        )
        .bind(Uuid::new_v4())
        .bind(pi_parent)
        .bind(serde_json::json!({ "text": "hi", "model": "claude-opus-5-5" }))
        .execute(engine.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO events (id, event_type, thread_id, payload) \
             VALUES ($1, 'CodingAgentSettingsChanged', $2, $3)",
        )
        .bind(Uuid::new_v4())
        .bind(pi_parent)
        .bind(serde_json::json!({ "coding_agent": "pi", "model": "gemini-4-neon" }))
        .execute(engine.pool())
        .await
        .unwrap();

        // Latest CodingAgentBillingObserved sets claude-code native_billing_is_plan = true.
        sqlx::query(
            "INSERT INTO events (id, event_type, thread_id, payload) \
             VALUES ($1, 'CodingAgentBillingObserved', $2, $3)",
        )
        .bind(Uuid::new_v4())
        .bind(pi_parent)
        .bind(serde_json::json!({
            "coding_agent": "claude-code",
            "launch_id": Uuid::new_v4(),
            "attribution": {
                "status": "known",
                "provider": "anthropic-subscription",
                "source": "claude-initialize"
            },
            "billing_mode": "plan"
        }))
        .execute(engine.pool())
        .await
        .unwrap();

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/review/capabilities?parent_thread_id={pi_parent}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        if let Ok(fixture_path) = std::env::var("LUCIDOS_WRITE_REVIEW_CAPABILITIES_FIXTURE") {
            std::fs::write(fixture_path, &bytes).unwrap();
        }
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["author"]["coding_agent"], "pi");
        assert_eq!(body["author"]["model"], "gemini-4-neon");
        assert_eq!(body["author"]["model_family"], "google");

        let harnesses = body["harnesses"].as_array().expect("harnesses array");
        assert_eq!(harnesses.len(), CodingAgent::ALL.len());
        for harness in harnesses {
            assert!(harness.get("coding_agent").is_some());
            assert!(harness.get("installed_and_usable").is_some());
            assert!(harness.get("review_unavailable_reason").is_some());
            assert!(harness.get("native_billing_is_plan").is_some());
            assert!(harness["models"].is_array());
            for model in harness["models"].as_array().unwrap() {
                assert!(model["model"].is_string());
                assert!(model["model_family"].is_string());
                assert!(model["efforts"].is_array());
                assert!(model.get("route_provider").is_some());
                assert!(model.get("route_is_plan").is_some());
            }
        }
        let codex = harnesses
            .iter()
            .find(|h| h["coding_agent"] == "codex")
            .unwrap();
        assert_eq!(
            codex["review_unavailable_reason"],
            crate::runtime::review_roster::CODEX_REVIEW_UNAVAILABLE
        );
        assert!(codex["models"].as_array().unwrap().is_empty());
        let claude = harnesses
            .iter()
            .find(|h| h["coding_agent"] == "claude-code")
            .unwrap();
        assert_eq!(claude["native_billing_is_plan"], true);

        // Verify ContextCaptured (both producer and legacy channel) and MessageReceived fallbacks.
        let producer_parent = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO events (id, event_type, thread_id, payload) \
             VALUES ($1, 'ContextCaptured', $2, $3)",
        )
        .bind(Uuid::new_v4())
        .bind(producer_parent)
        .bind(serde_json::json!({ "producer": "pi", "model": "gpt-6.2-sol" }))
        .execute(engine.pool())
        .await
        .unwrap();
        let prod_author =
            resolve_parent_author(engine.pool(), engine.agent_registry(), producer_parent)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(prod_author.coding_agent, Some(CodingAgent::Pi));
        assert_eq!(prod_author.model.as_deref(), Some("gpt-6.2-sol"));
        assert_eq!(prod_author.model_family.as_deref(), Some("openai"));

        let legacy_channel_parent = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO thread_summaries (thread_id, title, state, source, coding_agent) \
             VALUES ($1, 'Legacy CC', 'active', 'coding_agent', 'claude-code')",
        )
        .bind(legacy_channel_parent)
        .execute(engine.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO events (id, event_type, thread_id, payload) \
             VALUES ($1, 'ContextCaptured', $2, $3)",
        )
        .bind(Uuid::new_v4())
        .bind(legacy_channel_parent)
        .bind(serde_json::json!({ "channel": "claude_code", "model": "claude-opus-5-5" }))
        .execute(engine.pool())
        .await
        .unwrap();
        let legacy_author = resolve_parent_author(
            engine.pool(),
            engine.agent_registry(),
            legacy_channel_parent,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(legacy_author.coding_agent, Some(CodingAgent::ClaudeCode));
        assert_eq!(legacy_author.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(legacy_author.model_family.as_deref(), Some("anthropic"));

        let msg_parent = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO events (id, event_type, thread_id, payload) \
             VALUES ($1, 'MessageReceived', $2, $3)",
        )
        .bind(Uuid::new_v4())
        .bind(msg_parent)
        .bind(serde_json::json!({ "text": "review", "model": "grok-4.6" }))
        .execute(engine.pool())
        .await
        .unwrap();
        let msg_author = resolve_parent_author(engine.pool(), engine.agent_registry(), msg_parent)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(msg_author.model.as_deref(), Some("grok-4.6"));
        assert_eq!(msg_author.model_family.as_deref(), Some("xai"));

        // Main-turn ContextCaptured wins over a newer unapplied CodingAgentSettingsChanged,
        // ignores the "default" model sentinel, and ignores nested/auxiliary captures.
        let precedence_parent = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO thread_summaries (thread_id, title, state, source, coding_agent) \
             VALUES ($1, 'Precedence', 'active', 'coding_agent', 'pi')",
        )
        .bind(precedence_parent)
        .execute(engine.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO events (id, event_type, thread_id, payload) \
             VALUES ($1, 'ContextCaptured', $2, $3)",
        )
        .bind(Uuid::new_v4())
        .bind(precedence_parent)
        .bind(serde_json::json!({ "producer": "pi", "model": "gemini-4-neon" }))
        .execute(engine.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO events (id, event_type, thread_id, payload) \
             VALUES ($1, 'ContextCaptured', $2, $3)",
        )
        .bind(Uuid::new_v4())
        .bind(precedence_parent)
        .bind(serde_json::json!({
            "producer": "pi",
            "model": "claude-haiku-5-5",
            "parent_tool_use_id": "toolu_nested"
        }))
        .execute(engine.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO events (id, event_type, thread_id, payload) \
             VALUES ($1, 'ContextCaptured', $2, $3)",
        )
        .bind(Uuid::new_v4())
        .bind(precedence_parent)
        .bind(serde_json::json!({
            "producer": "pi",
            "model": "gpt-6-luna",
            "purpose": "auxiliary"
        }))
        .execute(engine.pool())
        .await
        .unwrap();
        // An unapplied user pick carries `actor` and must not outrank the last run's capture.
        sqlx::query(
            "INSERT INTO events (id, event_type, thread_id, payload) \
             VALUES ($1, 'CodingAgentSettingsChanged', $2, $3)",
        )
        .bind(Uuid::new_v4())
        .bind(precedence_parent)
        .bind(serde_json::json!({
            "coding_agent": "pi",
            "model": "gpt-6.2-sol",
            "actor": { "type": "device", "device_id": "test-device", "mode": "human" }
        }))
        .execute(engine.pool())
        .await
        .unwrap();
        // Switching thread_summaries.coding_agent before a new turn runs must not pair the new
        // harness with the earlier Pi capture's model.
        sqlx::query(
            "UPDATE thread_summaries SET coding_agent = 'claude-code' WHERE thread_id = $1",
        )
        .bind(precedence_parent)
        .execute(engine.pool())
        .await
        .unwrap();
        let prec_author =
            resolve_parent_author(engine.pool(), engine.agent_registry(), precedence_parent)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(prec_author.coding_agent, Some(CodingAgent::Pi));
        assert_eq!(prec_author.model.as_deref(), Some("gemini-4-neon"));
        assert_eq!(prec_author.model_family.as_deref(), Some("google"));

        // Once a new turn starts, its applied CodingAgentSettingsChanged (no `actor`) outranks
        // the older capture even before the new turn emits its first ContextCaptured.
        sqlx::query(
            "INSERT INTO events (id, event_type, thread_id, payload) \
             VALUES ($1, 'CodingAgentSettingsChanged', $2, $3)",
        )
        .bind(Uuid::new_v4())
        .bind(precedence_parent)
        .bind(serde_json::json!({
            "coding_agent": "pi",
            "model": "gpt-6.2-sol",
            "request_event_id": Uuid::new_v4().to_string()
        }))
        .execute(engine.pool())
        .await
        .unwrap();
        let applied_author =
            resolve_parent_author(engine.pool(), engine.agent_registry(), precedence_parent)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(applied_author.coding_agent, Some(CodingAgent::Pi));
        assert_eq!(applied_author.model.as_deref(), Some("gpt-6.2-sol"));
        assert_eq!(applied_author.model_family.as_deref(), Some("openai"));

        // "default" sentinel in CodingAgentSettingsChanged is ignored rather than emitting
        // model="default" / model_family="default", and does not mask earlier ContextCaptured.
        let default_cc_parent = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO thread_summaries (thread_id, title, state, source, coding_agent) \
             VALUES ($1, 'Default CC', 'active', 'coding_agent', 'claude-code')",
        )
        .bind(default_cc_parent)
        .execute(engine.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO events (id, event_type, thread_id, payload) \
             VALUES ($1, 'CodingAgentSettingsChanged', $2, $3)",
        )
        .bind(Uuid::new_v4())
        .bind(default_cc_parent)
        .bind(serde_json::json!({ "coding_agent": "claude-code", "model": "default" }))
        .execute(engine.pool())
        .await
        .unwrap();
        let default_cc_author =
            resolve_parent_author(engine.pool(), engine.agent_registry(), default_cc_parent)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(
            default_cc_author.coding_agent,
            Some(CodingAgent::ClaudeCode)
        );
        assert_eq!(default_cc_author.model, None);
        assert_ne!(default_cc_author.model_family.as_deref(), Some("default"));

        sqlx::query(
            "INSERT INTO events (id, event_type, thread_id, payload) \
             VALUES ($1, 'ContextCaptured', $2, $3)",
        )
        .bind(Uuid::new_v4())
        .bind(default_cc_parent)
        .bind(serde_json::json!({ "producer": "claude_code", "model": "claude-opus-5-5" }))
        .execute(engine.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO events (id, event_type, thread_id, payload) \
             VALUES ($1, 'CodingAgentSettingsChanged', $2, $3)",
        )
        .bind(Uuid::new_v4())
        .bind(default_cc_parent)
        .bind(serde_json::json!({ "coding_agent": "claude-code", "model": "default" }))
        .execute(engine.pool())
        .await
        .unwrap();
        let resolved_cc_author =
            resolve_parent_author(engine.pool(), engine.agent_registry(), default_cc_parent)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(resolved_cc_author.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(
            resolved_cc_author.model_family.as_deref(),
            Some("anthropic")
        );

        drop(engine);
        crate::test_support::teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn review_spawn_slots_validates_syntax_conflicts_delta_override_and_codex_ban() {
        let (_pool, db) = crate::test_support::setup_test_db().await;
        let (engine, workspace) = crate::test_support::boot_mock_engine(&db).await;
        let (repo_dir, base, head) = init_temp_repo();
        let repo = RepositoryStore::register(
            engine.pool(),
            &engine.event_bus,
            "slots-test-repo",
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

        // An explicit panel runs even on an empty delta from a clean base.
        let clean_child = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO thread_summaries \
             (thread_id, parent_thread_id, title, state, status, coding_agent_review, \
              review_base_sha, review_head_sha, coding_agent) \
             VALUES ($1, $2, 'Review #1 (Claude)', 'active', 'idle', TRUE, $3, $4, 'claude-code')",
        )
        .bind(clean_child)
        .bind(parent)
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
        .bind(clean_child)
        .bind(serde_json::json!({
            "text": "Claude review: verdict returned (1 changed files, 0 findings)\nSummary: clean.\nNo findings."
        }))
        .execute(engine.pool())
        .await
        .unwrap();

        let state = crate::api::permission_requests::tests::permission_test_state(
            engine.clone(),
            workspace.path().to_path_buf(),
        )
        .await;
        let app = router().with_state(state);

        // 400 on empty slots, slots + families, slots + reviewers, or bad syntax.
        for bad_body in [
            serde_json::json!({
                "parent_thread_id": parent.to_string(),
                "base": base,
                "head": head,
                "slots": [],
            }),
            serde_json::json!({
                "parent_thread_id": parent.to_string(),
                "base": base,
                "head": head,
                "families": ["pi"],
                "slots": [{ "coding_agent": "pi", "model": "gemini-4-neon", "effort": "medium" }],
            }),
            serde_json::json!({
                "parent_thread_id": parent.to_string(),
                "base": base,
                "head": head,
                "reviewers": 1,
                "slots": [{ "coding_agent": "pi", "model": "gemini-4-neon", "effort": "medium" }],
            }),
            serde_json::json!({
                "parent_thread_id": parent.to_string(),
                "base": base,
                "head": head,
                "slots": [{ "coding_agent": "pi", "model": "", "effort": "medium" }],
            }),
            serde_json::json!({
                "parent_thread_id": parent.to_string(),
                "base": base,
                "head": head,
                "slots": [{ "coding_agent": "pi", "model": "gemini-4-neon", "effort": "bad effort" }],
            }),
            serde_json::json!({
                "parent_thread_id": parent.to_string(),
                "base": base,
                "head": head,
                "slots": [
                    { "coding_agent": "pi", "model": "gemini-4-neon", "effort": "medium" },
                    { "coding_agent": "pi", "model": "gemini-4-neon", "effort": "MEDIUM" },
                ],
            }),
            serde_json::json!({
                "parent_thread_id": parent.to_string(),
                "base": base,
                "head": head,
                "slots": (0..=MAX_EXPLICIT_REVIEW_SLOTS)
                    .map(|i| serde_json::json!({
                        "coding_agent": "pi",
                        "model": format!("model-{i}"),
                        "effort": "medium"
                    }))
                    .collect::<Vec<_>>(),
            }),
        ] {
            let resp = app
                .clone()
                .oneshot(spawn_request(Some(parent), &bad_body))
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "body={bad_body}");
        }

        let codex_delta_body = serde_json::json!({
            "parent_thread_id": parent.to_string(),
            "base": base,
            "head": base,
            "scope": "delta",
            "slots": [{ "coding_agent": "codex", "model": "gpt-6.2-sol", "effort": "high" }],
        });
        let resp = app
            .oneshot(spawn_request(Some(parent), &codex_delta_body))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let parsed: ReviewSpawnResponse = serde_json::from_slice(&bytes).unwrap();
        assert!(
            !parsed.skipped,
            "non-empty slots must set explicit_override=true on scope=delta"
        );
        assert!(parsed.spawned.is_empty());
        assert_eq!(
            parsed
                .unavailable
                .iter()
                .find(|u| u.coding_agent == CodingAgent::Codex)
                .map(|u| u.reason.as_str()),
            Some(crate::runtime::review_roster::CODEX_REVIEW_UNAVAILABLE)
        );

        drop(engine);
        crate::test_support::teardown_test_db(&db).await;
    }

    #[test]
    fn validate_review_slots_rejects_effort_alias_duplicates() {
        let slots = [
            ReviewSlotRequest {
                coding_agent: CodingAgent::Copilot,
                model: "fusion".to_string(),
                effort: "standard".to_string(),
            },
            ReviewSlotRequest {
                coding_agent: CodingAgent::Copilot,
                model: "fusion".to_string(),
                effort: "medium".to_string(),
            },
        ];
        let err = validate_review_slots_with_normalizer(
            Some(&slots),
            None,
            None,
            |agent, model, effort| {
                if agent == CodingAgent::Copilot
                    && model == "fusion"
                    && effort.eq_ignore_ascii_case("standard")
                {
                    Some("medium".to_string())
                } else {
                    Some(effort.to_string())
                }
            },
        )
        .expect_err("effort alias duplicate must be rejected");
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
    }
}

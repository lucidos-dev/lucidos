use tokio_util::sync::CancellationToken;

use super::*;
use crate::core::changes_projection::SearchableChange;
use crate::core::list_user_data_files;
use crate::engine::text_search::{TextSearchMode, TextSearchResponse};
use crate::engine::thread_search::recency_boost;
use crate::engine::title_match::{title_rank, TitleRank};

#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    pub q: Option<String>,
    #[serde(default = "default_category")]
    pub category: String,
    pub limit: Option<usize>,
}

fn default_category() -> String {
    "all".to_string()
}

const ALL_TAB_LIMIT: usize = 5;
const CATEGORY_LIMIT: usize = 50;

fn result_limit(is_all: bool, requested: Option<usize>) -> usize {
    let default = if is_all {
        ALL_TAB_LIMIT
    } else {
        CATEGORY_LIMIT
    };
    requested.unwrap_or(default).clamp(1, CATEGORY_LIMIT)
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchResultItem {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub category: String,
    pub score: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_activity: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct SearchResponse {
    pub results: HashMap<String, Vec<SearchResultItem>>,
}

pub(super) async fn search(
    State(state): State<AppState>,
    Query(query): Query<SearchQuery>,
) -> Result<Json<SearchResponse>, (StatusCode, String)> {
    let q = query.q.as_deref().unwrap_or("").trim().to_string();
    let category = query.category.as_str();
    let limit = result_limit(category == "all", query.limit);

    let mut results: HashMap<String, Vec<SearchResultItem>> = HashMap::new();

    match category {
        "all" => {
            let (threads, files, apps, triggers, changes) = tokio::join!(
                search_threads_internal(&state, &q, limit),
                search_files(&state.workspace_path, &q, limit),
                search_apps_internal(&state, &q, limit),
                search_triggers_internal(&state, &q, limit),
                search_changes_internal(&state, &q, limit),
            );
            results.insert(
                "threads".into(),
                threads.map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?,
            );
            results.insert(
                "files".into(),
                files.map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?,
            );
            results.insert(
                "apps".into(),
                apps.map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?,
            );
            results.insert(
                "triggers".into(),
                triggers.map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?,
            );
            results.insert(
                "changes".into(),
                changes.map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?,
            );
        }
        "threads" => {
            let items = search_threads_internal(&state, &q, limit)
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
            results.insert("threads".into(), items);
        }
        "files" => {
            let items = search_files(&state.workspace_path, &q, limit)
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
            results.insert("files".into(), items);
        }
        "apps" => {
            let items = search_apps_internal(&state, &q, limit)
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
            results.insert("apps".into(), items);
        }
        "triggers" => {
            let items = search_triggers_internal(&state, &q, limit)
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
            results.insert("triggers".into(), items);
        }
        "settings" => {
            results.insert("settings".into(), Vec::new());
        }
        "changes" => {
            let items = search_changes_internal(&state, &q, limit)
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
            results.insert("changes".into(), items);
        }
        other => {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("Unknown category: {}", other),
            ));
        }
    }

    Ok(Json(SearchResponse { results }))
}

fn rank_lexical(items: Vec<SearchResultItem>, query: &str, limit: usize) -> Vec<SearchResultItem> {
    let mut ranked: Vec<(TitleRank, SearchResultItem)> = items
        .into_iter()
        .map(|mut item| {
            let ts = item
                .last_activity
                .as_deref()
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.with_timezone(&chrono::Utc));
            item.score = recency_boost(item.score, ts);
            (title_rank(&item.title, query), item)
        })
        .collect();
    ranked.sort_by(|(a_rank, a), (b_rank, b)| {
        TitleRank::best_first(a_rank, b_rank).then_with(|| b.score.total_cmp(&a.score))
    });
    ranked
        .into_iter()
        .take(limit)
        .map(|(_, item)| item)
        .collect()
}

fn thread_summary_to_item(
    info: &crate::core::store::ThreadSummary,
    score: f64,
) -> SearchResultItem {
    SearchResultItem {
        id: info.thread_id.clone(),
        title: info.title.clone(),
        subtitle: info.channel.clone(),
        category: "threads".into(),
        score,
        last_activity: Some(info.last_activity.to_rfc3339()),
    }
}

async fn search_threads_internal(
    state: &AppState,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchResultItem>, String> {
    let store = state.engine.event_store();

    if query.is_empty() {
        let threads = store
            .get_recent_threads(limit as i64)
            .await
            .map_err(|e| format!("Thread search failed: {}", e))?;
        return Ok(threads
            .into_iter()
            .take(limit)
            .map(|t| thread_summary_to_item(&t, 1.0))
            .collect());
    }

    let results =
        crate::engine::thread_search::combined_thread_search(&state.engine, query, limit as i64)
            .await
            .map_err(|e| format!("Thread search failed: {}", e))?;
    // INVARIANT: `limit` bounds each ARM inside the merge, not the merge, so two arms that
    // agree on nothing yield up to twice it and this category would out-fill
    // every sibling in the palette. Truncated here, like `files` / `apps` /
    // `triggers` / `changes` each do in their own `*_internal`. The merge has
    // already ranked, so the cut keeps the best hits.
    Ok(results
        .into_iter()
        .map(|r| thread_summary_to_item(&r.info, r.score))
        .take(limit)
        .collect())
}

async fn search_files(
    workspace_path: &std::path::Path,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchResultItem>, String> {
    let workspace_path = workspace_path.to_path_buf();
    let query = query.to_string();
    let walk = move || {
        list_user_data_files(&workspace_path).map(|files| {
            let paths = files.into_iter().map(|(relative, _)| relative).collect();
            file_hits(paths, &query, limit)
        })
    };
    tokio::task::spawn_blocking(walk)
        .await
        .map_err(|e| format!("File listing task failed: {e}"))?
        .map_err(|e| format!("File listing failed: {e}"))
}

fn file_hits(paths: Vec<String>, query: &str, limit: usize) -> Vec<SearchResultItem> {
    let query_lower = query.to_lowercase();
    let matches = paths
        .into_iter()
        .map(|path| {
            let filename = std::path::Path::new(&path)
                .file_name()
                .map(|f| f.to_string_lossy().to_string())
                .unwrap_or_else(|| path.clone());
            SearchResultItem {
                id: path.clone(),
                title: filename,
                subtitle: path,
                category: "files".into(),
                score: 1.0,
                last_activity: None,
            }
        })
        .filter(|item| {
            query_lower.is_empty()
                || item.title.to_lowercase().contains(&query_lower)
                || item.subtitle.to_lowercase().contains(&query_lower)
        })
        .collect();
    rank_lexical(matches, query, limit)
}

async fn search_apps_internal(
    state: &AppState,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchResultItem>, String> {
    search_apps(&state.app_manager, query, limit).await
}

async fn search_apps(
    app_manager: &std::sync::Arc<crate::core::AppManager>,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchResultItem>, String> {
    let apps = app_manager
        .list_apps_async()
        .await
        .map_err(|e| format!("App listing failed: {}", e))?;

    let query_lower = query.to_lowercase();
    let matches = apps
        .into_iter()
        .filter(|app| {
            query_lower.is_empty()
                || app.name.to_lowercase().contains(&query_lower)
                || app.description.to_lowercase().contains(&query_lower)
        })
        .map(|app| SearchResultItem {
            id: app.id,
            title: app.name,
            subtitle: app.description,
            category: "apps".into(),
            score: 1.0,
            last_activity: None,
        })
        .collect();
    Ok(rank_lexical(matches, query, limit))
}

async fn search_triggers_internal(
    state: &AppState,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchResultItem>, String> {
    let triggers = state.scheduler.list_trigger_configs().await;

    let query_lower = query.to_lowercase();
    let matches = triggers
        .into_iter()
        .filter(|t| query_lower.is_empty() || t.name.to_lowercase().contains(&query_lower))
        .map(|t| SearchResultItem {
            id: t.id,
            title: t.name,
            subtitle: t.schedule.join(", "),
            category: "triggers".into(),
            score: 1.0,
            last_activity: None,
        })
        .collect();
    Ok(rank_lexical(matches, query, limit))
}

async fn search_changes_internal(
    state: &AppState,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchResultItem>, String> {
    let proj = state.engine.changes();
    let changes = if query.is_empty() {
        let (pending, applied) =
            tokio::join!(proj.list_pending(), proj.list_recently_applied(15, None));
        let pending = pending.map_err(|e| format!("DB error listing pending changes: {e}"))?;
        let applied = applied.map_err(|e| format!("DB error listing applied changes: {e}"))?;
        pending.into_iter().chain(applied).map(Into::into).collect()
    } else {
        proj.list_searchable()
            .await
            .map_err(|e| format!("DB error searching changes: {e}"))?
    };
    Ok(change_hits(changes, query, limit))
}

fn change_hits(changes: Vec<SearchableChange>, query: &str, limit: usize) -> Vec<SearchResultItem> {
    let query_lower = query.to_lowercase();
    let matches = changes
        .into_iter()
        .filter(|c| {
            query_lower.is_empty()
                || c.description.to_lowercase().contains(&query_lower)
                || c.branch_name.to_lowercase().contains(&query_lower)
        })
        .map(|c| SearchResultItem {
            id: c.id.to_string(),
            subtitle: format!(
                "{} - {}",
                c.branch_name,
                c.status.as_str().replace('_', " ")
            ),
            title: c.description,
            category: "changes".into(),
            score: 1.0,
            last_activity: Some(c.created_at.to_rfc3339()),
        })
        .collect();
    rank_lexical(matches, query, limit)
}

#[derive(Debug, Deserialize)]
pub(super) struct TextSearchQuery {
    q: Option<String>,
    mode: TextSearchMode,
}

pub(super) async fn search_text(
    State(state): State<AppState>,
    Query(query): Query<TextSearchQuery>,
) -> Result<Json<TextSearchResponse>, ApiError> {
    // INVARIANT: Axum drops the handler future when the client aborts, so a superseded
    // keystroke cancels the blocking scan it started.
    let cancelled = CancellationToken::new();
    let _cancel_on_drop = cancelled.clone().drop_guard();
    let workspace_path = state.workspace_path.clone();
    let q = query.q.unwrap_or_default();
    let context_service = state
        .engine
        .context_service()
        .cloned()
        .ok_or_else(|| ApiError::internal("ContextService not registered"))?;
    let response = tokio::task::spawn_blocking(move || {
        context_service.search_workspace_text(&workspace_path, &q, query.mode, &cancelled)
    })
    .await
    .map_err(|e| ApiError::internal(format!("Text search task failed: {e}")))?
    .map_err(|e| ApiError::internal(format!("Text search failed: {e}")))?;
    Ok(Json(response))
}

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/search", get(search))
        .route("/search/text", get(search_text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::changes::ChangeStatus;

    #[test]
    fn search_apps_offloads_discovery_and_finds_no_widgets() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let bus = crate::test_support::offline_event_bus();
            let tmp = tempfile::tempdir().unwrap();
            let manager =
                std::sync::Arc::new(crate::core::AppManager::create_for_test(tmp.path()).unwrap());
            crate::core::apps::tests::app_and_widget(&manager, &bus).await;

            let (release, hold) = tokio::sync::oneshot::channel::<()>();
            let blocker = tokio::task::spawn_blocking(move || hold.blocking_recv());
            let mut scan = std::pin::pin!(search_apps(&manager, "", 50));
            let queued = futures::poll!(&mut scan).is_pending();
            release.send(()).unwrap();
            blocker.await.unwrap().unwrap();
            assert!(queued, "the scan must wait for the blocking pool");

            let ids: Vec<String> = scan.await.unwrap().into_iter().map(|hit| hit.id).collect();
            assert_eq!(ids, vec!["habit-tracker".to_string()]);
            assert!(search_apps(&manager, "fare", 50).await.unwrap().is_empty());
        });
    }

    #[test]
    fn a_category_defaults_to_its_page_and_all_to_its_slice() {
        assert_eq!(result_limit(true, None), ALL_TAB_LIMIT);
        assert_eq!(result_limit(false, None), CATEGORY_LIMIT);
    }

    #[test]
    fn a_requested_limit_is_honoured_within_bounds() {
        assert_eq!(result_limit(false, Some(5)), 5);
        assert_eq!(result_limit(false, Some(0)), 1);
        assert_eq!(result_limit(true, Some(10_000)), CATEGORY_LIMIT);
    }

    fn titles(items: &[SearchResultItem]) -> Vec<&str> {
        items.iter().map(|i| i.title.as_str()).collect()
    }

    #[test]
    fn the_best_title_survives_the_cap_even_when_it_lists_last() {
        let paths = (0..8)
            .map(|i| format!("artifacts/old/my-settings-backup-{i}.txt"))
            .chain(["artifacts/zzz/settings".to_string()])
            .collect();
        let hits = file_hits(paths, "settings", 5);
        assert_eq!(hits.len(), 5);
        assert_eq!(hits[0].title, "settings");
    }

    #[test]
    fn a_short_title_outranks_a_long_one_at_the_same_level() {
        let paths = vec![
            "artifacts/settings-system-after-dark.png".to_string(),
            "artifacts/settings.md".to_string(),
        ];
        assert_eq!(
            titles(&file_hits(paths, "settings", 5)),
            ["settings.md", "settings-system-after-dark.png"]
        );
    }

    #[test]
    fn a_path_only_match_ranks_below_every_title_match() {
        let paths = vec![
            "artifacts/settings/readme.md".to_string(),
            "artifacts/notes/TimeoutSettings.ts".to_string(),
        ];
        assert_eq!(
            titles(&file_hits(paths, "settings", 5)),
            ["TimeoutSettings.ts", "readme.md"]
        );
    }

    #[test]
    fn file_search_walks_on_the_blocking_pool_and_skips_build_output() {
        let tmp = tempfile::tempdir().unwrap();
        for path in [
            "apps/demo/node_modules/pkg/settings.js",
            "apps/demo/.venv/lib/settings.py",
            "apps/demo/scripts/settings.pyc",
            "apps/demo/scripts/settings.py",
        ] {
            let file = tmp.path().join("data").join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "x").unwrap();
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let (release, hold) = tokio::sync::oneshot::channel::<()>();
            let blocker = tokio::task::spawn_blocking(move || hold.blocking_recv());
            let mut walk = std::pin::pin!(search_files(tmp.path(), "settings", 5));
            let early = futures::poll!(&mut walk);
            release.send(()).unwrap();
            blocker.await.unwrap().unwrap();
            assert!(early.is_pending(), "the walk must wait for the pool");
            assert_eq!(titles(&walk.await.unwrap()), ["settings.py"]);
        });
    }

    #[test]
    fn an_empty_query_keeps_the_listing_order() {
        let paths = vec!["artifacts/b.md".to_string(), "artifacts/a.md".to_string()];
        assert_eq!(titles(&file_hits(paths, "", 5)), ["b.md", "a.md"]);
    }

    fn change(title: &str, status: ChangeStatus, days_ago: i64) -> SearchableChange {
        SearchableChange {
            id: uuid::Uuid::new_v4(),
            description: title.into(),
            branch_name: "lucidos-branch".into(),
            status,
            created_at: chrono::Utc::now() - chrono::Duration::days(days_ago),
        }
    }

    #[test]
    fn change_search_finds_the_oldest_and_the_set_aside() {
        let mut changes: Vec<_> = (0..40)
            .map(|n| change("Add a button", ChangeStatus::Applied, n))
            .collect();
        changes.push(change("Fix the login page", ChangeStatus::Applied, 400));
        changes.push(change("Try a login form", ChangeStatus::SetAside, 30));
        let hits = change_hits(changes, "LOGIN", 5);
        let mut found = titles(&hits);
        found.sort_unstable();
        assert_eq!(found, ["Fix the login page", "Try a login form"]);
        assert!(hits.iter().any(|h| h.subtitle.ends_with("- set aside")));
    }

    #[test]
    fn change_search_folds_case_outside_ascii_and_takes_symbols_literally() {
        let changes = vec![
            change("Økonomi page", ChangeStatus::Applied, 1),
            change("Show 100% when done", ChangeStatus::Applied, 1),
        ];
        assert_eq!(
            titles(&change_hits(changes.clone(), "økonomi", 5)),
            ["Økonomi page"]
        );
        assert_eq!(
            titles(&change_hits(changes, "%", 5)),
            ["Show 100% when done"]
        );
    }

    #[test]
    fn change_search_matches_the_branch_name() {
        let changes = vec![change("Add a button", ChangeStatus::Pending, 1)];
        assert_eq!(change_hits(changes, "lucidos-bra", 5).len(), 1);
    }
}

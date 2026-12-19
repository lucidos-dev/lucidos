use std::collections::HashMap;
#[cfg(test)]
use std::path::Path;

use sqlx::PgPool;

pub use lucidos_core::ports::memory::{
    file_older_than, judge_use, FootprintItem, FootprintLimits, FootprintSection, ItemKind,
    ItemUsage, LastUse, McpThreadUse, SectionWhen, SystemPromptArea, UseEvidence, UseVerdict,
    WorkspacePromptFootprint,
};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

struct UseSource {
    id: &'static str,
    filter: &'static str,
    thread_scoped: bool,
}

const APP_OPENS: UseSource = UseSource {
    id: "aggregate_id",
    filter: "event_type = 'AppOpened'",
    thread_scoped: false,
};

const WIDGET_SHOWINGS: UseSource = UseSource {
    id: "payload->>'app_id'",
    filter: "event_type IN ('WidgetShown', 'ResponseGenerated')",
    thread_scoped: true,
};

const KNOWHOW_LOADS: UseSource = UseSource {
    id: "CASE \
           WHEN event_type = 'KnowhowRead' THEN aggregate_id \
           WHEN payload->>'name' = 'load_knowhow' THEN payload->'args'->>'id' \
           ELSE regexp_replace(regexp_replace(payload->'args'->>'path', \
                  '^(data/)?knowhow/(.*)\\.md$', '\\2'), \
                  '^(data/)?apps/([^/]+)/knowhow/(.*)\\.md$', '\\2/\\3') \
         END",
    filter: "event_type = 'KnowhowRead' \
             OR (event_type = 'ToolCalled' AND (payload->>'name' = 'load_knowhow' \
                 OR (payload->>'name' = 'read_file' AND NOT payload->'args' ? 'repo' \
                     AND payload->'args'->>'path' ~ '(^|/)knowhow/.*\\.md$')))",
    thread_scoped: true,
};

/// INVARIANT: The newest use per id, and whether the record covers the whole window.
///
/// It covers the window once its oldest row is older than the window, since
/// uses before the event existed were never recorded. Thread-scoped evidence
/// also needs no `ThreadsDeleted` inside the window: a deleted thread took its
/// uses with it, so a missing use proves nothing.
async fn use_evidence(
    pool: &PgPool,
    source: &UseSource,
    days: u32,
) -> Result<UseEvidence, BoxError> {
    let UseSource {
        id,
        filter,
        thread_scoped,
    } = source;
    let last_use_sql = format!(
        "SELECT {id}, \
                floor(EXTRACT(EPOCH FROM now() - max(created)) / 86400)::bigint, \
                max(created) >= now() - make_interval(days => $1) \
         FROM events WHERE ({filter}) AND {id} IS NOT NULL GROUP BY {id}"
    );
    let rows: Vec<(String, i64, bool)> = sqlx::query_as(&last_use_sql)
        .bind(days as i32)
        .fetch_all(pool)
        .await?;
    let covers_sql = format!(
        "SELECT coalesce((SELECT min(created) FROM events WHERE ({filter})) \
                         <= now() - make_interval(days => $1), false) \
            AND NOT ($2 AND EXISTS (SELECT 1 FROM events WHERE event_type = 'ThreadsDeleted' \
                                    AND created >= now() - make_interval(days => $1)))"
    );
    let covers_window: bool = sqlx::query_scalar(&covers_sql)
        .bind(days as i32)
        .bind(thread_scoped)
        .fetch_one(pool)
        .await?;
    Ok(UseEvidence {
        last_use: rows
            .into_iter()
            .map(|(id, days_ago, in_window)| {
                (
                    id,
                    LastUse {
                        days_ago,
                        in_window,
                    },
                )
            })
            .collect(),
        covers_window,
    })
}

pub async fn app_open_evidence(pool: &PgPool, days: u32) -> Result<UseEvidence, BoxError> {
    use_evidence(pool, &APP_OPENS, days).await
}

pub async fn widget_use_evidence(
    pool: &PgPool,
    days: u32,
    dashboard_tile_app_ids: &[String],
) -> Result<UseEvidence, BoxError> {
    let mut evidence = use_evidence(pool, &WIDGET_SHOWINGS, days).await?;
    for app_id in dashboard_tile_app_ids {
        let today = LastUse {
            days_ago: 0,
            in_window: true,
        };
        evidence.last_use.insert(app_id.clone(), today);
    }
    for (app_id, used) in widget_embed_uses(pool, days).await? {
        let newer = evidence
            .last_use
            .get(&app_id)
            .is_none_or(|known| used.days_ago < known.days_ago);
        if newer {
            evidence.last_use.insert(app_id, used);
        }
    }
    Ok(evidence)
}

async fn widget_embed_uses(pool: &PgPool, days: u32) -> Result<HashMap<String, LastUse>, BoxError> {
    let rows: Vec<(String, i64, bool)> = sqlx::query_as(
        "SELECT payload->>'text', \
                floor(EXTRACT(EPOCH FROM now() - created) / 86400)::bigint, \
                created >= now() - make_interval(days => $1) \
         FROM events WHERE event_type = 'ResponseGenerated' AND payload->>'text' LIKE '%](app:%'",
    )
    .bind(days as i32)
    .fetch_all(pool)
    .await?;
    let mut uses: HashMap<String, LastUse> = HashMap::new();
    for (text, days_ago, in_window) in rows {
        for found in crate::engine::widget_embed::scan(&text) {
            let Ok(embed) = found.embed else { continue };
            let used = LastUse {
                days_ago,
                in_window,
            };
            let newer = uses
                .get(&embed.app_id)
                .is_none_or(|known| days_ago < known.days_ago);
            if newer {
                uses.insert(embed.app_id, used);
            }
        }
    }
    Ok(uses)
}

pub async fn mcp_thread_use(
    pool: &PgPool,
    days: u32,
) -> Result<HashMap<String, McpThreadUse>, BoxError> {
    let rows: Vec<(String, i64, i64)> = sqlx::query_as(
        "SELECT server_id, \
                count(DISTINCT thread_id) FILTER (WHERE enabled), \
                count(DISTINCT thread_id) FILTER (WHERE NOT enabled) \
         FROM ( \
           SELECT payload->>'server_id' AS server_id, thread_id, TRUE AS enabled \
           FROM events WHERE event_type = 'ThreadMcpServerEnabled' \
             AND created >= now() - make_interval(days => $1) \
           UNION ALL \
           SELECT split_part(payload->>'name', '__', 2), thread_id, FALSE \
           FROM events WHERE event_type = 'ToolCalled' \
             AND payload->>'name' LIKE 'mcp\\_\\_%' \
             AND created >= now() - make_interval(days => $1) \
         ) uses \
         WHERE server_id <> '' GROUP BY server_id",
    )
    .bind(days as i32)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(server_id, enabled, called)| (server_id, McpThreadUse { enabled, called }))
        .collect())
}

pub async fn knowhow_load_evidence(pool: &PgPool, days: u32) -> Result<UseEvidence, BoxError> {
    use_evidence(pool, &KNOWHOW_LOADS, days).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_item_used_inside_the_window_is_used() {
        assert_eq!(judge_use(true, true, true), UseVerdict::Used);
        assert_eq!(judge_use(true, false, false), UseVerdict::Used);
    }

    #[test]
    fn an_item_younger_than_the_window_is_not_yet_judged() {
        assert_eq!(judge_use(false, false, true), UseVerdict::NotYetJudged);
    }

    #[test]
    fn an_old_item_before_recording_covers_the_window_is_not_yet_judged() {
        assert_eq!(judge_use(false, true, false), UseVerdict::NotYetJudged);
    }

    #[test]
    fn an_old_item_unused_for_the_whole_window_is_unused() {
        assert_eq!(judge_use(false, true, true), UseVerdict::Unused);
    }

    #[test]
    fn usage_reports_the_last_use_beside_the_verdict() {
        let evidence = UseEvidence {
            last_use: HashMap::from([(
                "habit-tracker".to_string(),
                LastUse {
                    days_ago: 90,
                    in_window: false,
                },
            )]),
            covers_window: true,
        };
        assert_eq!(
            evidence.usage_of("habit-tracker", true),
            ItemUsage {
                last_used_days_ago: Some(90),
                verdict: UseVerdict::Unused,
            }
        );
        assert_eq!(
            evidence.usage_of("never-opened", true).last_used_days_ago,
            None
        );
    }

    async fn seed(
        pool: &PgPool,
        event_type: &str,
        aggregate_id: &str,
        payload: serde_json::Value,
        days_ago: i32,
    ) {
        sqlx::query(
            "INSERT INTO events (id, aggregate, aggregate_id, event_type, payload, created) \
             VALUES ($1, 'app', $2, $3, $4, now() - make_interval(days => $5))",
        )
        .bind(uuid::Uuid::new_v4())
        .bind(aggregate_id)
        .bind(event_type)
        .bind(payload)
        .bind(days_ago)
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn app_opens_judge_against_a_window_resolved_in_sql() {
        let (pool, db_name) = crate::test_support::setup_test_db().await;

        let none = app_open_evidence(&pool, 60).await.unwrap();
        assert!(!none.covers_window, "no open ever recorded covers nothing");

        seed(
            &pool,
            "AppOpened",
            "habit-tracker",
            serde_json::json!({}),
            90,
        )
        .await;
        seed(&pool, "AppOpened", "documents", serde_json::json!({}), 3).await;
        let evidence = app_open_evidence(&pool, 60).await.unwrap();
        assert!(evidence.covers_window);
        assert_eq!(
            evidence.last_use["habit-tracker"],
            LastUse {
                days_ago: 90,
                in_window: false
            }
        );
        assert!(evidence.last_use["documents"].in_window);
        assert_eq!(
            evidence.usage_of("habit-tracker", true).verdict,
            UseVerdict::Unused
        );

        let wider = app_open_evidence(&pool, 120).await.unwrap();
        assert!(!wider.covers_window, "recording is younger than 120 days");

        crate::test_support::teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn widget_uses_and_knowhow_loads_are_keyed_by_the_id_they_name() {
        let (pool, db_name) = crate::test_support::setup_test_db().await;
        seed(
            &pool,
            "WidgetShown",
            "x",
            serde_json::json!({ "app_id": "fare-grid" }),
            2,
        )
        .await;
        seed(
            &pool,
            "ToolCalled",
            "x",
            serde_json::json!({ "name": "load_knowhow", "args": { "id": "ops/nightly" } }),
            70,
        )
        .await;
        seed(
            &pool,
            "ToolCalled",
            "x",
            serde_json::json!({ "name": "read_file", "args": { "id": "ops/other" } }),
            1,
        )
        .await;

        seed(
            &pool,
            "ResponseGenerated",
            "x",
            serde_json::json!({ "text": "Pick one: ![Fares](app:fare-picker?params={\"day\":1}), ![](app:clock) or ![v](app:Fare_grid.v2). Written `![x](app:example)`." }),
            3,
        )
        .await;
        seed(
            &pool,
            "WidgetPinned",
            "x",
            serde_json::json!({ "app_id": "old-pin" }),
            30,
        )
        .await;
        let widgets = widget_use_evidence(&pool, 60, &["inbox".to_string()])
            .await
            .unwrap();
        assert!(widgets.last_use["fare-grid"].in_window, "an old showing");
        assert!(
            widgets.last_use["fare-picker"].in_window,
            "an embed in a reply"
        );
        assert!(
            widgets.last_use["clock"].in_window,
            "a second embed in the same reply"
        );
        assert!(
            widgets.last_use["Fare_grid.v2"].in_window,
            "any id the embed grammar takes"
        );
        assert!(
            !widgets.last_use.contains_key("example"),
            "an embed in code draws nothing, so it is no use"
        );
        assert_eq!(widgets.last_use["inbox"].days_ago, 0, "a dashboard tile");
        assert!(!widgets.last_use.contains_key("old-pin"), "a pin is no use");

        seed(
            &pool,
            "ToolCalled",
            "x",
            serde_json::json!({ "name": "read_file", "args": { "path": "knowhow/ops/runbook.md" } }),
            5,
        )
        .await;
        seed(
            &pool,
            "ToolCalled",
            "x",
            serde_json::json!({ "name": "read_file", "args": { "path": "data/apps/habit-tracker/knowhow/flow.md" } }),
            6,
        )
        .await;
        seed(
            &pool,
            "KnowhowRead",
            "ops/cli-only",
            serde_json::json!({}),
            7,
        )
        .await;
        seed(
            &pool,
            "ToolCalled",
            "x",
            serde_json::json!({ "name": "read_file", "args": { "repo": "example-repo", "path": "knowhow/ops/repo-doc.md" } }),
            3,
        )
        .await;

        let knowhow = knowhow_load_evidence(&pool, 60).await.unwrap();
        assert_eq!(knowhow.last_use["ops/nightly"].days_ago, 70);
        assert!(!knowhow.last_use.contains_key("ops/other"));
        assert!(
            knowhow.last_use["ops/runbook"].in_window,
            "read_file counts"
        );
        assert!(
            knowhow.last_use["habit-tracker/flow"].in_window,
            "an app's doc maps to its id"
        );
        assert!(
            knowhow.last_use["ops/cli-only"].in_window,
            "lucidos knowhow read counts"
        );
        assert!(
            !knowhow.last_use.contains_key("ops/repo-doc"),
            "a repository's file is not the workspace's doc"
        );
        assert!(knowhow.covers_window);
        assert!(
            !widgets.covers_window,
            "a month of widget uses cannot cover sixty days"
        );

        seed(
            &pool,
            "AppOpened",
            "habit-tracker",
            serde_json::json!({}),
            90,
        )
        .await;
        seed(&pool, "ThreadsDeleted", "global", serde_json::json!({}), 1).await;
        assert!(
            !knowhow_load_evidence(&pool, 60)
                .await
                .unwrap()
                .covers_window
        );
        assert!(
            app_open_evidence(&pool, 60).await.unwrap().covers_window,
            "app opens are not thread events, so a delete leaves them whole"
        );

        crate::test_support::teardown_test_db(&db_name).await;
    }

    async fn seed_on_thread(
        pool: &PgPool,
        thread_id: uuid::Uuid,
        event_type: &str,
        payload: serde_json::Value,
        days_ago: i32,
    ) {
        sqlx::query(
            "INSERT INTO events (id, aggregate, aggregate_id, thread_id, event_type, payload, created) \
             VALUES ($1, 'thread', $2, $3, $4, $5, now() - make_interval(days => $6))",
        )
        .bind(uuid::Uuid::new_v4())
        .bind(thread_id.to_string())
        .bind(thread_id)
        .bind(event_type)
        .bind(payload)
        .bind(days_ago)
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn mcp_thread_use_counts_enabling_and_calling_threads_in_the_window() {
        let (pool, db_name) = crate::test_support::setup_test_db().await;
        let (a, b, old) = (
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
        );
        let enabled = |id: &str| serde_json::json!({ "server_id": id, "by": "agent" });
        let called = |name: &str| serde_json::json!({ "name": name, "args": {} });
        seed_on_thread(&pool, a, "ThreadMcpServerEnabled", enabled("slack"), 1).await;
        seed_on_thread(&pool, b, "ThreadMcpServerEnabled", enabled("slack"), 2).await;
        seed_on_thread(&pool, a, "ToolCalled", called("mcp__slack__search"), 1).await;
        seed_on_thread(&pool, a, "ToolCalled", called("mcp__slack__post"), 1).await;
        seed_on_thread(&pool, old, "ThreadMcpServerEnabled", enabled("jira"), 90).await;
        seed_on_thread(&pool, a, "ToolCalled", called("read_file"), 1).await;

        let usage = mcp_thread_use(&pool, 30).await.unwrap();
        assert_eq!(
            usage.get("slack"),
            Some(&McpThreadUse {
                enabled: 2,
                called: 1
            })
        );
        assert_eq!(usage.get("jira"), None, "outside the window");
        assert_eq!(usage.len(), 1, "{usage:?}");

        crate::test_support::teardown_test_db(&db_name).await;
    }

    #[test]
    fn a_missing_file_is_never_older_than_the_window() {
        assert!(!file_older_than(Path::new("/nonexistent/manifest.json"), 1));
    }

    #[test]
    fn a_file_just_written_is_younger_than_a_day() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("manifest.json");
        std::fs::write(&path, "{}").unwrap();
        assert!(!file_older_than(&path, 1));
    }
}

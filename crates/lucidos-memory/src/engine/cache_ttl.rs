pub use lucidos_events::engine::cache_ttl::*;

const REPO_WRITE_LOOKBACK_DAYS: i32 = 7;

/// INVARIANT: The latest Claude Code cache write of a session's own, among the threads
/// on one repo. A sub-agent may run on another TTL, so its writes do not
/// count.
const LATEST_REPO_WRITE_SQL: &str = r#"
SELECT e.payload->'usage' AS usage
  FROM events e
  JOIN thread_summaries ts ON ts.thread_id = e.thread_id
 WHERE e.event_type = 'ContextCaptured'
   AND e.created > now() - make_interval(days => $1)
   AND ts.cc_repo_id IS NOT DISTINCT FROM $2
   AND e.payload->>'producer' = 'claude_code'
   AND COALESCE(e.payload->>'purpose', 'turn') = 'turn'
   AND e.payload->>'parent_tool_use_id' IS NULL
   AND (e.payload->'usage'->>'cache_creation_tokens')::bigint > 0
 ORDER BY e.created DESC
 LIMIT 1
"#;

pub async fn repo_cache_ttl(pool: &sqlx::PgPool, repo_id: Option<&str>) -> CacheTtl {
    let row: Option<(sqlx::types::Json<WriteSplit>,)> = match sqlx::query_as(LATEST_REPO_WRITE_SQL)
        .bind(REPO_WRITE_LOOKBACK_DAYS)
        .bind(repo_id)
        .fetch_optional(pool)
        .await
    {
        Ok(row) => row,
        Err(e) => {
            crate::log_legacy!("[CacheTtl] Could not read the repo's latest cache write: {e}");
            return CacheTtl::Unknown;
        }
    };
    row.map_or(CacheTtl::Unknown, |(usage,)| CacheTtl::of_write(usage.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::event_bus::EventBus;
    use crate::engine::thread_events::ThreadEvent;
    use crate::engine::types::{ApiUsage, ContextProducer, ContextPurpose};
    use crate::test_support::{
        seed_thread_event, setup_test_db, start_cc_session, teardown_test_db,
    };
    use uuid::Uuid;

    fn write(written: u32) -> ApiUsage {
        ApiUsage {
            input_tokens: written + 10,
            cache_creation_tokens: written,
            ..Default::default()
        }
    }

    fn capture(
        producer: ContextProducer,
        written: u32,
        written_1h: Option<u32>,
        sub_agent: bool,
    ) -> ThreadEvent {
        ThreadEvent::ContextCaptured {
            producer,
            model: "claude-opus-5-5".to_string(),
            context_window: 0,
            sections: Vec::new(),
            tools: Vec::new(),
            estimated_total_tokens: 0,
            usage: Some(ApiUsage {
                output_tokens: 5,
                cache_creation_1h_tokens: written_1h,
                ..write(written)
            }),
            cost_unknown: false,
            trimmed: false,
            trim_passes: Vec::new(),
            purpose: ContextPurpose::Turn,
            reconstructed: false,
            parent_tool_use_id: sub_agent.then(|| "toolu_agent".to_string()),
            api_call_id: None,
            reasoning_effort: None,
            duration_ms: Some(1_000),
            served_model: None,
            provider: None,
            stable_prefix_fingerprint: None,
            ttft_ms: None,
            request_id: None,
            telemetry_owned_by_cli: false,
            session: None,
        }
    }

    async fn bind_repo(pool: &sqlx::PgPool, thread_id: Uuid, repo_id: &str) {
        sqlx::query("UPDATE thread_summaries SET cc_repo_id = $2 WHERE thread_id = $1")
            .bind(thread_id)
            .bind(repo_id)
            .execute(pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn the_repo_ttl_comes_from_its_latest_session_write() {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let [one, two, elsewhere] = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
        let (repo_a, repo_b) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
        for (thread_id, branch, repo) in [
            (one, "claude-code/one", &repo_a),
            (two, "claude-code/two", &repo_a),
            (elsewhere, "claude-code/elsewhere", &repo_b),
        ] {
            start_cc_session(&bus, thread_id, branch, None).await;
            bind_repo(&pool, thread_id, repo).await;
        }
        let ttl = || repo_cache_ttl(&pool, Some(&repo_a));
        assert_eq!(ttl().await, CacheTtl::Unknown, "no capture yet");

        let session = |written, written_1h| {
            capture(
                ContextProducer::from_coding_agent(crate::runtime::CodingAgent::ClaudeCode),
                written,
                written_1h,
                false,
            )
        };
        seed_thread_event(&bus, one, session(40_000, Some(40_000))).await;
        let one_hour = CacheTtl::Reported(CacheLifetime::OneHour);
        assert_eq!(ttl().await, one_hour);

        seed_thread_event(&bus, two, session(0, Some(0))).await;
        seed_thread_event(
            &bus,
            two,
            capture(
                ContextProducer::from_coding_agent(crate::runtime::CodingAgent::ClaudeCode),
                300,
                Some(0),
                true,
            ),
        )
        .await;
        seed_thread_event(
            &bus,
            two,
            capture(
                ContextProducer::from_coding_agent(crate::runtime::CodingAgent::Codex),
                300,
                None,
                false,
            ),
        )
        .await;
        seed_thread_event(&bus, elsewhere, session(300, Some(0))).await;
        assert_eq!(
            ttl().await,
            one_hour,
            "a read-only request, a sub-agent's write, a Codex capture, another repo"
        );
        let five_minutes = CacheTtl::Reported(CacheLifetime::FiveMinutes);
        assert_eq!(repo_cache_ttl(&pool, Some(&repo_b)).await, five_minutes);

        seed_thread_event(&bus, two, session(300, Some(0))).await;
        assert_eq!(ttl().await, five_minutes);

        seed_thread_event(&bus, two, session(300, None)).await;
        assert_eq!(ttl().await, CacheTtl::Unknown, "a write with no split");

        pool.close().await;
        teardown_test_db(&db_name).await;
    }
}

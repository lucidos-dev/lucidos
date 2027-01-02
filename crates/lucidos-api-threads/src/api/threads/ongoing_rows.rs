use crate::core::store::{mask_optional_title, HAS_DRAFT_SQL, UNTITLED_THREAD};
use crate::engine::thread_lifecycle::{
    coding_agent_source_wire_channel, ArchiveState, CodingAgentChangeState, ThreadStatus,
};
use crate::engine::thread_state::ThreadState;
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Serialize, sqlx::FromRow)]
pub(super) struct OngoingThreadFacts {
    pub(super) thread_id: Uuid,
    pub(super) parent_thread_id: Option<Uuid>,
    pub(super) context: bool,
    pub(super) created_at: DateTime<Utc>,
    pub(super) last_activity: DateTime<Utc>,
    pub(super) last_user_action: DateTime<Utc>,
    pub(super) last_agent_action: DateTime<Utc>,
    pub(super) last_revived_at: Option<DateTime<Utc>>,
    pub(super) summary_version: i64,
    pub(super) saved: bool,
    pub(super) home: bool,
    pub(super) held: bool,
    pub(super) active_children_count: i32,
    pub(super) awaited_children_count: i32,
    pub(super) attention_descendant_count: i32,
    pub(super) live_event_wait_count: i32,
    pub(super) is_stopped_child: bool,
    pub(super) coding_agent_integrated: bool,
    pub(super) coding_agent: Option<String>,
    pub(super) coding_agents: Vec<String>,
    pub(super) trigger_name: Option<String>,
    pub(super) has_draft: bool,
    pub(super) unread_reply: bool,
    pub(super) agent_holds_unread_message: bool,
}

#[derive(Serialize)]
pub(super) struct OngoingThreadRow {
    #[serde(flatten)]
    pub(super) facts: OngoingThreadFacts,
    pub(super) title: String,
    pub(super) channel: String,
    pub(super) section: ArchiveState,
    pub(super) status: ThreadStatus,
    pub(super) state: ThreadState,
    pub(super) coding_agent_change_state: CodingAgentChangeState,
    #[serde(skip)]
    pub(super) pending_change_id: Option<Uuid>,
}

#[derive(sqlx::FromRow)]
struct Row {
    #[sqlx(flatten)]
    facts: OngoingThreadFacts,
    title: Option<String>,
    source: String,
    archive_state: String,
    status: String,
    state: String,
    coding_agent_change_state: String,
    coding_agent_unproposed_reason: Option<String>,
    coding_agent_requires_restart: bool,
    pending_change_id: Option<Uuid>,
}

pub(super) async fn ongoing_thread_rows(
    pool: &PgPool,
    reader_devices: Option<&[String]>,
) -> sqlx::Result<Vec<OngoingThreadRow>> {
    // INVARIANT: This is a candidate envelope, not the tile rule. Include
    // any row with a durable reason to surface it; the client decides the
    // group. UNION walks every ancestor, without duplicates or cycles.
    // Only a stored title is read, never the first-message title fallback.
    let sql = format!(
        "WITH RECURSIVE candidates AS MATERIALIZED (
             SELECT t.thread_id, t.parent_thread_id FROM thread_summaries t
              WHERE t.hold IS NULL AND (
               (t.state = 'composing' AND t.archive_state <> 'archived' AND {HAS_DRAFT_SQL})
               OR (t.state = 'active' AND (
                   t.status IN ('running', 'waiting_for_user_answer') OR
                   ((t.archive_state <> 'archived' OR t.is_saved OR t.active_children_count > 0
                     OR t.attention_descendant_count > 0 OR t.coding_agent_change_state = 'proposed')
                    AND (t.status = 'failed' OR t.is_stopped_child OR t.is_saved OR {HAS_DRAFT_SQL}
                         OR t.read_requested OR t.live_event_wait_count > 0 OR t.awaited_children_count > 0
                         OR t.coding_agent_change_state = 'proposed'
                         OR t.coding_agent_unproposed_reason IN ('hardening_missing', 'integrated_into_parent')))
               )))
         ), included AS (
             SELECT thread_id, parent_thread_id FROM candidates
              UNION
             SELECT p.thread_id, p.parent_thread_id FROM thread_summaries p
               JOIN included child ON child.parent_thread_id = p.thread_id
         )
         SELECT t.thread_id, t.parent_thread_id, c.thread_id IS NULL AS context,
                t.title, t.source, t.archive_state, t.status, t.state, t.created_at,
                t.last_activity, t.last_user_action, t.last_agent_action, t.last_revived_at,
                t.summary_version, t.is_saved AS saved, t.is_home AS home, t.hold IS NOT NULL AS held,
                t.active_children_count::int, t.awaited_children_count::int,
                t.attention_descendant_count::int, t.live_event_wait_count::int,
                t.is_stopped_child, t.coding_agent_integrated, t.coding_agent,
                t.coding_agents, t.trigger_name, t.coding_agent_change_state,
                t.coding_agent_unproposed_reason, t.coding_agent_requires_restart,
                {HAS_DRAFT_SQL} AS has_draft,
                (t.read_requested AND NOT (t.reply_seen_devices && COALESCE($1::text[], '{{}}'))) AS unread_reply,
                CASE WHEN c.thread_id IS NOT NULL AND t.status = 'idle'
                          AND t.coding_agent_change_state = 'unproposed'
                     THEN EXISTS (
                         SELECT 1 FROM events m WHERE m.thread_id = t.thread_id
                          AND m.event_type = 'MessageReceived' AND m.sequence > (
                             SELECT MAX(input.sequence) FROM events r
                             JOIN events input ON input.id = CASE
                                 WHEN pg_input_is_valid(r.payload->>'input_event_id', 'uuid')
                                 THEN (r.payload->>'input_event_id')::uuid END
                              AND input.thread_id = r.thread_id
                             WHERE r.thread_id = t.thread_id AND r.event_type = 'CodingAgentInputRead'
                         ) AND NOT EXISTS (
                             SELECT 1 FROM events removed WHERE removed.thread_id = m.thread_id
                              AND removed.event_type = 'QueuedMessageRemoved'
                              AND removed.payload->>'removed_message_id' = m.id::text
                         )
                     ) ELSE FALSE END AS agent_holds_unread_message,
                CASE WHEN t.coding_agent_change_state = 'proposed' THEN (
                    SELECT id FROM changes WHERE thread_id = t.thread_id AND status = 'pending'
                     ORDER BY created_at, id LIMIT 1
                ) END AS pending_change_id
           FROM included i JOIN thread_summaries t ON i.thread_id = t.thread_id
           LEFT JOIN candidates c ON c.thread_id = t.thread_id
           ORDER BY t.last_activity DESC, t.thread_id"
    );
    let rows: Vec<Row> = sqlx::query_as(&sql)
        .bind(reader_devices)
        .fetch_all(pool)
        .await?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let masks = crate::core::credentials::stored_oauth_values(pool).await?;
    rows.into_iter()
        .map(|mut row| {
            mask_optional_title(&mut row.title, &masks)?;
            Ok(OngoingThreadRow {
                facts: row.facts,
                title: row
                    .title
                    .filter(|title| !title.trim().is_empty())
                    .unwrap_or_else(|| UNTITLED_THREAD.into()),
                channel: coding_agent_source_wire_channel(row.source),
                section: ArchiveState::parse(&row.archive_state),
                status: ThreadStatus::parse(&row.status),
                state: ThreadState::from_db_str(&row.state).map_err(sqlx::Error::Decode)?,
                coding_agent_change_state: CodingAgentChangeState::from_columns(
                    &row.coding_agent_change_state,
                    row.coding_agent_unproposed_reason.as_deref(),
                    row.coding_agent_requires_restart,
                ),
                pending_change_id: row.pending_change_id,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{setup_test_db, teardown_test_db};

    #[tokio::test]
    async fn ongoing_replies_are_unread_only_for_the_readers_who_have_not_seen_them() {
        let (pool, db) = setup_test_db().await;
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO thread_summaries (thread_id, state, is_home, read_requested, reply_seen_devices) VALUES ($1, 'active', TRUE, TRUE, ARRAY['phone'])")
            .bind(id).execute(&pool).await.unwrap();
        for (devices, unread) in [
            (None, true),
            (Some(vec!["another".into()]), true),
            (Some(vec!["desktop".into(), "phone".into()]), false),
        ] {
            let rows = ongoing_thread_rows(&pool, devices.as_deref())
                .await
                .unwrap();
            let row = rows.iter().find(|row| row.facts.thread_id == id).unwrap();
            assert!(
                row.facts.home,
                "a workspace's Home thread can still need review"
            );
            assert_eq!(row.facts.unread_reply, unread);
        }
        pool.close().await;
        teardown_test_db(&db).await;
    }
}

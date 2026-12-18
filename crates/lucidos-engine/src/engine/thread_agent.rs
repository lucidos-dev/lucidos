use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadAgent {
    LucidosAgent,
    CodingAgent,
}

/// INVARIANT: The agent of a sent thread, read from its `source`. `None` for a missing row
/// or a composing draft, whose source can still change before its first send.
/// Never read `is_coding_agent` for this: it drifts.
pub async fn thread_agent(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
) -> Result<Option<ThreadAgent>, sqlx::Error> {
    let source: Option<Option<String>> = sqlx::query_scalar(
        "SELECT source FROM thread_summaries WHERE thread_id = $1 AND state <> 'composing'",
    )
    .bind(thread_id)
    .fetch_optional(pool)
    .await?;
    Ok(source.map(|source| match source.as_deref() {
        Some(s) if crate::engine::thread_lifecycle::is_coding_agent_source(s) => {
            ThreadAgent::CodingAgent
        }
        _ => ThreadAgent::LucidosAgent,
    }))
}

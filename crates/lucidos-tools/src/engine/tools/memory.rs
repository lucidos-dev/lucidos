use lucidos_engine::memory::{CorrectionRefusal, CorrectionReply};

use super::super::LucidosEngine;
use crate::engine::thread_events::MessageOrigin;

#[easy_ext::ext(MemoryExt)]
pub(crate) impl LucidosEngine {
    async fn execute_memory_tool(
        &self,
        args: &serde_json::Value,
        thread_id: uuid::Uuid,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let Some(svc) = self.memory_service() else {
            return Ok("Error: memory system not available".to_string());
        };
        svc.correct_memory(args, thread_id).await
    }

    async fn execute_correct_memory_by_id(
        &self,
        args: &serde_json::Value,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        Ok(self.correct_memory_by_id(args, None).await?.text)
    }

    async fn correct_memory_by_id(
        &self,
        args: &serde_json::Value,
        actor: Option<MessageOrigin>,
    ) -> Result<CorrectionReply, Box<dyn std::error::Error + Send + Sync>> {
        let Some(svc) = self.memory_service() else {
            return Ok(CorrectionReply::refused(
                CorrectionRefusal::NotRecorded,
                "Error: memory system not available",
            ));
        };
        svc.correct_memory_by_id(args, actor).await
    }

    /// INVARIANT: `memory` action `search`: the agent's own query against long-term
    /// memory, for when the pre-turn injection missed something it needs.
    ///
    /// Ranked by the SAME formula as that injection
    /// (`engine::memory::relevance_score`), so a search cannot come back in a
    /// different order from the facts already in context. Two orderings over
    /// one corpus is a contradiction the agent would have to resolve with
    /// nothing to resolve it by.
    async fn execute_search_memory(
        &self,
        args: &serde_json::Value,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let q = args.get("q").and_then(|v| v.as_str()).unwrap_or("").trim();
        if q.is_empty() {
            return Ok("Error: q is required. Ask what you want to know.".to_string());
        }
        let limit = args.get("limit").and_then(|v| v.as_i64());
        let found = self.search_memory_ranked(q, limit).await?;
        Ok(serde_json::to_string(&found)?)
    }

    async fn execute_memory_source(
        &self,
        args: &serde_json::Value,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
        if id.is_empty() {
            return Ok(
                "Error: id is required. Copy the `[id: <uuid>]` from the memory.".to_string(),
            );
        }
        let Ok(uuid) = uuid::Uuid::parse_str(id) else {
            return Ok(format!("Error: '{id}' is not a uuid."));
        };
        match self.memory_source(uuid).await {
            Ok(found) => Ok(serde_json::to_string(&found)?),
            Err(e) => Ok(format!("Error: {e}")),
        }
    }

    async fn execute_search_threads(
        &self,
        args: &serde_json::Value,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let q = args.get("q").and_then(|v| v.as_str()).unwrap_or("").trim();
        if q.is_empty() {
            return Ok("Error: q is required. Say what was discussed.".to_string());
        }
        let limit = args
            .get("limit")
            .and_then(|v| v.as_i64())
            .unwrap_or(20)
            .clamp(1, 50);
        let mut found =
            crate::engine::thread_search::combined_thread_search(self, q, limit).await?;
        found.truncate(limit.max(0) as usize);
        crate::engine::thread_liveness::attach(&self.pool, found.iter_mut().map(|r| &mut r.info))
            .await;
        // INVARIANT: PROJECTED, never the raw `ThreadSearchResult`. That flattens ~30
        // bookkeeping fields the model has no use for. It also carries the
        // whole draft, and search may match a thread on its draft alone. So a
        // row says only whether the thread holds one; the `drafts` action
        // reads it. Each row carries its thread link, so the model can point
        // the user at a hit.
        let workspace = self.workspace_name();
        let projected: Vec<serde_json::Value> = found
            .iter()
            .map(|r| {
                serde_json::json!({
                    "thread_id": r.info.thread_id,
                    "title": r.info.title,
                    "liveness": r.info.liveness,
                    "coding_agent_change_state": r.info.coding_agent_change_state,
                    "last_activity": r.info.last_activity,
                    "message_count": r.info.message_count,
                    "channel": r.info.channel,
                    "has_draft": crate::core::store::has_draft(
                        &r.info.compose_text,
                        &r.info.compose_images,
                    ),
                    "link": crate::core::store::thread_link(&workspace, &r.info.thread_id),
                })
            })
            .collect();
        Ok(serde_json::to_string(&projected)?)
    }
}

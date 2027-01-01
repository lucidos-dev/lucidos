use std::sync::Arc;

use lucidos_core::ports::memory::MemoryHost;

use crate::memory::PgVectorIndex;

pub mod correction;
pub mod correction_ops;
pub mod embedder_retry;
pub mod extract;
pub mod read;
pub mod rebuild;
pub mod retrieve;
mod scoring;

pub use extract::{
    canonicalize_artifact_path, extraction_context_with_conversation, memory_content_for_event,
    should_skip_artifact_for_memory,
};
pub use scoring::MEMORY_CORRECTION_THRESHOLD;
pub(crate) use {
    scoring::age_in_days, scoring::jaccard_similarity, scoring::keywords_for,
    scoring::relevance_score, scoring::KEYWORD_BOOST, scoring::KEYWORD_SIMILARITY_PROXY,
};

#[derive(Clone)]
pub struct MemoryRuntime {
    pub host: Arc<dyn MemoryHost>,
    pub index: Option<PgVectorIndex>,
}

impl MemoryRuntime {
    pub fn new(host: Arc<dyn MemoryHost>, index: Option<PgVectorIndex>) -> Self {
        Self { host, index }
    }
}

pub(crate) async fn resolve_aux_call(
    host: &dyn MemoryHost,
    purpose: crate::engine::ContextPurpose,
) -> crate::engine::aux_purpose::AuxCall {
    crate::engine::aux_purpose::AuxCall::resolve(
        host.pool(),
        host.model_registry(),
        host.current_provider(),
        purpose,
    )
    .await
    .reporting_to(
        host.event_bus(),
        host.pool(),
        host.model_registry(),
        purpose,
    )
}

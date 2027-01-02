pub mod embedder_slot;
pub mod extractor;
pub mod fastembed;
pub mod legacy_cache;
pub mod model_download;
pub mod pgvector;
pub mod provider;
pub(crate) mod query_judgment;
pub mod reembed;

pub use embedder_slot::{EmbedderSlot, EmbeddingModelLoadState, EmbeddingModelStatus};
pub use extractor::{ExtractedFact, QueryClassification, EXTRACTOR_VERSION};
pub use fastembed::FastEmbedProvider;
pub use model_download::{
    apply_default_cache_dir, ensure_model_cached, CacheOutcome, DownloadFrame,
    ModelDownloadObserver,
};
pub use pgvector::{
    CorrectedMemory, MemoryEntry, MemorySource, MemoryStats, PgVectorIndex, SearchResult,
};
pub use provider::EmbeddingProvider;
pub use {
    extractor::classify_query, extractor::classify_query_with_provider,
    extractor::summarize_conversation,
};
pub(crate) use {extractor::extract_facts, extractor::fallback_fact};

pub use lucidos_core::ports::memory::{
    cosine_similarity, RETRIEVAL_MIN_IMPORTANCE, RETRIEVAL_MIN_SIMILARITY,
};

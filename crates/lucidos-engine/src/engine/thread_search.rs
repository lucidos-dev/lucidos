use std::collections::HashMap;
use uuid::Uuid;

#[doc(hidden)]
pub use crate::core::store::TEXT_MATCH_DAMPEN_THRESHOLD;
use crate::core::store::{EXACT_TITLE_BOOST, RECENCY_DECAY_DAYS, RECENCY_FLOOR};
use crate::engine::title_match::title_match;
#[doc(hidden)]
pub use crate::engine::title_match::TitleMatch;
use crate::engine::LucidosEngine;
use crate::memory::{
    EmbeddingProvider, MemorySource, RETRIEVAL_MIN_IMPORTANCE, RETRIEVAL_MIN_SIMILARITY,
};

/// INVARIANT: Weight applied to semantic similarity when combining with a text score.
/// Chosen so that `SEMANTIC_WEIGHT * 1.0` (best possible semantic) stays
/// strictly below the 0.7 text content-match floor in `search_threads_by_text`,
/// keeping pure-semantic noise from outranking legitimate keyword hits.
const SEMANTIC_WEIGHT: f64 = 0.5;

/// INVARIANT: Upper bound on how many memory events the semantic search returns before
/// thread-level aggregation. Multilingual-e5 has a ~0.85 cosine noise floor
/// so a top-N of 20 fills with full-concept matches and crowds out partial
/// matches (e.g. a thread with separate father-only and eye-only facts).
/// Aggregation downstream picks the best event per thread, so a wider set
/// gives such threads a chance to surface.
const SEMANTIC_CANDIDATE_LIMIT: usize = 200;

pub fn recency_boost(score: f64, last_activity: Option<chrono::DateTime<chrono::Utc>>) -> f64 {
    match last_activity {
        Some(ts) => {
            let age_days = ((chrono::Utc::now() - ts).num_seconds() as f64 / 86400.0).max(0.0);
            let span = 1.0 - RECENCY_FLOOR;
            score * (RECENCY_FLOOR + span * (-age_days / RECENCY_DECAY_DAYS).exp())
        }
        None => score,
    }
}

#[doc(hidden)]
pub fn text_hit_score(score: f64, message_count: i64, title: TitleMatch) -> f64 {
    match title {
        TitleMatch::None => dampen_text_score(score, message_count),
        TitleMatch::Phrase | TitleMatch::WordStart | TitleMatch::Exact => score,
    }
}

/// INVARIANT: Declared weakest first. `Exact` and `WordStart` share the top tier
/// so recency lifts a fresh word-start title over a stale exact title. Mid-word
/// `Phrase` hits (e.g. "search" in "Research") and body hits stay in lower tiers.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TitleTier {
    None,
    Phrase,
    WordAligned,
}

#[doc(hidden)]
pub fn title_tier(title: TitleMatch) -> TitleTier {
    match title {
        TitleMatch::None => TitleTier::None,
        TitleMatch::Phrase => TitleTier::Phrase,
        TitleMatch::WordStart | TitleMatch::Exact => TitleTier::WordAligned,
    }
}

#[doc(hidden)]
pub fn title_boost(score: f64, title: TitleMatch) -> f64 {
    match title {
        TitleMatch::Exact => score * EXACT_TITLE_BOOST,
        TitleMatch::None | TitleMatch::Phrase | TitleMatch::WordStart => score,
    }
}

#[doc(hidden)]
pub struct RankKey {
    pub title: TitleTier,
    /// INVARIANT: The text arm found it. Recency must never lift a meaning-only hit over
    /// a real word match, the promise `SEMANTIC_WEIGHT` exists to keep.
    pub text_hit: bool,
    pub score: f64,
    pub last_activity: chrono::DateTime<chrono::Utc>,
}

#[doc(hidden)]
pub fn rank_order(a: &RankKey, b: &RankKey) -> std::cmp::Ordering {
    b.title
        .cmp(&a.title)
        .then_with(|| b.text_hit.cmp(&a.text_hit))
        .then_with(|| b.score.total_cmp(&a.score))
        .then_with(|| b.last_activity.cmp(&a.last_activity))
}

#[doc(hidden)]
pub fn dampen_text_score(score: f64, message_count: i64) -> f64 {
    let count = message_count.max(1) as f64;
    let threshold = TEXT_MATCH_DAMPEN_THRESHOLD as f64;
    if count <= threshold {
        score
    } else {
        score * (threshold / count)
    }
}

/// INVARIANT: Combine text and semantic similarity into a single ranking score.
///
/// Text matches always outrank pure semantic noise: multilingual-e5-small
/// produces a ~0.85+ similarity floor for any query, so a raw MAX would let
/// unrelated threads outscore legitimate keyword hits.
#[doc(hidden)]
pub fn combined_score(text: Option<f64>, semantic: Option<f64>) -> f64 {
    match (text, semantic) {
        (Some(t), Some(s)) => t + SEMANTIC_WEIGHT * s,
        (Some(t), None) => t,
        (None, Some(s)) => SEMANTIC_WEIGHT * s,
        (None, None) => 0.0,
    }
}

pub async fn combined_thread_search(
    engine: &LucidosEngine,
    query: &str,
    limit: i64,
) -> Result<Vec<crate::core::store::ThreadSearchResult>, Box<dyn std::error::Error + Send + Sync>> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(vec![]);
    }
    let store = engine.event_store();

    let semantic_future = async {
        let index = engine.memory_index()?;
        let embedding = match engine.embedder.embed(q).await {
            Ok(e) => e,
            Err(e) => {
                log_legacy!("[Search] embedder failed, degrading to text-only: {}", e);
                return None;
            }
        };
        let scored_results = match index
            .search_with_scores(
                &embedding,
                RETRIEVAL_MIN_IMPORTANCE,
                SEMANTIC_CANDIDATE_LIMIT,
                engine.embedder.model_id(),
            )
            .await
        {
            Ok(r) => r,
            Err(e) => {
                log_legacy!(
                    "[Search] semantic search failed, degrading to text-only: {}",
                    e
                );
                return None;
            }
        };
        let scored_event_ids: Vec<(Uuid, f64)> = scored_results
            .iter()
            .filter(|(_, similarity)| *similarity >= RETRIEVAL_MIN_SIMILARITY)
            .filter_map(|(entry, similarity)| match &entry.source {
                MemorySource::Event { id } => Some((*id, *similarity)),
                _ => None,
            })
            .collect();
        match store
            .search_threads_by_memory(&scored_event_ids, limit)
            .await
        {
            Ok(r) => Some(r),
            Err(e) => {
                log_legacy!(
                    "[Search] thread aggregation failed, degrading to text-only: {}",
                    e
                );
                None
            }
        }
    };

    let (text_result, semantic_result) =
        tokio::join!(store.search_threads_by_text(q, limit), semantic_future);
    let text_results = text_result?;
    let text_hit_count = text_results.len();

    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut merged = Vec::new();
    for mut r in text_results {
        r.score = text_hit_score(r.score, r.info.message_count, title_match(&r.info.title, q));
        seen.insert(r.info.thread_id.clone(), merged.len());
        merged.push(r);
    }
    if let Some(semantic) = semantic_result {
        for mut r in semantic {
            if let Some(&idx) = seen.get(&r.info.thread_id) {
                merged[idx].score = combined_score(Some(merged[idx].score), Some(r.score));
            } else {
                r.score = combined_score(None, Some(r.score));
                seen.insert(r.info.thread_id.clone(), merged.len());
                merged.push(r);
            }
        }
    }

    // INVARIANT: The text hits are the first `text_hit_count` entries: semantic-only hits
    // were appended after them.
    let mut ranked: Vec<_> = merged
        .into_iter()
        .enumerate()
        .map(|(idx, mut r)| {
            let title = title_match(&r.info.title, q);
            r.score = recency_boost(title_boost(r.score, title), Some(r.info.last_activity));
            let key = RankKey {
                title: title_tier(title),
                text_hit: idx < text_hit_count,
                score: r.score,
                last_activity: r.info.last_activity,
            };
            (key, r)
        })
        .collect();
    ranked.sort_by(|(a, _), (b, _)| rank_order(a, b));
    // INVARIANT: Deliberately NOT truncated to `limit` here. `limit` bounds each ARM, so
    // two arms that agree on nothing return up to 2 x limit between them. The
    // callers that PROMISE a maximum apply it themselves, which is the only
    // place the promise exists.
    Ok(ranked.into_iter().map(|(_, r)| r).collect())
}

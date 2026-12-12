use uuid::Uuid;

use super::{
    age_in_days, jaccard_similarity, keywords_for, relevance_score, MemoryRuntime, KEYWORD_BOOST,
    KEYWORD_SIMILARITY_PROXY,
};
use crate::engine::thread_events::RecalledMemory;
use crate::memory::{
    EmbeddingProvider, MemoryEntry, QueryClassification,
    RETRIEVAL_MIN_IMPORTANCE as MIN_IMPORTANCE, RETRIEVAL_MIN_SIMILARITY as MIN_SIMILARITY,
};

/// Render one memory entry as its `[Long-term Memory]` bullet. The trailing
/// `[id: <uuid>]` lets the agent target the exact entry via
/// `correct_memory_by_id`. The fuzzy `correct_memory` path needs no id.
/// Keep this in sync with the id form the tool parses.
pub(crate) fn format_memory_bullet(entry: &MemoryEntry) -> String {
    let date = entry.src_created_at.format("%Y-%m-%d");
    format!("- {}: {} [id: {}]\n", date, entry.summary, entry.id)
}

/// Render the `[Long-term Memory]` block from topic groups already in
/// presentation order, and list the memories it holds in the same order.
///
/// One pass builds both, so the list is exactly what the model saw. A topic
/// group that would push the block past `max_chars` ends it. Neither the block
/// nor the list holds that group or any later one.
pub(crate) fn format_long_term_memory(
    sorted_topics: &[(String, Vec<(MemoryEntry, f64)>)],
    max_chars: usize,
) -> (String, Vec<RecalledMemory>) {
    let mut memory_section = String::from("[Long-term Memory]\n\n");
    let mut current_size = 0;
    let mut recalled = Vec::new();

    for (topic, entries) in sorted_topics {
        let mut topic_block = format!("## {}\n", topic);
        for (entry, _) in entries {
            topic_block.push_str(&format_memory_bullet(entry));
        }
        topic_block.push('\n');

        if current_size + topic_block.len() > max_chars {
            break;
        }

        memory_section.push_str(&topic_block);
        current_size += topic_block.len();
        recalled.extend(entries.iter().map(|(entry, _)| RecalledMemory::from(entry)));
    }

    if recalled.is_empty() {
        return (String::new(), recalled);
    }
    (memory_section, recalled)
}

impl MemoryRuntime {
    pub async fn retrieve_context(
        &self,
        query: &str,
        classification: &QueryClassification,
    ) -> (String, Vec<RecalledMemory>) {
        const MAX_CONTEXT_CHARS: usize = 50_000;
        const RESULTS_PER_QUERY: usize = 50;
        const MAX_FACTS: usize = 25;
        const JACCARD_DEDUP_THRESHOLD: f32 = 0.8;

        // Skip memory retrieval entirely if classification says it's not needed
        if !classification.needs_memory {
            log_legacy!(@Memory, "Query classified as not needing memory — skipping retrieval");
            return (String::new(), Vec::new());
        }

        let Some(ref index) = self.index else {
            return (String::new(), Vec::new());
        };

        // Use pre-decomposed sub-queries from classification (already done in classify_query)
        let sub_queries = if !classification.sub_queries.is_empty() {
            classification.sub_queries.clone()
        } else {
            vec![query.to_string()]
        };

        let now = chrono::Utc::now();

        // Collect entries with their best relevance score
        let mut all_entries: std::collections::HashMap<Uuid, (MemoryEntry, f64)> =
            std::collections::HashMap::new();

        // Batch embed all sub-queries in a single call
        let sub_query_strs: Vec<&str> = sub_queries.iter().map(|s| s.as_str()).collect();
        let embeddings = match self.host.embedder().embed_batch(&sub_query_strs).await {
            Ok(e) => e,
            Err(e) => {
                log_legacy!(@Memory, "Batch embedding failed: {}", e);
                return (String::new(), Vec::new());
            }
        };

        // Fire all semantic searches concurrently — using search_with_scores for real similarity
        let embedding_model = self.host.embedder().model_id();
        let semantic_futures: Vec<_> = embeddings
            .iter()
            .map(|emb| {
                index.search_with_scores(emb, MIN_IMPORTANCE, RESULTS_PER_QUERY, embedding_model)
            })
            .collect();
        let semantic_results = futures::future::join_all(semantic_futures).await;

        for result in semantic_results {
            match result {
                Ok(scored_entries) => {
                    for (entry, similarity) in scored_entries {
                        if similarity < MIN_SIMILARITY {
                            continue;
                        }
                        let age_days = age_in_days(now, entry.src_created_at);
                        let score = relevance_score(similarity, entry.importance, age_days);
                        all_entries
                            .entry(entry.id)
                            .and_modify(|(_, existing_score)| {
                                if score > *existing_score {
                                    *existing_score = score;
                                }
                            })
                            .or_insert((entry, score));
                    }
                }
                Err(e) => log_legacy!(@Memory, "Semantic search failed: {}", e),
            }
        }

        // Keyword search: boost entries found by keyword match. Tokenizer and
        // both constants are shared with the on-demand search
        // (`engine::memory::read`). That keeps both paths ranking one corpus
        // the same way.
        let keywords = keywords_for(&sub_queries);

        let keyword_futures: Vec<_> = keywords
            .iter()
            .map(|kw| index.search_by_keyword(kw, MIN_IMPORTANCE, 20))
            .collect();
        let keyword_results = futures::future::join_all(keyword_futures).await;

        // Track which entries already received a keyword boost (apply at most once)
        let mut keyword_boosted: std::collections::HashSet<Uuid> = std::collections::HashSet::new();
        for result in keyword_results {
            match result {
                Ok(results) => {
                    for entry in results.entries {
                        let id = entry.id;
                        let age_days = age_in_days(now, entry.src_created_at);
                        let score =
                            relevance_score(KEYWORD_SIMILARITY_PROXY, entry.importance, age_days);
                        all_entries
                            .entry(id)
                            .and_modify(|(_, existing)| {
                                if keyword_boosted.insert(id) {
                                    *existing *= KEYWORD_BOOST;
                                }
                            })
                            .or_insert_with(|| {
                                keyword_boosted.insert(id);
                                (entry, score * KEYWORD_BOOST)
                            });
                    }
                }
                Err(e) => log_legacy!(@Memory, "Keyword search failed: {}", e),
            }
        }

        if all_entries.is_empty() {
            return (String::new(), Vec::new());
        }

        // Take top-N by relevance score
        let mut scored: Vec<(MemoryEntry, f64)> = all_entries.into_values().collect();
        scored.sort_by(|(_, a), (_, b)| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
        scored.truncate(MAX_FACTS);

        // Deduplicate near-identical facts (>80% word overlap) — keep higher-scored one
        let mut keep = vec![true; scored.len()];
        for i in 0..scored.len() {
            if !keep[i] {
                continue;
            }
            for j in (i + 1)..scored.len() {
                if !keep[j] {
                    continue;
                }
                if jaccard_similarity(&scored[i].0.summary, &scored[j].0.summary)
                    > JACCARD_DEDUP_THRESHOLD
                {
                    keep[j] = false; // i has higher score (list is sorted)
                }
            }
        }
        let mut idx = 0;
        scored.retain(|_| {
            let k = keep[idx];
            idx += 1;
            k
        });

        // Group by topic for presentation
        let mut topic_groups: std::collections::HashMap<String, Vec<(MemoryEntry, f64)>> =
            std::collections::HashMap::new();
        for (entry, score) in scored {
            topic_groups
                .entry(entry.topic.clone())
                .or_default()
                .push((entry, score));
        }

        // Sort chronologically within each topic
        for entries in topic_groups.values_mut() {
            entries.sort_by_key(|(e, _)| e.src_created_at);
        }

        // Prioritize topic groups by average relevance score
        let mut sorted_topics: Vec<(String, Vec<(MemoryEntry, f64)>)> =
            topic_groups.into_iter().collect();
        sorted_topics.sort_by(|(_, a), (_, b)| {
            let avg_a: f64 = a.iter().map(|(_, s)| s).sum::<f64>() / a.len() as f64;
            let avg_b: f64 = b.iter().map(|(_, s)| s).sum::<f64>() / b.len() as f64;
            avg_b
                .partial_cmp(&avg_a)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        format_long_term_memory(&sorted_topics, MAX_CONTEXT_CHARS)
    }
}

#[cfg(test)]
#[path = "retrieve_tests.rs"]
mod memory_retrieval_tests;

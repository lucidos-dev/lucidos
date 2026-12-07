use super::{memory_content_for_event, should_skip_artifact_for_memory, MemoryRuntime};
use crate::engine::event_bus::{BusEvent, EventBus, SystemEvent};
use crate::engine::AuxCapture;
use crate::llm::provider::LlmProvider;
use crate::llm::{Message, MessageContent};
use crate::memory::MemorySource;
use std::sync::atomic::Ordering;
use uuid::Uuid;

pub(crate) async fn summarize_on<P: LlmProvider + ?Sized>(
    provider: &P,
    path: &str,
    content: &str,
    capture: &AuxCapture,
) -> Option<String> {
    if content.len() < 50 {
        return Some(format!("Small file: {}", path));
    }

    let content_for_summary: String = if content.len() > 4000 {
        format!(
            "{}...\n[truncated, {} total chars]",
            content.chars().take(3500).collect::<String>(),
            content.len()
        )
    } else {
        content.to_string()
    };

    let prompt = format!(
        "Summarize this file in 1-2 sentences. Focus on what it contains and its purpose.\n\nFile: {}\n\nContent:\n{}",
        path, content_for_summary
    );

    let messages = vec![Message {
        role: "user".to_string(),
        content: MessageContent::Text(prompt),
    }];

    match capture
        .chat(
            provider,
            messages,
            vec![],
            crate::llm::ModelSelection::default(),
            None,
            None,
        )
        .await
    {
        Ok(response) => response.content,
        Err(e) => {
            log_legacy!("[Memory] Failed to generate summary for {}: {}", path, e);
            None
        }
    }
}

impl MemoryRuntime {
    pub async fn summarize_artifact(
        &self,
        path: &str,
        content: &str,
        thread_id: Uuid,
    ) -> Option<String> {
        let capture = AuxCapture::new(
            self.host.event_bus(),
            thread_id,
            crate::engine::ContextPurpose::ArtifactSummary,
        );
        summarize_on(
            self.host.current_provider().as_ref(),
            path,
            content,
            &capture,
        )
        .await
    }

    pub async fn rebuild_memory(
        &self,
        force: bool,
        re_extract_stale: bool,
        event_bus: Option<EventBus>,
    ) {
        const CONCURRENCY: usize = 50;

        if self
            .host
            .rebuilding_memory()
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            log_legacy!(@Memory, "Rebuild already in progress, skipping");
            return;
        }
        self.host.cancel_rebuild().store(false, Ordering::SeqCst);

        let Some(ref index) = self.index else {
            log_legacy!(@Memory, "No memory index, skipping rebuild");
            self.host.rebuilding_memory().store(false, Ordering::SeqCst);
            return;
        };

        // INVARIANT: The embedding model loads in the background (see `memory::EmbedderSlot`).
        // A rebuild DELETES entries before re-indexing (force → clear all;
        // re_extract_stale → delete stale-version rows), and every re-index would
        // error EMBEDDER_UNAVAILABLE while the model isn't ready — clearing memory
        // it cannot rebuild. Refuse until the model lands so a rebuild triggered
        // during the load window can't wipe memory (the HTTP handler pre-checks
        // this too; this is the fail-fast floor for every caller). The background
        // loader runs the reembed sweep itself once the model installs.
        if !self.host.embedder().is_ready() {
            log_legacy!(
                @Memory,
                "Embedding model not ready yet — refusing memory rebuild (would clear entries it can't re-index); retry once memory is active"
            );
            self.host.rebuilding_memory().store(false, Ordering::SeqCst);
            return;
        }

        let send_progress = |processed: usize, total: usize| {
            if let Some(ref bus) = event_bus {
                let pct = if total > 0 {
                    (processed * 100) / total
                } else {
                    0
                };
                let bus = bus.clone();
                tokio::spawn(async move {
                    bus.emit_or_log(
                        BusEvent::System(SystemEvent::MemoryRebuildProgress {
                            processed,
                            total,
                            percent: pct,
                        }),
                        "[Memory] MemoryRebuildProgress",
                    )
                    .await;
                });
            }
        };

        if force {
            log_legacy!(@Memory, "Starting FULL memory rebuild (force=true)...");
            match index.clear().await {
                Ok(deleted) => {
                    if deleted > 0 {
                        log_legacy!(@Memory, "Cleared {} existing memory entries", deleted);
                    }
                }
                Err(e) => {
                    log_legacy!(@Memory, "Failed to clear memory entries: {}", e);
                    self.host.rebuilding_memory().store(false, Ordering::SeqCst);
                    return;
                }
            }
        } else if re_extract_stale {
            log_legacy!(@Memory, "Starting INCREMENTAL memory rebuild (re_extract_stale=true)...");
            match index
                .delete_below_extractor_version(crate::memory::EXTRACTOR_VERSION)
                .await
            {
                Ok(deleted) if deleted > 0 => {
                    log_legacy!(
                        @Memory,
                        "Deleted {} stale entries (extractor_version < {}) — they will be re-extracted",
                        deleted,
                        crate::memory::EXTRACTOR_VERSION
                    );
                }
                Ok(_) => {
                    log_legacy!(@Memory, "No stale entries to re-extract");
                }
                Err(e) => {
                    log_legacy!(@Memory, "Failed to delete stale entries: {}", e);
                    self.host.rebuilding_memory().store(false, Ordering::SeqCst);
                    return;
                }
            }
        } else {
            log_legacy!(@Memory, "Starting INCREMENTAL memory rebuild (resume mode)...");
        }

        let events: Vec<_> = match self
            .host
            .event_store()
            .memory_index_events(crate::engine::thread_events::ThreadEvent::INDEXABLE_EVENT_TYPES)
            .await
        {
            Ok(all) => all
                .into_iter()
                .filter(|e| memory_content_for_event(e).is_some())
                .collect(),
            Err(e) => {
                log_legacy!(@Memory, "Failed to load events: {}", e);
                self.host.rebuilding_memory().store(false, Ordering::SeqCst);
                return;
            }
        };

        let artifact_changes = match self.host.artifact_manager().walk_artifact_history() {
            Ok(changes) => changes,
            Err(e) => {
                log_legacy!(@Memory, "Failed to walk artifact history: {}, continuing without artifacts", e);
                Vec::new()
            }
        };

        let combined_total = events.len() + artifact_changes.len();

        let already_indexed = if !force {
            let mut all_sources: Vec<serde_json::Value> = Vec::with_capacity(combined_total);
            for event in &events {
                if let Ok(v) = serde_json::to_value(&MemorySource::Event { id: event.id }) {
                    all_sources.push(v);
                }
            }
            for change in &artifact_changes {
                if let Ok(v) = serde_json::to_value(&MemorySource::Artifact {
                    path: change.path.clone(),
                    commit: change.commit_hash.clone(),
                }) {
                    all_sources.push(v);
                }
            }
            match index.sources_indexed(&all_sources).await {
                Ok(set) => {
                    log_legacy!(@Memory, "Found {} already-indexed sources, will skip them", set.len());
                    set
                }
                Err(e) => {
                    log_legacy!(@Memory, "Failed to load indexed sources: {}, processing all", e);
                    std::collections::HashSet::new()
                }
            }
        } else {
            std::collections::HashSet::new()
        };

        log_legacy!(@Memory, "Rebuilding: {} events + {} artifact versions ({} total, {} already indexed)",
            events.len(), artifact_changes.len(), combined_total, already_indexed.len());

        let rebuild_ctx = self.extraction_context_base().await;

        let mut indexed = 0usize;
        let mut skipped = 0usize;
        let mut fallbacks = 0usize;
        let mut progress = 0usize;

        let events_to_process: Vec<_> = if already_indexed.is_empty() {
            events.iter().collect()
        } else {
            events
                .iter()
                .filter(|event| {
                    if let Ok(source_json) =
                        serde_json::to_value(&MemorySource::Event { id: event.id })
                    {
                        !already_indexed.contains(&source_json.to_string())
                    } else {
                        true
                    }
                })
                .collect()
        };
        let events_skipped = events.len() - events_to_process.len();
        skipped += events_skipped;
        progress += events_skipped;
        if events_skipped > 0 {
            send_progress(progress, combined_total);
            log_legacy!(@Memory, "Skipped {} already-indexed events", events_skipped);
        }

        let mut last_log = 0usize;
        let mut canceled = false;
        // INVARIANT: Deferred deletes: collect IDs from concurrent futures, flush once after the loop.
        // This prevents 50 concurrent DELETE FROM memory_entries calls from deadlocking
        // on overlapping rows.
        let deferred_deletes = std::sync::Mutex::new(Vec::<Uuid>::new());
        {
            use futures::stream::StreamExt;
            let mut in_flight = futures::stream::FuturesUnordered::new();
            let mut event_iter = events_to_process.iter();

            for event in event_iter.by_ref().take(CONCURRENCY) {
                in_flight.push(self.index_event_deferred(event, &deferred_deletes));
            }

            while let Some(result) = in_flight.next().await {
                if self.host.cancel_rebuild().load(Ordering::SeqCst) {
                    canceled = true;
                    break;
                }
                if let Some(event) = event_iter.next() {
                    in_flight.push(self.index_event_deferred(event, &deferred_deletes));
                }
                match result {
                    Some(was_fallback) => {
                        indexed += 1;
                        if was_fallback {
                            fallbacks += 1;
                        }
                    }
                    None => {
                        skipped += 1;
                    }
                }
                progress += 1;
                send_progress(progress, combined_total);
                if progress - last_log >= 50 {
                    log_legacy!(@Memory, "Rebuild progress: {}/{} ({} indexed, {} skipped, {} fallbacks)",
                        progress, combined_total, indexed, skipped, fallbacks);
                    last_log = progress;
                }
            }
        }

        {
            let ids = std::mem::take(&mut *deferred_deletes.lock().unwrap());
            if !ids.is_empty() {
                log_legacy!(@Memory, "Flushing {} deferred deletes from event phase", ids.len());
                if let Err(e) = index.delete_many(&ids).await {
                    log_legacy!(@Memory, "Failed to flush deferred deletes: {}", e);
                }
            }
        }

        let artifacts_to_process: Vec<_> = if already_indexed.is_empty() {
            artifact_changes.iter().collect()
        } else {
            artifact_changes
                .iter()
                .filter(|change| {
                    if let Ok(source_json) = serde_json::to_value(&MemorySource::Artifact {
                        path: change.path.clone(),
                        commit: change.commit_hash.clone(),
                    }) {
                        !already_indexed.contains(&source_json.to_string())
                    } else {
                        true
                    }
                })
                .collect()
        };
        let artifacts_skipped = artifact_changes.len() - artifacts_to_process.len();
        skipped += artifacts_skipped;
        progress += artifacts_skipped;
        if artifacts_skipped > 0 {
            send_progress(progress, combined_total);
            log_legacy!(@Memory, "Skipped {} already-indexed artifacts", artifacts_skipped);
        }

        last_log = progress;
        let deferred_deletes = std::sync::Mutex::new(Vec::<Uuid>::new());
        // INVARIANT: A cancel in Phase 1 skips this phase outright. Seeding it would start
        // up to CONCURRENCY billed extraction calls before the loop's first
        // cancel check.
        if !canceled {
            use futures::stream::StreamExt;
            let artifacts_after_ext_filter: Vec<_> = artifacts_to_process
                .iter()
                .filter(|change| !should_skip_artifact_for_memory(&change.path))
                .collect();
            let ext_skipped = artifacts_to_process.len() - artifacts_after_ext_filter.len();
            if ext_skipped > 0 {
                log_legacy!(@Memory, "Skipped {} binary/image/archive artifacts", ext_skipped);
            }
            skipped += ext_skipped;
            progress += ext_skipped;

            let artifact_items: Vec<_> = artifacts_after_ext_filter
                .iter()
                .filter_map(|change| {
                    let content = self
                        .host
                        .artifact_manager()
                        .read_artifact_at_commit_string(&change.path, &change.commit_hash)
                        .ok()?;
                    Some((change, content))
                })
                .collect();
            let read_skipped = artifacts_after_ext_filter.len() - artifact_items.len();
            skipped += read_skipped;
            progress += read_skipped;

            let mut in_flight = futures::stream::FuturesUnordered::new();
            let mut artifact_iter = artifact_items.iter();

            for (change, content) in artifact_iter.by_ref().take(CONCURRENCY) {
                in_flight.push(self.index_artifact_memory_deferred(
                    &change.path,
                    content,
                    &change.commit_hash,
                    change.timestamp,
                    Some(&rebuild_ctx),
                    &deferred_deletes,
                ));
            }

            while let Some(was_fallback) = in_flight.next().await {
                if self.host.cancel_rebuild().load(Ordering::SeqCst) {
                    canceled = true;
                    break;
                }
                if let Some((change, content)) = artifact_iter.next() {
                    in_flight.push(self.index_artifact_memory_deferred(
                        &change.path,
                        content,
                        &change.commit_hash,
                        change.timestamp,
                        Some(&rebuild_ctx),
                        &deferred_deletes,
                    ));
                }
                indexed += 1;
                if was_fallback {
                    fallbacks += 1;
                }
                progress += 1;
                send_progress(progress, combined_total);
                if progress - last_log >= 50 {
                    log_legacy!(@Memory, "Rebuild progress: {}/{} (artifact phase, {} indexed, {} skipped)",
                        progress, combined_total, indexed, skipped);
                    last_log = progress;
                }
            }
        }

        {
            let ids = std::mem::take(&mut *deferred_deletes.lock().unwrap());
            if !ids.is_empty() {
                log_legacy!(@Memory, "Flushing {} deferred deletes from artifact phase", ids.len());
                if let Err(e) = index.delete_many(&ids).await {
                    log_legacy!(@Memory, "Failed to flush deferred deletes: {}", e);
                }
            }
        }

        // INVARIANT: Phase 3: re-apply the user's corrections over what was re-extracted.
        if !canceled {
            match self
                .host
                .event_store()
                .events_of_type_chronological(super::correction::MEMORY_CORRECTED)
                .await
            {
                Ok(corrections) => {
                    super::correction::replay_corrections(
                        index,
                        self.host.embedder().as_ref(),
                        &corrections,
                    )
                    .await
                }
                Err(e) => log_legacy!(@Memory, "Failed to load correction events: {}", e),
            }
        }

        let count = index.len().await.unwrap_or(0);
        if canceled {
            log_legacy!(@Memory, "Rebuild CANCELED at {}/{}. {} memory entries ({} indexed, {} skipped, {} fallbacks). Resume with force=false.",
                progress, combined_total, count, indexed, skipped, fallbacks);
        } else {
            send_progress(combined_total, combined_total);
            log_legacy!(@Memory, "Rebuild complete. {} memory entries from {} events + {} artifact versions ({} indexed, {} skipped, {} fallbacks).",
                count, events.len(), artifact_changes.len(), indexed, skipped, fallbacks);
        }
        self.host.rebuilding_memory().store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod summary_capture_tests {
    use super::*;
    use crate::engine::event_bus::EventBus;
    use crate::test_support::{aux_captures, setup_test_db, teardown_test_db, ScriptedProvider};

    const SUMMARY_MODEL: &str = "claude-opus-4-5";

    #[tokio::test]
    async fn an_artifact_summary_records_what_it_cost() {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread_id = Uuid::new_v4();
        let capture = AuxCapture::new(
            &bus,
            thread_id,
            crate::engine::ContextPurpose::ArtifactSummary,
        );

        let provider = ScriptedProvider::new(SUMMARY_MODEL, vec!["A quarterly sales report."]);
        let summary = summarize_on(
            &provider,
            "artifacts/projects/reports/q4.md",
            &"sales figures, one per region. ".repeat(20),
            &capture,
        )
        .await;
        assert_eq!(summary.as_deref(), Some("A quarterly sales report."));

        let captures = aux_captures(&pool, thread_id, "artifact_summary").await;
        assert_eq!(captures.len(), 1, "one call, one row: {captures:?}");
        assert_eq!(captures[0]["producer"], "auxiliary");
        assert_eq!(captures[0]["model"], SUMMARY_MODEL);
        assert_eq!(captures[0]["usage"]["input_tokens"], 210);

        pool.close().await;
        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn a_file_too_small_to_summarise_records_nothing() {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread_id = Uuid::new_v4();
        let capture = AuxCapture::new(
            &bus,
            thread_id,
            crate::engine::ContextPurpose::ArtifactSummary,
        );

        let provider = ScriptedProvider::new(SUMMARY_MODEL, vec![]);
        let summary = summarize_on(&provider, "notes.md", "too short", &capture).await;
        assert!(summary.is_some_and(|s| s.starts_with("Small file:")));
        assert!(aux_captures(&pool, thread_id, "artifact_summary")
            .await
            .is_empty());

        pool.close().await;
        teardown_test_db(&db_name).await;
    }
}

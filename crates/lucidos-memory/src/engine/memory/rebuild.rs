use super::extract::{resample_extraction, Extraction, IndexOutcome};
use super::{memory_content_for_event, should_skip_artifact_for_memory, MemoryRuntime};
use crate::core::artifacts::ArtifactChange;
use crate::core::EventRow;
use crate::engine::event_bus::{BusEvent, SystemEvent};
use crate::engine::thread_events::{MemoryRebuildOutcome, MessageOrigin};
use crate::engine::AuxCapture;
use crate::llm::provider::LlmProvider;
use crate::llm::{Message, MessageContent};
use crate::memory::{MemorySource, PgVectorIndex};
use futures::FutureExt;
use std::sync::atomic::{AtomicBool, Ordering};
use uuid::Uuid;

const UNCHANGED: &str = "Your memories were not changed.";
const MAY_BE_MISSING: &str =
    "Some memories may be missing or out of date. Run Rebuild memory again.";

/// Waits between tries to send the end event. A database that is briefly down
/// is a likely cause of the failure being reported.
const END_EVENT_RETRIES_SECS: [u64; 5] = [1, 2, 4, 8, 16];

const TRIAL_TEXT: &str = "The user is checking that memory extraction works.";

/// INVARIANT: How a run ended, before the engine adds what became of the memories.
enum RunEnd {
    Completed,
    Canceled,
    Failed(String),
}

#[derive(Default)]
struct Tally {
    stored: usize,
    partly_stored: usize,
    not_stored: usize,
    skipped: usize,
    processed: usize,
    logged_at: usize,
}

impl Tally {
    fn skip(&mut self, count: usize) {
        self.skipped += count;
        self.processed += count;
    }

    fn record(&mut self, outcome: Option<IndexOutcome>) {
        match outcome {
            Some(IndexOutcome::Stored) => self.stored += 1,
            Some(IndexOutcome::PartlyStored) => self.partly_stored += 1,
            Some(IndexOutcome::NotStored) => self.not_stored += 1,
            None => self.skipped += 1,
        }
        self.processed += 1;
    }

    fn summary(&self) -> String {
        format!(
            "{} stored, {} partly stored, {} not stored, {} skipped",
            self.stored, self.partly_stored, self.not_stored, self.skipped
        )
    }
}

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
        actor: Option<MessageOrigin>,
    ) {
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

        let touched = AtomicBool::new(false);
        let mut tally = Tally::default();
        let end = std::panic::AssertUnwindSafe(self.run_rebuild(
            force,
            re_extract_stale,
            &touched,
            &mut tally,
        ))
        .catch_unwind()
        .await
        .unwrap_or_else(|_| RunEnd::Failed("The rebuild stopped unexpectedly.".to_string()));

        let (outcome, reason) = match end {
            RunEnd::Completed => (MemoryRebuildOutcome::Completed, None),
            RunEnd::Canceled => (MemoryRebuildOutcome::Canceled, None),
            RunEnd::Failed(why) => {
                let effect = if touched.load(Ordering::SeqCst) {
                    MAY_BE_MISSING
                } else {
                    UNCHANGED
                };
                (
                    MemoryRebuildOutcome::Failed,
                    Some(format!("{why} {effect}")),
                )
            }
        };
        log_legacy!(
            @Memory,
            "Rebuild ended: {:?}, {}{}",
            outcome,
            tally.summary(),
            reason.as_deref().map(|r| format!(". {r}")).unwrap_or_default()
        );

        // INVARIANT: Freed before the event goes out, so a client that starts a new run on
        // hearing it is never told one is still going.
        self.host.rebuilding_memory().store(false, Ordering::SeqCst);
        self.announce_end(SystemEvent::MemoryRebuildEnded {
            outcome,
            reason,
            partly_stored: tally.partly_stored,
            not_stored: tally.not_stored,
            actor,
        })
        .await;
    }

    async fn announce_end(&self, event: SystemEvent) {
        let mut waits = END_EVENT_RETRIES_SECS.into_iter();
        while let Err(e) = self
            .host
            .event_bus()
            .emit(BusEvent::System(event.clone()))
            .await
        {
            log_legacy!(@Memory, "Could not record the end of the rebuild: {}", e);
            let Some(secs) = waits.next() else { return };
            tokio::time::sleep(std::time::Duration::from_secs(secs)).await;
        }
    }

    /// INVARIANT: Awaited, never spawned, so no frame can follow the end event.
    async fn send_progress(&self, processed: usize, total: usize) {
        self.host
            .event_bus()
            .emit_or_log(
                BusEvent::System(SystemEvent::MemoryRebuildProgress {
                    processed,
                    total,
                    percent: (processed * 100).checked_div(total).unwrap_or(0),
                }),
                "[Memory] MemoryRebuildProgress",
            )
            .await;
    }

    async fn note_item(&self, tally: &mut Tally, outcome: Option<IndexOutcome>, total: usize) {
        tally.record(outcome);
        self.send_progress(tally.processed, total).await;
        if tally.processed - tally.logged_at >= 50 {
            log_legacy!(@Memory, "Rebuild progress: {}/{} ({})", tally.processed, total, tally.summary());
            tally.logged_at = tally.processed;
        }
    }

    fn cancel_requested(&self) -> bool {
        self.host.cancel_rebuild().load(Ordering::SeqCst)
    }

    /// INVARIANT: One small extraction, so a model that is gone or misconfigured fails the
    /// run while the old memories are still there.
    async fn try_extraction_model(&self) -> Result<(), String> {
        let call =
            super::resolve_aux_call(self.host.as_ref(), crate::engine::ContextPurpose::Memory)
                .await;
        let capture = AuxCapture::for_thread_or_home(
            self.host.event_bus(),
            None,
            crate::engine::ContextPurpose::Memory,
        );
        let trial = resample_extraction(true, || {
            crate::memory::extract_facts(TRIAL_TEXT, None, None, &call, &capture)
        });
        match tokio::time::timeout(call.deadline(), trial).await {
            Ok(Extraction::Facts(_) | Extraction::Nothing) => Ok(()),
            Ok(Extraction::Failed("unreadable_reply")) => Err(format!(
                "The memory model {} gave a reply Lucidos could not read.",
                call.running_model()
            )),
            Ok(Extraction::Failed(_)) | Err(_) => Err(format!(
                "The memory model {} did not answer.",
                call.running_model()
            )),
        }
    }

    async fn load_inputs(&self) -> Result<(Vec<EventRow>, Vec<ArtifactChange>), RunEnd> {
        let events = match self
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
                return Err(RunEnd::Failed(
                    "Could not read your message history.".to_string(),
                ));
            }
        };
        match self.host.walk_artifact_history() {
            Ok(changes) => Ok((events, changes)),
            Err(e) => {
                log_legacy!(@Memory, "Failed to walk artifact history: {}", e);
                Err(RunEnd::Failed(
                    "Could not read your file history.".to_string(),
                ))
            }
        }
    }

    /// INVARIANT: `touched` turns true just before the first change to a stored memory. The
    /// caller owns it and `tally`, so both survive a panic in here.
    async fn run_rebuild(
        &self,
        force: bool,
        re_extract_stale: bool,
        touched: &AtomicBool,
        tally: &mut Tally,
    ) -> RunEnd {
        const CONCURRENCY: usize = 50;

        let Some(ref index) = self.index else {
            return RunEnd::Failed("The memory index is not available.".to_string());
        };

        // INVARIANT: The embedding model loads in the background (see `memory::EmbedderSlot`).
        // Until it lands, a rebuild would clear entries it cannot index again. The
        // HTTP handler checks this too; this is the floor for every caller.
        if !self.host.embedder().is_ready() {
            return RunEnd::Failed("The embedding model is still loading.".to_string());
        }

        // INVARIANT: Every input loads, and the model answers, before anything is deleted.
        let (mut events, mut artifact_changes) = match self.load_inputs().await {
            Ok(inputs) => inputs,
            Err(end) => return end,
        };
        if self.cancel_requested() {
            return RunEnd::Canceled;
        }
        if force || re_extract_stale {
            if let Err(why) = self.try_extraction_model().await {
                return RunEnd::Failed(why);
            }
        }
        if self.cancel_requested() {
            return RunEnd::Canceled;
        }

        if force {
            log_legacy!(@Memory, "Starting FULL memory rebuild (force=true)...");
            match index.clear().await {
                Ok(deleted) => {
                    touched.store(true, Ordering::SeqCst);
                    log_legacy!(@Memory, "Cleared {} existing memory entries", deleted);
                }
                Err(e) => {
                    log_legacy!(@Memory, "Failed to clear memory entries: {}", e);
                    return RunEnd::Failed("Could not clear the old memories.".to_string());
                }
            }
            // INVARIANT: The live consumer kept indexing during preflight, and the clear
            // deleted that too. Inputs read after the clear cover it. A failed second
            // read keeps the preflight inputs, so the cleared index is still rebuilt.
            if let Ok(inputs) = self.load_inputs().await {
                (events, artifact_changes) = inputs;
            }
            if self.cancel_requested() {
                return RunEnd::Canceled;
            }
        } else if re_extract_stale {
            log_legacy!(@Memory, "Starting INCREMENTAL memory rebuild (re_extract_stale=true)...");
            match index
                .delete_below_extractor_version(crate::memory::EXTRACTOR_VERSION)
                .await
            {
                Ok(deleted) => {
                    touched.store(deleted > 0, Ordering::SeqCst);
                    log_legacy!(
                        @Memory,
                        "Deleted {} stale entries (extractor_version < {}), to be re-extracted",
                        deleted,
                        crate::memory::EXTRACTOR_VERSION
                    );
                }
                Err(e) => {
                    log_legacy!(@Memory, "Failed to delete stale entries: {}", e);
                    return RunEnd::Failed("Could not clear the outdated memories.".to_string());
                }
            }
        } else {
            log_legacy!(@Memory, "Starting INCREMENTAL memory rebuild (resume mode)...");
        }

        let combined_total = events.len() + artifact_changes.len();
        // INVARIANT: The correction replay is the last step of `total`, so no frame says
        // done before it has run.
        let total = combined_total + 1;

        let already_indexed = if force {
            std::collections::HashSet::new()
        } else {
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
                Ok(set) => set,
                Err(e) => {
                    log_legacy!(@Memory, "Failed to load indexed sources: {}", e);
                    return RunEnd::Failed("Could not read the stored memories.".to_string());
                }
            }
        };

        log_legacy!(@Memory, "Rebuilding: {} events + {} artifact versions ({} total, {} already indexed)",
            events.len(), artifact_changes.len(), combined_total, already_indexed.len());

        let rebuild_ctx = self.extraction_context_base().await;

        let events_to_process: Vec<_> = events
            .iter()
            .filter(|event| {
                serde_json::to_value(&MemorySource::Event { id: event.id }).map_or(true, |source| {
                    !already_indexed.contains(&source.to_string())
                })
            })
            .collect();
        tally.skip(events.len() - events_to_process.len());
        self.send_progress(tally.processed, total).await;

        let mut canceled = false;
        // INVARIANT: Deferred deletes: collect IDs from concurrent futures, flush once after the loop.
        // This prevents 50 concurrent DELETE FROM memory_entries calls from deadlocking
        // on overlapping rows.
        let deferred_deletes = std::sync::Mutex::new(Vec::<Uuid>::new());
        if !events_to_process.is_empty() {
            use futures::stream::StreamExt;
            touched.store(true, Ordering::SeqCst);
            let mut in_flight = futures::stream::FuturesUnordered::new();
            let mut event_iter = events_to_process.iter();

            for event in event_iter.by_ref().take(CONCURRENCY) {
                in_flight.push(self.index_event_deferred(event, &deferred_deletes));
            }

            while let Some(outcome) = in_flight.next().await {
                if self.cancel_requested() {
                    canceled = true;
                    break;
                }
                if let Some(event) = event_iter.next() {
                    in_flight.push(self.index_event_deferred(event, &deferred_deletes));
                }
                self.note_item(tally, outcome, total).await;
            }
        }
        flush_deferred_deletes(index, &deferred_deletes).await;

        // INVARIANT: A cancel in Phase 1 skips this phase outright. Seeding it would start
        // up to CONCURRENCY billed extraction calls before the loop's first
        // cancel check.
        if !canceled {
            use futures::stream::StreamExt;
            let mut unreadable = 0;
            let artifact_items: Vec<_> = artifact_changes
                .iter()
                .filter(|change| {
                    serde_json::to_value(&MemorySource::Artifact {
                        path: change.path.clone(),
                        commit: change.commit_hash.clone(),
                    })
                    .map_or(true, |source| {
                        !already_indexed.contains(&source.to_string())
                    })
                })
                .filter(|change| !should_skip_artifact_for_memory(&change.path))
                .filter_map(|change| {
                    match self
                        .host
                        .read_artifact_text_at_commit(&change.path, &change.commit_hash)
                    {
                        Ok(content) => content.map(|content| (change, content)),
                        Err(e) => {
                            log_legacy!(@Memory, "Could not read {} at {}: {}", change.path, change.commit_hash, e);
                            unreadable += 1;
                            None
                        }
                    }
                })
                .collect();
            tally.skip(artifact_changes.len() - artifact_items.len() - unreadable);
            for _ in 0..unreadable {
                tally.record(Some(IndexOutcome::NotStored));
            }
            self.send_progress(tally.processed, total).await;

            let mut in_flight = futures::stream::FuturesUnordered::new();
            let mut artifact_iter = artifact_items.iter();
            if !artifact_items.is_empty() {
                touched.store(true, Ordering::SeqCst);
            }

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

            while let Some(outcome) = in_flight.next().await {
                if self.cancel_requested() {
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
                self.note_item(tally, Some(outcome), total).await;
            }
        }
        flush_deferred_deletes(index, &deferred_deletes).await;

        if canceled {
            return RunEnd::Canceled;
        }

        // INVARIANT: Phase 3: re-apply the user's corrections over what was re-extracted.
        let corrections = self
            .host
            .event_store()
            .events_of_type_chronological(super::correction::MEMORY_CORRECTED)
            .await;
        let applied = match corrections {
            Ok(corrections) => {
                if !corrections.is_empty() {
                    touched.store(true, Ordering::SeqCst);
                }
                super::correction::replay_corrections(
                    index,
                    self.host.embedder().as_ref(),
                    &corrections,
                )
                .await
            }
            Err(e) => {
                log_legacy!(@Memory, "Failed to load correction events: {}", e);
                false
            }
        };
        if !applied {
            return RunEnd::Failed("Could not re-apply every memory correction.".to_string());
        }

        self.send_progress(total, total).await;
        RunEnd::Completed
    }
}

async fn flush_deferred_deletes(index: &PgVectorIndex, deferred: &std::sync::Mutex<Vec<Uuid>>) {
    let ids = std::mem::take(&mut *deferred.lock().unwrap());
    if ids.is_empty() {
        return;
    }
    log_legacy!(@Memory, "Flushing {} deferred deletes", ids.len());
    if let Err(e) = index.delete_many(&ids).await {
        log_legacy!(@Memory, "Failed to flush deferred deletes: {}", e);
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

#[cfg(test)]
#[path = "../memory_tests/rebuild.rs"]
mod rebuild_tests;

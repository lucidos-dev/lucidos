use tokio::sync::Mutex;
use uuid::Uuid;

use crate::engine::event_bus::{BusEvent, EventBus};
use crate::engine::model_call::CallDetail;
use crate::engine::session_copy::SessionCopy;
pub(crate) use crate::engine::session_copy::SideQuestionFailure;
use crate::engine::side_question_policy::SIDE_QUESTION_TIMEOUT;
use crate::engine::thread_events::{EventMeta, MessageOrigin, ThreadEvent};
use crate::engine::types::ChatImage;
use crate::engine::LucidosEngine;
use crate::runtime::SessionCopyReply;

pub(crate) const INTERRUPTED_BY_RESTART: &str = "Interrupted by a restart. Ask again.";

pub(crate) const EMPTY_QUESTION: &str = "Type the side question first.";
pub(crate) const NO_SUCH_THREAD: &str = "Side questions work once this thread has started.";
const NO_SESSION_YET: &str =
    "This thread has no coding-agent session yet. Wait for its first reply, then ask again.";

const REMEMBERED_CC_PROMPTS: usize = 128;

/// INVARIANT: Serializes the duplicate-id check with the ask's record. Held only for
/// those two quick writes, never across the answer.
static ASK_ADMISSION: Mutex<()> = Mutex::const_new(());

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SideQuestionAgent {
    CodingAgent(crate::core::coding_agent::AgentId),
    Lucidos,
}

type ThreadRow = (String, Option<String>, String);

fn agent_for(
    row: Option<ThreadRow>,
    registry: &crate::runtime::AgentRegistry,
) -> Result<SideQuestionAgent, &'static str> {
    match row {
        None => Err(NO_SUCH_THREAD),
        Some((_, _, state)) if state == "composing" => Err(NO_SUCH_THREAD),
        Some((source, coding_agent, _))
            if crate::engine::thread_lifecycle::is_coding_agent_source(&source) =>
        {
            let id = registry
                .parse_stored(coding_agent.as_deref())
                .map_err(|_| NO_SUCH_THREAD)?;
            if !registry
                .capabilities(&id)
                .is_some_and(|caps| caps.supports_side_questions)
            {
                return Err(NO_SUCH_THREAD);
            }
            Ok(SideQuestionAgent::CodingAgent(id))
        }
        Some(_) => Ok(SideQuestionAgent::Lucidos),
    }
}

async fn check_thread(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    registry: &crate::runtime::AgentRegistry,
) -> Result<SideQuestionAgent, SideQuestionFailure> {
    let row: Option<ThreadRow> = sqlx::query_as(
        "SELECT source, coding_agent, state FROM thread_summaries WHERE thread_id = $1",
    )
    .bind(thread_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| SideQuestionFailure::Failed(format!("Could not read the thread: {e}")))?;
    agent_for(row, registry).map_err(SideQuestionFailure::Refused)
}

fn check_images(workspace: &std::path::Path, hashes: &[String]) -> Result<(), SideQuestionFailure> {
    match hashes
        .iter()
        .find(|hash| crate::core::blobs::resolve_blob(workspace, hash).is_none())
    {
        Some(hash) => Err(SideQuestionFailure::UnknownImage(format!(
            "The side question names image {hash}, which was never uploaded to this workspace"
        ))),
        None => Ok(()),
    }
}

fn load_images(
    workspace: &std::path::Path,
    hashes: &[String],
) -> Result<Vec<ChatImage>, SideQuestionFailure> {
    hashes
        .iter()
        .map(|hash| {
            crate::core::blobs::read_blob_as_base64(workspace, hash)
                .map(|(base64, mime_type)| ChatImage { base64, mime_type })
                .ok_or_else(|| {
                    SideQuestionFailure::Failed(format!(
                        "Image {hash} was deleted before it was read"
                    ))
                })
        })
        .collect()
}

async fn was_asked(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    side_question_id: Uuid,
) -> Result<bool, SideQuestionFailure> {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (
            SELECT 1 FROM events
             WHERE aggregate = 'thread'
               AND aggregate_id = $1
               AND event_type = 'SideQuestionAsked'
               AND payload->>'side_question_id' = $2
        )",
    )
    .bind(thread_id.to_string())
    .bind(side_question_id.to_string())
    .fetch_one(pool)
    .await
    .map_err(|e| SideQuestionFailure::Failed(format!("Could not read the thread: {e}")))
}

async fn may_ask(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    side_question_id: Uuid,
) -> Result<bool, SideQuestionFailure> {
    sqlx::query_scalar::<_, bool>(
        "SELECT COUNT(*) FILTER (WHERE event_type = 'SideQuestionAsked')
              = COUNT(*) FILTER (WHERE event_type = 'SideQuestionFailed')
            AND COUNT(*) FILTER (WHERE event_type = 'SideQuestionAnswered') = 0
           FROM events
          WHERE aggregate = 'thread'
            AND aggregate_id = $1
            AND event_type IN ('SideQuestionAsked', 'SideQuestionAnswered', 'SideQuestionFailed')
            AND payload->>'side_question_id' = $2",
    )
    .bind(thread_id.to_string())
    .bind(side_question_id.to_string())
    .fetch_one(pool)
    .await
    .map_err(|e| SideQuestionFailure::Failed(format!("Could not read the thread: {e}")))
}

async fn record(
    bus: &EventBus,
    thread_id: Uuid,
    event: ThreadEvent,
    meta: EventMeta,
) -> Result<(), SideQuestionFailure> {
    bus.emit(BusEvent::Thread {
        thread_id,
        event,
        meta,
    })
    .await
    .map(|_| ())
    .map_err(|e| SideQuestionFailure::Failed(format!("Could not record the side question: {e}")))
}

fn settled_event(
    side_question_id: Uuid,
    outcome: &Result<String, SideQuestionFailure>,
) -> ThreadEvent {
    match outcome {
        Ok(answer) => ThreadEvent::SideQuestionAnswered {
            side_question_id,
            answer: answer.clone(),
        },
        Err(failure) => ThreadEvent::SideQuestionFailed {
            side_question_id,
            error: match failure {
                SideQuestionFailure::Refused(text) => text.to_string(),
                SideQuestionFailure::Failed(text) | SideQuestionFailure::UnknownImage(text) => {
                    text.clone()
                }
                SideQuestionFailure::AlreadyAsked | SideQuestionFailure::NotAsked => {
                    "The side question could not be asked.".to_string()
                }
            },
        },
    }
}

/// INVARIANT: Record a failure for every ask no answer or failure settled. Run once at
/// startup, since the process that would have settled them is gone.
pub(crate) async fn fail_unsettled_side_questions(
    pool: &sqlx::PgPool,
    bus: &EventBus,
) -> Result<usize, sqlx::Error> {
    let unsettled: Vec<(String, String)> = sqlx::query_as(
        "SELECT aggregate_id, payload->>'side_question_id'
           FROM events
          WHERE aggregate = 'thread'
            AND event_type IN ('SideQuestionAsked', 'SideQuestionAnswered', 'SideQuestionFailed')
          GROUP BY aggregate_id, payload->>'side_question_id'
         HAVING COUNT(*) FILTER (WHERE event_type = 'SideQuestionAsked')
              > COUNT(*) FILTER (WHERE event_type <> 'SideQuestionAsked')",
    )
    .fetch_all(pool)
    .await?;
    let mut failed = 0;
    for (thread_id, side_question_id) in unsettled {
        let (Ok(thread_id), Ok(side_question_id)) = (
            Uuid::parse_str(&thread_id),
            Uuid::parse_str(&side_question_id),
        ) else {
            crate::log_legacy!(
                "[SideQuestion] Skipping an unsettled side question with a malformed id: thread {thread_id:?}, id {side_question_id:?}"
            );
            continue;
        };
        let event = ThreadEvent::SideQuestionFailed {
            side_question_id,
            error: INTERRUPTED_BY_RESTART.to_string(),
        };
        match record(bus, thread_id, event, EventMeta::NONE).await {
            Ok(()) => failed += 1,
            Err(e) => crate::log_legacy!(
                "[SideQuestion] Could not fail interrupted side question {side_question_id} on thread {thread_id}: {e:?}"
            ),
        }
    }
    Ok(failed)
}

pub async fn recover_unsettled_side_questions(engine: &LucidosEngine) {
    engine.recover_unsettled_side_questions().await;
}

#[easy_ext::ext(AgentSessionSideQuestionExt)]
pub(crate) impl LucidosEngine {
    async fn ask_side_question(
        &self,
        thread_id: Uuid,
        side_question_id: Uuid,
        question: &str,
        image_hashes: &[String],
        actor: MessageOrigin,
    ) -> Result<String, SideQuestionFailure> {
        let question = question.trim();
        if question.is_empty() {
            return Err(SideQuestionFailure::Refused(EMPTY_QUESTION));
        }
        let agent = check_thread(self.pool(), thread_id, self.agent_registry()).await?;
        if crate::core::store::review::is_review_thread(self.pool(), thread_id)
            .await
            .map_err(|e| SideQuestionFailure::Failed(format!("Could not read the thread: {e}")))?
        {
            return Err(SideQuestionFailure::Refused(
                "Review sub-threads do not keep resumable transcripts for side questions.",
            ));
        }
        check_images(self.workspace_path(), image_hashes)?;
        if let SideQuestionAgent::CodingAgent(ref agent_id) = agent {
            if !self.has_session(thread_id, agent_id).await? {
                return Err(SideQuestionFailure::Refused(NO_SESSION_YET));
            }
        }
        {
            let _admission = ASK_ADMISSION.lock().await;
            if !may_ask(self.pool(), thread_id, side_question_id).await? {
                return Err(SideQuestionFailure::AlreadyAsked);
            }
            let asked = ThreadEvent::SideQuestionAsked {
                side_question_id,
                question: question.to_string(),
                image_hashes: image_hashes.to_vec(),
            };
            record(
                &self.event_bus,
                thread_id,
                asked,
                EventMeta::with_actor(Some(actor)),
            )
            .await?;
        }
        let deadline = tokio::time::Instant::now() + SIDE_QUESTION_TIMEOUT;
        let outcome = match agent {
            SideQuestionAgent::CodingAgent(ref agent_id) => {
                if !self.agent_registry().contains(agent_id) {
                    Err(SideQuestionFailure::Refused(NO_SUCH_THREAD))
                } else {
                    match load_images(self.workspace_path(), image_hashes) {
                        Ok(images) => {
                            self.answer_driver_side_question(
                                thread_id, agent_id, question, &images, deadline,
                            )
                            .await
                        }
                        Err(failure) => Err(failure),
                    }
                }
            }
            SideQuestionAgent::Lucidos => match load_images(self.workspace_path(), image_hashes) {
                Err(failure) => Err(failure),
                Ok(images) => match self.chat_port() {
                    Some(port) => port
                        .answer_lucidos_side_question(self, thread_id, question, &images, deadline)
                        .await
                        .map_err(SideQuestionFailure::Failed),
                    None => Err(SideQuestionFailure::Failed(
                        "ChatPort not registered".to_string(),
                    )),
                },
            },
        };
        let settled = settled_event(side_question_id, &outcome);
        record(&self.event_bus, thread_id, settled, EventMeta::NONE).await?;
        outcome
    }

    async fn has_session(
        &self,
        thread_id: Uuid,
        agent_id: &crate::core::coding_agent::AgentId,
    ) -> Result<bool, SideQuestionFailure> {
        let supports_account_pin = self
            .agent_registry()
            .capabilities(agent_id)
            .is_some_and(|caps| caps.supports_account_pin);
        if !supports_account_pin {
            if !self.agent_registry().contains(agent_id) {
                return Ok(false);
            }
            return Ok(super::resume::lookup_latest_session_id_for_agent_id(
                self.pool(),
                thread_id,
                agent_id,
            )
            .await
            .is_some());
        }
        let pool = self.pool();
        let recorded_pin = super::lookup_pinned_cc_config_dir(pool, thread_id)
            .await
            .map_err(|e| SideQuestionFailure::Failed(format!("Could not read the thread: {e}")))?;
        let pinned_dir = recorded_pin.as_ref().map(|pin| pin.dir.as_str());
        let Some(sid) = super::resume::resume_sid_for_account(pool, thread_id, pinned_dir).await
        else {
            return Ok(false);
        };
        Ok(!self.side_question_needs_fresh_session(thread_id, agent_id, &sid)?)
    }

    fn side_question_needs_fresh_session(
        &self,
        thread_id: Uuid,
        agent_id: &crate::core::coding_agent::AgentId,
        sid: &str,
    ) -> Result<bool, SideQuestionFailure> {
        if !self
            .agent_registry()
            .get(agent_id)
            .is_some_and(|driver| driver.uses_cwd_keyed_sessions())
        {
            return Ok(false);
        }
        crate::core::workspace_relocation::native_session_starts_fresh(
            self.workspace_path(),
            thread_id,
            sid,
        )
        .map_err(|e| {
            SideQuestionFailure::Failed(format!("Could not check the workspace move: {e}"))
        })
    }

    fn remember_cc_system_prompt(&self, thread_id: Uuid, prompt: &str) {
        let mut prompts = self
            .cc_system_prompts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if prompts.len() >= REMEMBERED_CC_PROMPTS && !prompts.contains_key(&thread_id) {
            if let Some(evicted) = prompts.keys().next().copied() {
                prompts.remove(&evicted);
            }
        }
        prompts.insert(thread_id, prompt.to_string());
    }

    async fn recover_unsettled_side_questions(&self) {
        match fail_unsettled_side_questions(self.pool(), &self.event_bus).await {
            Ok(0) => {}
            Ok(failed) => log_legacy!(
                "[SideQuestion] Failed {} side questions a restart interrupted",
                failed
            ),
            Err(e) => log_legacy!(
                "[SideQuestion] Could not recover unsettled side questions: {}",
                e
            ),
        }
    }

    async fn dismiss_side_question(
        &self,
        thread_id: Uuid,
        side_question_id: Uuid,
        actor: MessageOrigin,
    ) -> Result<(), SideQuestionFailure> {
        if !was_asked(self.pool(), thread_id, side_question_id).await? {
            return Err(SideQuestionFailure::NotAsked);
        }
        let dismissed = ThreadEvent::SideQuestionDismissed { side_question_id };
        record(
            &self.event_bus,
            thread_id,
            dismissed,
            EventMeta::with_actor(Some(actor)),
        )
        .await
    }

    async fn answer_driver_side_question(
        &self,
        thread_id: Uuid,
        agent_id: &crate::core::coding_agent::AgentId,
        question: &str,
        images: &[ChatImage],
        deadline: tokio::time::Instant,
    ) -> Result<String, SideQuestionFailure> {
        let copy = self.session_copy_for(thread_id, agent_id).await?;
        let args = copy.spawn_args(self.workspace_path(), thread_id);
        let reply = self
            .agent_registry()
            .ask_side_question(agent_id, args, question, images, deadline)
            .await
            .map_err(|e| SideQuestionFailure::Failed(e.to_string()))?;
        finish_driver_side_question(
            &self.event_bus,
            thread_id,
            &copy.model_of(&reply),
            question,
            agent_id,
            reply,
        )
        .await
    }

    async fn session_copy(&self, thread_id: Uuid) -> Result<SessionCopy, SideQuestionFailure> {
        let stored: Option<String> =
            sqlx::query_scalar("SELECT coding_agent FROM thread_summaries WHERE thread_id = $1")
                .bind(thread_id)
                .fetch_optional(self.pool())
                .await
                .map_err(|e| {
                    SideQuestionFailure::Failed(format!("Could not read the thread: {e}"))
                })?
                .flatten();
        let agent_id = self
            .agent_registry()
            .parse_stored(stored.as_deref())
            .map_err(SideQuestionFailure::Failed)?;
        self.session_copy_for(thread_id, &agent_id).await
    }

    async fn session_copy_for(
        &self,
        thread_id: Uuid,
        agent_id: &crate::core::coding_agent::AgentId,
    ) -> Result<SessionCopy, SideQuestionFailure> {
        let pool = self.pool();
        let caps = self
            .agent_registry()
            .capabilities(agent_id)
            .unwrap_or_default();
        let recorded_pin = if caps.supports_account_pin {
            super::lookup_pinned_cc_config_dir(pool, thread_id)
                .await
                .map_err(|e| {
                    SideQuestionFailure::Failed(format!("Could not read the thread: {e}"))
                })?
        } else {
            None
        };
        let pinned_dir = recorded_pin.as_ref().map(|pin| pin.dir.as_str());
        let session_id = if caps.supports_account_pin {
            super::resume::resume_sid_for_account(pool, thread_id, pinned_dir).await
        } else {
            super::resume::lookup_latest_session_id_for_agent_id(pool, thread_id, agent_id).await
        }
        .ok_or(SideQuestionFailure::Refused(NO_SESSION_YET))?;
        if self.side_question_needs_fresh_session(thread_id, agent_id, &session_id)? {
            return Err(SideQuestionFailure::Refused("This workspace moved without resuming Claude Code. Send a message in the thread to start its new session first."));
        }
        let worktree =
            super::resume::lookup_latest_worktree_path(pool, thread_id, self.workspace_path())
                .await;
        let cwd = match worktree {
            Some(path) if tokio::fs::metadata(&path).await.is_ok_and(|m| m.is_dir()) => path,
            _ => self.workspace_path().to_path_buf(),
        };
        let (model, effort) = self.cc_applied_settings_on_id(thread_id, agent_id).await;
        let system_prompt = self
            .cc_system_prompts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&thread_id)
            .cloned();
        let user_env =
            crate::core::EnvironmentVariableStore::spawn_pairs(pool, "SideQuestion").await;
        // INVARIANT: Computed from the same cwd as the session's own spawn, so both name
        // the same directories and share one prompt prefix.
        let additional_directories = self
            .agent_registry()
            .resolve_additional_directories(agent_id, &cwd, self.workspace_path())
            .await;
        let sandbox = crate::runtime::agent_sandbox::Sandbox::for_thread(
            pool,
            self.workspace_path(),
            &cwd,
            thread_id,
        )
        .await
        .map_err(|e| SideQuestionFailure::Failed(e.to_string()))?
        .for_worktree(self.workspace_path(), &cwd);
        let sandbox = crate::runtime::docker_relay::for_thread(sandbox, thread_id);
        let build_slot_class = crate::engine::ports::landing::repair_build_class(pool, thread_id)
            .await
            .map_err(|error| {
                SideQuestionFailure::Failed(format!("Could not read repair build class: {error}"))
            })?;
        let approved_billing_provider = super::spawn_gate::metered_billing::check_side_question(
            self,
            thread_id,
            agent_id,
            model.as_deref(),
        )
        .await?;
        Ok(SessionCopy {
            build_slot_class,
            cwd,
            session_id,
            system_prompt,
            account_pin: recorded_pin.map(|pin| pin.resolve(&user_env)),
            model,
            effort,
            allowed_tools: self.agent_registry().render_allowed_tools(
                agent_id,
                crate::engine::permission::tool_grants::granted_lines(
                    &self.event_bus,
                    crate::core::grants::GrantFile::CodingAgentTools,
                    None,
                )
                .await
                .standing,
            ),
            user_env,
            binary_override: crate::engine::ports::agent_loop::configured_binary_override_for_id(
                self, agent_id,
            )
            .await,
            permission_mode: self
                .agent_registry()
                .stored_permission_mode(agent_id, pool)
                .await,
            additional_directories,
            sandbox,
            approved_billing_provider,
        })
    }
}

async fn finish_driver_side_question(
    bus: &EventBus,
    thread_id: Uuid,
    model: &str,
    question: &str,
    agent_id: &crate::core::coding_agent::AgentId,
    reply: SessionCopyReply,
) -> Result<String, SideQuestionFailure> {
    let capture =
        crate::engine::AuxCapture::new(bus, thread_id, crate::engine::ContextPurpose::SideQuestion);
    crate::engine::session_copy::record_session_copy_cost(
        &reply,
        &capture,
        model,
        question.chars().count(),
        CallDetail {
            telemetry_owned_by_cli: *agent_id
                == crate::core::coding_agent::CodingAgent::ClaudeCode.agent_id(),
            ..CallDetail::default()
        },
    )
    .await;
    reply
        .answer
        .map(|mut answer| {
            answer.truncate(lucidos_turn_markers::strip_trailing_markers(&answer).len());
            answer
        })
        .map_err(SideQuestionFailure::Failed)
}

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub async fn answer_driver_side_question_for_test(
    engine: &LucidosEngine,
    thread_id: Uuid,
    agent_id: &crate::core::coding_agent::AgentId,
    question: &str,
    hashes: &[String],
    deadline: tokio::time::Instant,
) -> Result<String, SideQuestionFailure> {
    let images = load_images(engine.workspace_path(), hashes)?;
    engine
        .answer_driver_side_question(thread_id, agent_id, question, &images, deadline)
        .await
}

#[cfg(test)]
#[path = "side_question_tests.rs"]
mod tests;

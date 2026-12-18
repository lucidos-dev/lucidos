//! Live implementation of [`VoiceCallHost`] registered by `lucidos-engine-bin`.

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;

use super::answer_check::ThreadAnswerCheck;
use super::build::provider_for;
use super::call::{opening_for, run_call, CallSubject, CallTransport};
use super::decision::ThreadDecisions;
use super::doer::ThreadTurn;
use super::provider::VoiceProvider;
use crate::engine::ports::voice::{PreparedVoiceCall, VoiceCallHost};
use crate::engine::thread_events::MessageOrigin;
use crate::engine::LucidosEngine;

/// Root-registered voice call host backed by the live provider registry.
pub struct LiveVoiceCallHost;

struct PreparedLiveCall {
    provider: Arc<dyn VoiceProvider>,
    language: Option<super::SpokenLanguage>,
}

#[async_trait]
impl VoiceCallHost for LiveVoiceCallHost {
    async fn prepare_call(
        &self,
        engine: &Arc<LucidosEngine>,
    ) -> Result<Box<dyn PreparedVoiceCall>, crate::engine::ports::voice::VoiceSetupError> {
        use crate::engine::ports::voice::VoiceSetupError;
        let provider = provider_for(engine).await?;
        let language = super::language::for_workspace(engine.pool())
            .await
            .map_err(|_| VoiceSetupError::ReadLanguage)?;
        Ok(Box::new(PreparedLiveCall { provider, language }))
    }
}

#[async_trait]
impl PreparedVoiceCall for PreparedLiveCall {
    async fn run(
        self: Box<Self>,
        engine: Arc<LucidosEngine>,
        transport: &mut dyn CallTransport,
        thread_id: Uuid,
        session_id: Uuid,
        actor: Option<MessageOrigin>,
    ) {
        let Some(opening) = crate::engine::ports::voice::setup_stage(
            transport,
            "conversation context",
            opening_for(&engine, thread_id, self.language),
        )
        .await
        else {
            return;
        };
        let doer = ThreadTurn::new(engine.clone());
        let decisions = ThreadDecisions::new(engine.clone());
        run_call(
            &engine.event_bus,
            self.provider.as_ref(),
            transport,
            &doer,
            &decisions,
            Arc::new(ThreadAnswerCheck::new(engine.clone())),
            opening,
            CallSubject {
                thread_id,
                session_id,
                actor,
            },
        )
        .await;
    }
}

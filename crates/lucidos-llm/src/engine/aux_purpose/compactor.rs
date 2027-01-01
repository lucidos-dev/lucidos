use serde::Serialize;

use super::{recommended, select_model, ModelSource, Reach, SUMMARY_COMPACTION_PREFS};
use crate::engine::thread_events::ContextPurpose;
use crate::llm::model_registry::{default_effort, ModelRegistry};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactorDefault {
    pub model: &'static str,
    pub effort: &'static str,
}

pub const COMPACTOR_DEFAULTS: &[CompactorDefault] = &[
    CompactorDefault {
        model: "gpt-6.2-sol",
        effort: "low",
    },
    CompactorDefault {
        model: "gemini-4-hydrogen",
        effort: "low",
    },
    CompactorDefault {
        model: "claude-sonnet-5-6",
        effort: "low",
    },
    CompactorDefault {
        model: "claude-sonnet-5-5",
        effort: "low",
    },
];

pub fn default_effort_for(model: &str) -> Option<&'static str> {
    COMPACTOR_DEFAULTS
        .iter()
        .find(|entry| entry.model == model)
        .map(|entry| entry.effort)
}

fn unset_effort(model: &str, registry: &ModelRegistry) -> Option<&'static str> {
    default_effort_for(model).or_else(|| default_effort(registry, model))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CompactorSelection {
    pub model: String,
    pub effort: Option<String>,
    pub source: ModelSource,
}

pub fn select_compactor(
    stored_model: Option<String>,
    stored_effort: Option<String>,
    chat_model: &str,
    registry: &ModelRegistry,
    reach: &Reach,
) -> CompactorSelection {
    let (model, source) = select_model(
        stored_model,
        &recommended(ContextPurpose::SummaryCompaction, registry),
        chat_model,
        registry,
        reach,
    );
    let effort = stored_effort.or_else(|| unset_effort(&model, registry).map(str::to_string));
    CompactorSelection {
        model,
        effort,
        source,
    }
}

pub async fn compactor_selection(
    pool: &sqlx::PgPool,
    registry: &ModelRegistry,
    reach: &Reach,
    chat_model: &str,
) -> CompactorSelection {
    let pair = SUMMARY_COMPACTION_PREFS;
    select_compactor(
        pair.model.read(pool).await,
        pair.reasoning.read(pool).await,
        chat_model,
        registry,
        reach,
    )
}

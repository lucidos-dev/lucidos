//! INVARIANT: Whether the command judge has a model to run on. It never falls back to
//! the chat model. An unresolved judge never refuses a turn: each command that needs
//! the judge gates on the owner instead.
//! Plan: `docs/plans/2026-12-18-command-judge-failures-never-break-work.md`, decision 11.

use sqlx::PgPool;

use super::{asks_no_model, recommended, AuxSelection, ModelSource, Reach};
use crate::engine::thread_events::permission::JudgeSuggestion;
use crate::engine::thread_events::ContextPurpose;
use crate::llm::judgment::{system_one_for, JudgmentSite};
use crate::llm::model_registry::{GenerationRule, ModelRegistry};

const FIX: &str = "Pick a judge model under Settings → Models → Background tasks → Command judge, \
                   or turn the judge off under Settings → Permissions → Command safety";

pub async fn unresolved_judge(
    pool: &PgPool,
    selection: &AuxSelection,
    registry: &ModelRegistry,
) -> Option<String> {
    let reason = unresolved_reason(
        selection,
        &recommended(ContextPurpose::CommandJudge, registry),
    )?;
    (!system_one_judges(pool).await).then_some(reason)
}

async fn system_one_judges(pool: &PgPool) -> bool {
    let unused_timeout = std::time::Duration::from_secs(1);
    system_one_for(pool, JudgmentSite::CommandGuard, unused_timeout)
        .await
        .is_some()
}

/// INVARIANT: The one model a judge-failure notice suggests. Only a measured judge model
/// a configured provider serves, never the failing one. A model on the failing pick's
/// own provider wins, so command text stays where the owner sent it (ADR 0247).
pub fn judge_suggestion(
    registry: &ModelRegistry,
    reach: &Reach,
    failing: Option<&str>,
) -> Option<JudgeSuggestion> {
    let failing_provider = failing
        .and_then(|model| reach.route(registry, model))
        .map(|route| route.provider);
    let rule = GenerationRule::NamedOrNewer;
    let served: Vec<JudgeSuggestion> = recommended(ContextPurpose::CommandJudge, registry)
        .into_iter()
        .filter(|model| Some(model.as_str()) != failing)
        .filter(|model| reach.serves(registry, model, rule))
        .filter_map(|model| {
            let provider = reach.route(registry, &model)?.provider;
            Some(JudgeSuggestion { model, provider })
        })
        .collect();
    served
        .iter()
        .find(|offer| Some(offer.provider) == failing_provider)
        .or_else(|| served.first())
        .cloned()
}

pub fn unresolved_reason(selection: &AuxSelection, recommended: &[String]) -> Option<String> {
    if selection.model == crate::llm::MOCK_MODEL {
        return None;
    }
    if asks_no_model(ContextPurpose::CommandJudge, selection.source) {
        return Some(format!(
            "No configured provider serves a command judge model ({}). {FIX}.",
            recommended.join(", ")
        ));
    }
    match (selection.source, selection.reachable) {
        (ModelSource::Preference, false) => Some(format!(
            "No configured provider serves the chosen command judge model '{}'. {FIX}.",
            selection.model
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selection(model: &str, source: ModelSource, reachable: bool) -> AuxSelection {
        AuxSelection {
            model: model.to_string(),
            reasoning: None,
            source,
            generation_rule: crate::llm::model_registry::GenerationRule::NamedOrNewer,
            reachable,
            generation: None,
            fallback: None,
            not_served: Vec::new(),
            needs_vision: false,
            vision: false,
        }
    }

    fn list() -> Vec<String> {
        vec!["gemini-4-hydrogen".to_string(), "gpt-6-luna".to_string()]
    }

    #[test]
    fn a_reachable_default_or_pick_resolves() {
        for source in [ModelSource::Default, ModelSource::Preference] {
            assert_eq!(
                unresolved_reason(&selection("gpt-6-luna", source, true), &list()),
                None,
                "{source:?}"
            );
        }
    }

    #[test]
    fn the_chat_model_never_resolves_and_the_reason_names_the_list() {
        let reason = unresolved_reason(
            &selection("claude-opus-5-5", ModelSource::ChatModel, true),
            &list(),
        )
        .expect("unresolved");
        assert!(reason.contains("gemini-4-hydrogen, gpt-6-luna"), "{reason}");
        assert!(
            reason.contains("Settings → Models → Background tasks → Command judge"),
            "{reason}"
        );
        assert!(!reason.contains("claude-opus-5-5"), "{reason}");
    }

    #[test]
    fn an_unserved_pick_is_named() {
        let reason = unresolved_reason(
            &selection("z-ai/glm-5.2", ModelSource::Preference, false),
            &list(),
        )
        .expect("unresolved");
        assert!(reason.contains("'z-ai/glm-5.2'"), "{reason}");
    }

    fn suggest(kinds: &[ProviderKind], failing: Option<&str>) -> Option<JudgeSuggestion> {
        let registry = crate::llm::model_registry::empty();
        judge_suggestion(&registry, &Reach::configured(kinds), failing)
    }

    use crate::llm::model_registry::ProviderKind;

    #[test]
    fn the_suggestion_is_a_measured_model_other_than_the_failing_one() {
        let registry = crate::llm::model_registry::empty();
        let measured = recommended(ContextPurpose::CommandJudge, &registry);
        let all = &ProviderKind::ALL;
        for failing in &measured {
            let offer = suggest(all, Some(failing)).expect("another measured model is served");
            assert_ne!(&offer.model, failing);
            assert!(measured.contains(&offer.model), "{offer:?}");
        }
    }

    #[test]
    fn the_suggestion_prefers_the_failing_picks_own_provider() {
        let registry = crate::llm::model_registry::empty();
        let reach = Reach::configured(&ProviderKind::ALL);
        let measured = recommended(ContextPurpose::CommandJudge, &registry);
        for failing in &measured {
            let own = reach.route(&registry, failing).map(|r| r.provider);
            let same_provider_exists = measured
                .iter()
                .any(|m| m != failing && reach.route(&registry, m).map(|r| r.provider) == own);
            let offer = suggest(&ProviderKind::ALL, Some(failing)).expect("an offer");
            if same_provider_exists {
                assert_eq!(Some(offer.provider), own, "{failing}: {offer:?}");
            }
        }
    }

    #[test]
    fn no_suggestion_when_no_measured_model_is_served() {
        assert_eq!(suggest(&[ProviderKind::XAi], Some("grok-4.6")), None);
    }

    #[test]
    fn the_mock_resolves() {
        let mock = selection(crate::llm::MOCK_MODEL, ModelSource::ChatModel, true);
        assert_eq!(unresolved_reason(&mock, &list()), None);
    }
}

use std::sync::{Arc, RwLock};

use super::*;
use crate::core::preference_catalog::{BACKGROUND_MODEL, COMMAND_JUDGE_MODEL};
use crate::llm::model_registry::{load_from_db, resolve_route, Generation, ProviderKind};
use crate::test_support::{setup_test_db, teardown_test_db};

const CHAT_MODEL_PURPOSES: &[ContextPurpose] = &[
    ContextPurpose::Title,
    ContextPurpose::ChangeSummary,
    ContextPurpose::ImageDescribe,
    ContextPurpose::Memory,
    ContextPurpose::ConversationSummary,
    ContextPurpose::QueryClassification,
    ContextPurpose::MemoryFind,
    ContextPurpose::CommandJudge,
    ContextPurpose::ReadDecision,
    ContextPurpose::ProseHandoff,
    ContextPurpose::VoiceAnswerCheck,
    ContextPurpose::WakeDecision,
];

const CHAT_MODEL: &str = "claude-opus-5-5";

type Served = (&'static str, ProviderKind);

fn only(kinds: &[ProviderKind]) -> impl Fn(ProviderKind) -> bool + '_ {
    move |kind| kinds.contains(&kind)
}

fn resolved(
    registry: &ModelRegistry,
    purpose: ContextPurpose,
    kinds: &[ProviderKind],
) -> (String, ModelSource, Option<ProviderKind>) {
    let (model, source) = select(
        None,
        &keep_capable(purpose, recommended_with(purpose, None), registry),
        CHAT_MODEL,
        registry,
        &Reach::configured(kinds),
    );
    let provider = resolve_route(registry, &model, None, only(kinds))
        .ok()
        .map(|route| route.provider);
    (model, source, provider)
}

#[tokio::test]
async fn measured_short_calls_run_hydrogen_at_low_with_the_widened_budget() {
    let (pool, db_name) = setup_test_db().await;
    let registry: ModelRegistry = Arc::new(RwLock::new(load_from_db(&pool).await));
    for provider in [
        ProviderKind::Vertex,
        ProviderKind::GitHubCopilot,
        ProviderKind::OpenRouter,
    ] {
        for purpose in [
            ContextPurpose::CommandJudge,
            ContextPurpose::ReadDecision,
            ContextPurpose::WakeDecision,
        ] {
            let (model, source, actual_provider) = resolved(&registry, purpose, &[provider]);
            assert_eq!(model, "gemini-4-hydrogen");
            assert_eq!(source, ModelSource::Default);
            assert_eq!(actual_provider, Some(provider));
            let route = resolve_route(&registry, &model, None, only(&[provider])).unwrap();
            let effort = super::super::model_source(purpose)
                .prefs()
                .unwrap()
                .reasoning
                .unwrap()
                .default_text();
            assert_eq!(
                crate::llm::reasoning::clamp_effort(effort, provider, &route.wire_id),
                Some("low")
            );
            let budget = super::super::budget_for(purpose);
            assert_eq!(budget.attempt_timeout.as_secs(), 30);
            assert_eq!(budget.deadline.as_secs(), 45);
        }
    }
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_default_follows_the_configured_providers() {
    use ProviderKind::*;
    let (pool, db_name) = setup_test_db().await;
    let registry: ModelRegistry = Arc::new(RwLock::new(load_from_db(&pool).await));
    let haiku = "claude-haiku-5-5";
    let luna = "gpt-6-luna";
    let sol = "gpt-6.2-sol";
    let hydrogen = "gemini-4-hydrogen";
    let sonnet = "claude-sonnet-5-5";
    type Row<'a> = (
        &'a [ProviderKind],
        Served,
        Option<Served>,
        Served,
        Served,
        Served,
        Option<Served>,
    );
    let rows: &[Row] = &[
        (
            &[Vertex],
            (haiku, Vertex),
            Some((hydrogen, Vertex)),
            (haiku, Vertex),
            (hydrogen, Vertex),
            (hydrogen, Vertex),
            Some((hydrogen, Vertex)),
        ),
        (
            &ProviderKind::ALL,
            (haiku, ClaudeGateway),
            Some((hydrogen, GitHubCopilot)),
            (luna, ChatGptPlan),
            (sol, ChatGptPlan),
            (hydrogen, GitHubCopilot),
            Some((hydrogen, GitHubCopilot)),
        ),
        (
            &[Vertex, Anthropic],
            (haiku, Vertex),
            Some((hydrogen, Vertex)),
            (haiku, Vertex),
            (hydrogen, Vertex),
            (hydrogen, Vertex),
            Some((hydrogen, Vertex)),
        ),
        (
            &[OpenRouter],
            (haiku, OpenRouter),
            Some((hydrogen, OpenRouter)),
            (luna, OpenRouter),
            (sol, OpenRouter),
            (hydrogen, OpenRouter),
            Some((hydrogen, OpenRouter)),
        ),
        (
            &[OpenAi],
            (luna, OpenAi),
            Some((luna, OpenAi)),
            (luna, OpenAi),
            (sol, OpenAi),
            (luna, OpenAi),
            Some((sol, OpenAi)),
        ),
        (
            &[Anthropic],
            (haiku, Anthropic),
            Some((haiku, Anthropic)),
            (haiku, Anthropic),
            (sonnet, Anthropic),
            (haiku, Anthropic),
            None,
        ),
        (
            &[OpenAi, Anthropic],
            (haiku, Anthropic),
            Some((luna, OpenAi)),
            (luna, OpenAi),
            (sol, OpenAi),
            (luna, OpenAi),
            Some((sol, OpenAi)),
        ),
    ];
    for (kinds, most, judge, extraction, summary, read, wake) in rows {
        for purpose in CHAT_MODEL_PURPOSES {
            let expected = match purpose {
                ContextPurpose::CommandJudge => judge.as_ref(),
                ContextPurpose::Memory => Some(extraction),
                ContextPurpose::ConversationSummary => Some(summary),
                ContextPurpose::ReadDecision
                | ContextPurpose::ProseHandoff
                | ContextPurpose::VoiceAnswerCheck => Some(read),
                ContextPurpose::WakeDecision => wake.as_ref(),
                _ => Some(most),
            };
            let (model, source, provider) = resolved(&registry, *purpose, kinds);
            match expected {
                Some((expected, served_by)) => assert_eq!(
                    (model.as_str(), source, provider),
                    (*expected, ModelSource::Default, Some(*served_by)),
                    "{purpose:?} on {kinds:?}"
                ),
                None => assert_eq!(
                    (model.as_str(), source),
                    (CHAT_MODEL, ModelSource::ChatModel),
                    "{purpose:?} on {kinds:?}"
                ),
            }
        }
    }
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn every_provider_family_reaches_a_measured_judge_model() {
    use ProviderKind::*;
    let (pool, db_name) = setup_test_db().await;
    let registry: ModelRegistry = Arc::new(RwLock::new(load_from_db(&pool).await));
    for (kinds, expected) in [
        (&[ChatGptPlan][..], ("gpt-6-luna", ChatGptPlan)),
        (&[ClaudeGateway], ("claude-haiku-5-5", ClaudeGateway)),
    ] {
        let (model, source, provider) = resolved(&registry, ContextPurpose::CommandJudge, kinds);
        assert_eq!(
            (model.as_str(), source, provider),
            (expected.0, ModelSource::Default, Some(expected.1)),
            "{kinds:?}"
        );
    }
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn with_no_recommended_model_reachable_the_chat_model_runs() {
    use ProviderKind::*;
    let (pool, db_name) = setup_test_db().await;
    let registry: ModelRegistry = Arc::new(RwLock::new(load_from_db(&pool).await));
    for kinds in [&[Local][..], &[XAi], &[OpenCodeFree]] {
        for purpose in CHAT_MODEL_PURPOSES {
            let (model, source, _) = resolved(&registry, *purpose, kinds);
            assert_eq!(
                (model.as_str(), source),
                (CHAT_MODEL, ModelSource::ChatModel),
                "{purpose:?} on {kinds:?}"
            );
        }
    }
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_stored_pick_is_never_substituted() {
    let (pool, db_name) = setup_test_db().await;
    let registry: ModelRegistry = Arc::new(RwLock::new(load_from_db(&pool).await));
    let kinds = [ProviderKind::Anthropic];
    let (model, source) = select(
        Some("gemini-3.1-flash-lite".to_string()),
        &recommended_with(ContextPurpose::Title, None),
        CHAT_MODEL,
        &registry,
        &Reach::configured(&kinds),
    );
    assert_eq!(
        (model.as_str(), source),
        ("gemini-3.1-flash-lite", ModelSource::Preference)
    );
    assert!(!Reach::configured(&kinds).serves(&registry, &model, source.generation_rule()));
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_not_served_default_moves_to_the_next_reachable_model() {
    let (pool, db_name) = setup_test_db().await;
    let registry: ModelRegistry = Arc::new(RwLock::new(load_from_db(&pool).await));
    let haiku = BACKGROUND_MODEL;
    let next = "gemini-4-hydrogen";
    let purpose = ContextPurpose::Title;
    let list = keep_capable(purpose, recommended_with(purpose, None), &registry);
    let fresh = Reach::configured(&[ProviderKind::Vertex]);
    let refused = Reach::refusing(&[ProviderKind::Vertex], &[(ProviderKind::Vertex, haiku)]);
    assert_eq!(list[0], haiku);
    assert_eq!(
        next_reachable(haiku, &list, &registry, &fresh).as_deref(),
        Some(next)
    );
    let (model, source) = select(None, &list, CHAT_MODEL, &registry, &refused);
    assert_eq!((model.as_str(), source), (next, ModelSource::Default));
    assert_eq!(
        passed_over(&model, source, &list, &registry, &refused),
        [haiku]
    );
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_not_served_stored_pick_stays_the_pick() {
    let (pool, db_name) = setup_test_db().await;
    let registry: ModelRegistry = Arc::new(RwLock::new(load_from_db(&pool).await));
    let haiku = "claude-haiku-5-5";
    let purpose = ContextPurpose::CommandJudge;
    let list = recommended_with(purpose, None);
    let retired = Reach::refusing(&[ProviderKind::Vertex], &[(ProviderKind::Vertex, haiku)]);
    let (model, source) = select(
        Some(haiku.to_string()),
        &list,
        CHAT_MODEL,
        &registry,
        &retired,
    );
    assert_eq!((model.as_str(), source), (haiku, ModelSource::Preference));
    let runs = retired.resolve(&registry, &model, source.generation_rule());
    assert_eq!(
        (runs.model.as_str(), runs.generation),
        ("claude-haiku-4-5", Generation::Predecessor)
    );
    assert!(retired.serves(&registry, &model, source.generation_rule()));
    assert_eq!(
        passed_over(&model, source, &list, &registry, &retired),
        [haiku]
    );
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn image_description_skips_a_candidate_that_cannot_read_images() {
    let (pool, db_name) = setup_test_db().await;
    let mut rows = load_from_db(&pool).await;
    rows.get_mut(BACKGROUND_MODEL).unwrap().vision = false;
    let registry: ModelRegistry = Arc::new(RwLock::new(rows));
    let vertex = [ProviderKind::Vertex];
    assert_eq!(
        resolved(&registry, ContextPurpose::ImageDescribe, &vertex),
        (
            "gemini-4-hydrogen".to_string(),
            ModelSource::Default,
            Some(ProviderKind::Vertex)
        )
    );
    assert_eq!(
        resolved(&registry, ContextPurpose::Title, &vertex).0,
        BACKGROUND_MODEL
    );
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_text_only_override_never_leads_image_description() {
    let (pool, db_name) = setup_test_db().await;
    let registry: ModelRegistry = Arc::new(RwLock::new(load_from_db(&pool).await));
    let with_env = |purpose| {
        keep_capable(
            purpose,
            recommended_with(purpose, Some("z-ai/glm-5.2")),
            &registry,
        )
    };
    assert_eq!(with_env(ContextPurpose::Title)[0], "z-ai/glm-5.2");
    let images = with_env(ContextPurpose::ImageDescribe);
    assert!(!images.iter().any(|m| m == "z-ai/glm-5.2"), "{images:?}");
    assert_eq!(images[0], BACKGROUND_MODEL);
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_stored_text_only_pick_stays_the_pick() {
    let (pool, db_name) = setup_test_db().await;
    let registry: ModelRegistry = Arc::new(RwLock::new(load_from_db(&pool).await));
    let purpose = ContextPurpose::ImageDescribe;
    let (model, source) = select(
        Some("z-ai/glm-5.2".to_string()),
        &keep_capable(purpose, recommended_with(purpose, None), &registry),
        CHAT_MODEL,
        &registry,
        &Reach::configured(&ProviderKind::ALL),
    );
    assert_eq!(
        (model.as_str(), source),
        ("z-ai/glm-5.2", ModelSource::Preference)
    );
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[test]
fn the_extraction_override_leads_all_but_the_judge_and_the_wake_decision() {
    let with_env = |purpose| recommended_with(purpose, Some("gemini-4-hydrogen"));
    assert_eq!(with_env(ContextPurpose::Memory)[0], "gemini-4-hydrogen");
    assert!(with_env(ContextPurpose::Memory)[1..].starts_with(
        &purpose_lead(ContextPurpose::Memory)
            .iter()
            .map(|m| m.to_string())
            .collect::<Vec<_>>()
    ));
    assert_eq!(with_env(ContextPurpose::Title)[0], "gemini-4-hydrogen");
    assert_eq!(
        with_env(ContextPurpose::CommandJudge)[0],
        COMMAND_JUDGE_MODEL
    );
    assert_eq!(
        with_env(ContextPurpose::WakeDecision),
        recommended_with(ContextPurpose::WakeDecision, None)
    );
}

#[test]
fn the_lead_then_the_catalog_default_head_the_list_and_nothing_repeats() {
    for purpose in CHAT_MODEL_PURPOSES {
        let list = recommended_with(*purpose, None);
        let pair = model_source(*purpose)
            .prefs()
            .expect("a chat-model purpose");
        let lead = purpose_lead(*purpose);
        assert!(
            list.iter()
                .map(String::as_str)
                .take(lead.len())
                .eq(lead.iter().copied()),
            "{purpose:?}"
        );
        assert_eq!(list[lead.len()], pair.model.default_text(), "{purpose:?}");
        let mut unique = list.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), list.len(), "{purpose:?} repeats a model");
        if measured_only(*purpose) {
            assert_eq!(
                list[lead.len() + 1..],
                *measured_tail(*purpose),
                "{purpose:?}: {list:?}"
            );
            continue;
        }
        for fallback in AUX_FALLBACKS {
            assert!(list.iter().any(|m| m == fallback), "{purpose:?}");
        }
    }
}

#[test]
fn only_a_measured_only_purpose_on_the_chat_model_asks_no_model() {
    for purpose in CHAT_MODEL_PURPOSES {
        for source in [
            ModelSource::Preference,
            ModelSource::Default,
            ModelSource::ChatModel,
        ] {
            assert_eq!(
                asks_no_model(*purpose, source),
                matches!(
                    purpose,
                    ContextPurpose::WakeDecision | ContextPurpose::CommandJudge
                ) && source == ModelSource::ChatModel,
                "{purpose:?} from {source:?}"
            );
        }
    }
}

#[tokio::test]
async fn every_fallback_has_a_registry_row() {
    let (pool, db_name) = setup_test_db().await;
    let rows = load_from_db(&pool).await;
    for fallback in AUX_FALLBACKS {
        assert!(rows.contains_key(*fallback), "{fallback} has no row");
    }
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[test]
fn the_description_names_the_lead_and_every_fallback() {
    use crate::core::preference_catalog::PrefDefault;
    for purpose in super::super::BACKGROUND_ROWS {
        let Some(pair) = model_source(*purpose).prefs() else {
            continue;
        };
        if !matches!(pair.model.spec.default, PrefDefault::Value(_)) {
            continue;
        }
        let fallbacks = if measured_only(*purpose) {
            measured_tail(*purpose)
        } else {
            AUX_FALLBACKS
        };
        for model in purpose_lead(*purpose).iter().chain(fallbacks) {
            assert!(
                pair.model.spec.description.contains(model),
                "{} omits {model}",
                pair.model.key()
            );
        }
    }
}

#[tokio::test]
async fn every_lead_has_a_registry_row() {
    let (pool, db_name) = setup_test_db().await;
    let rows = load_from_db(&pool).await;
    for purpose in CHAT_MODEL_PURPOSES {
        for model in purpose_lead(*purpose) {
            assert!(
                rows.contains_key(model),
                "{purpose:?} leads with {model}, which has no row"
            );
        }
    }
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn every_default_names_a_current_model() {
    let (pool, db_name) = setup_test_db().await;
    let catalog = CHAT_MODEL_PURPOSES
        .iter()
        .filter_map(|purpose| model_source(*purpose).prefs())
        .map(|pair| pair.model.default_text());
    let named: Vec<&str> = catalog
        .chain([
            crate::core::prefs::CHAT_MODEL.default_text(),
            crate::llm::vertex_defaults::GROUNDING_MODEL,
        ])
        .chain(AUX_FALLBACKS.iter().copied())
        .chain(CHAT_MODEL_PURPOSES.iter().flat_map(|p| purpose_lead(*p)))
        .chain(
            CHAT_MODEL_PURPOSES
                .iter()
                .flat_map(|p| measured_tail(*p).iter().copied()),
        )
        .chain(COMPACTOR_DEFAULTS.iter().map(|entry| entry.model))
        .collect();
    for model in named {
        let row = crate::core::ModelStore::get(&pool, model)
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("{model} has no row"));
        assert_eq!(
            crate::core::validate_routes(&row.routes),
            Ok(()),
            "{model} is not routable"
        );
        assert_eq!(row.successor, None, "{model} is retired");
    }
    pool.close().await;
    teardown_test_db(&db_name).await;
}

use super::*;
use crate::llm::intelligence_rungs::{CHAT_EFFORTS, RUNG_ESTIMATES_JSON};

#[derive(Clone)]
pub(crate) struct TestLadderCatalog {
    legacy_default: AgentId,
}

pub(crate) fn test_coding_agent_registry() -> TestLadderCatalog {
    TestLadderCatalog {
        legacy_default: AgentId::new("claude-code").unwrap(),
    }
}

mod test_catalog_impl {
    use super::*;
    use crate::core::preference_catalog::{
        PrefAccess, PrefDefault, PrefScope, PrefSideEffect, PrefSpec, PrefValue,
        CODING_AGENT_EFFORTS,
    };
    use crate::llm::coding_agent_models::{
        default_model_option, validate_effort_against, validate_model_id_against, CcMenuOption,
        ContextWindowSource, CuratedMenuPolicy, CODEX_ADDITIONAL_MODEL_EFFORTS, CODEX_EFFORTS,
        CODEX_RESTRICTED_EFFORTS,
    };
    use crate::llm::model_registry::{ModelRouting, ProviderKind};
    use lucidos_events::core::coding_agent::CodingAgent;
    use std::sync::Arc;

    const PI_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh"];
    const CC_ALIASES: &[(&str, &str)] = &[
        ("opus", "Opus (latest)"),
        ("opus[1m]", "Opus (latest, 1M)"),
        ("sonnet", "Sonnet (latest)"),
        ("haiku", "Haiku (latest)"),
    ];

    fn cc_default() -> CcMenuOption {
        default_model_option("Use the default model for your plan")
    }
    fn codex_default() -> CcMenuOption {
        default_model_option("Use your Codex config's default model")
    }
    fn copilot_fusion() -> CcMenuOption {
        let mut row = CcMenuOption::named("fusion", "Copilot Fusion")
            .with_efforts(&["medium", "high", "max"]);
        row.default_effort = Some("medium".into());
        row
    }
    fn cc_companion(id: &str, option: &CcMenuOption) -> Option<CcMenuOption> {
        if option.context_window.is_some_and(|w| w >= 1_000_000)
            && (id.starts_with("claude-opus-") || id.starts_with("claude-sonnet-"))
            && !id.contains("[1m]")
        {
            let mut companion = option.clone();
            companion.value = format!("{id}[1m]");
            companion.label = format!("{} (1M)", option.label);
            Some(companion)
        } else {
            None
        }
    }
    fn pi_provider(id: &str, row: &ModelRouting) -> Option<ProviderKind> {
        let native = if id.starts_with("claude-") {
            ProviderKind::Anthropic
        } else if id.starts_with("gpt-") {
            ProviderKind::OpenAi
        } else if id.starts_with("grok-") {
            ProviderKind::XAi
        } else if id.starts_with("gemini-") {
            ProviderKind::Vertex
        } else if id.ends_with("-free") {
            ProviderKind::OpenCodeFree
        } else {
            ProviderKind::OpenRouter
        };
        row.routes
            .iter()
            .min_by_key(|r| r.provider != native)
            .map(|r| r.provider)
    }

    fn test_policy(agent: CodingAgent) -> CuratedMenuPolicy {
        match agent {
            CodingAgent::ClaudeCode => CuratedMenuPolicy {
                leading_option: Some(cc_default),
                route_provider: |id, _| {
                    id.starts_with("claude-").then_some(ProviderKind::Anthropic)
                },
                effort_vocabulary: CODING_AGENT_EFFORTS,
                context_window: ContextWindowSource::ProviderOrFirstRoute,
                companion_row: Some(cc_companion),
                trailing_aliases: CC_ALIASES,
                restricted_effort_tiers: &[],
                additional_model_efforts: &[],
            },
            CodingAgent::Codex => CuratedMenuPolicy {
                leading_option: Some(codex_default),
                route_provider: |id, row| {
                    (id.starts_with("gpt-")
                        && row.routes.iter().any(|r| {
                            matches!(r.provider, ProviderKind::ChatGptPlan | ProviderKind::OpenAi)
                        }))
                    .then_some(ProviderKind::ChatGptPlan)
                },
                effort_vocabulary: CODEX_EFFORTS,
                context_window: ContextWindowSource::None,
                companion_row: None,
                trailing_aliases: &[],
                restricted_effort_tiers: CODEX_RESTRICTED_EFFORTS,
                additional_model_efforts: CODEX_ADDITIONAL_MODEL_EFFORTS,
            },
            CodingAgent::Copilot => CuratedMenuPolicy {
                leading_option: Some(copilot_fusion),
                route_provider: |_, row| {
                    row.routes
                        .iter()
                        .any(|r| r.provider == ProviderKind::GitHubCopilot)
                        .then_some(ProviderKind::GitHubCopilot)
                },
                effort_vocabulary: CODING_AGENT_EFFORTS,
                context_window: ContextWindowSource::Provider,
                companion_row: None,
                trailing_aliases: &[],
                restricted_effort_tiers: &[],
                additional_model_efforts: &[],
            },
            CodingAgent::Pi => CuratedMenuPolicy {
                leading_option: None,
                route_provider: pi_provider,
                effort_vocabulary: PI_EFFORTS,
                context_window: ContextWindowSource::None,
                companion_row: None,
                trailing_aliases: &[],
                restricted_effort_tiers: &[],
                additional_model_efforts: &[],
            },
        }
    }

    fn builtin(id: &AgentId) -> Option<CodingAgent> {
        CodingAgent::ALL
            .into_iter()
            .find(|agent| agent.as_str() == id.as_str())
    }

    fn all_pref_specs() -> &'static [&'static PrefSpec] {
        static CC_MODEL: PrefSpec = PrefSpec {
            key: "model_claude_code",
            label: "Claude Code default model",
            access: PrefAccess::Human { hint: "test" },
            scope: PrefScope::Global,
            value: PrefValue::AgentModel {
                allowed_hint: "a model id Claude Code offers",
            },
            default: PrefDefault::Value("claude-opus-5-6"),
            description: "test",
            side_effect: PrefSideEffect::None,
        };
        static CC_EFFORT: PrefSpec = PrefSpec {
            key: "reasoning_claude_code",
            label: "Claude Code default effort",
            access: PrefAccess::Human { hint: "test" },
            scope: PrefScope::Global,
            value: PrefValue::Enum(CODING_AGENT_EFFORTS),
            default: PrefDefault::Value("medium"),
            description: "test",
            side_effect: PrefSideEffect::None,
        };
        static CODEX_MODEL: PrefSpec = PrefSpec {
            key: "model_codex",
            label: "Codex default model",
            access: PrefAccess::Human { hint: "test" },
            scope: PrefScope::Global,
            value: PrefValue::AgentModel {
                allowed_hint: "a model id Codex offers",
            },
            default: PrefDefault::Value("gpt-6.2-sol"),
            description: "test",
            side_effect: PrefSideEffect::None,
        };
        static CODEX_EFFORT: PrefSpec = PrefSpec {
            key: "reasoning_codex",
            label: "Codex default effort",
            access: PrefAccess::Human { hint: "test" },
            scope: PrefScope::Global,
            value: PrefValue::Enum(CODEX_EFFORTS),
            default: PrefDefault::Value("medium"),
            description: "test",
            side_effect: PrefSideEffect::None,
        };
        static PI_MODEL: PrefSpec = PrefSpec {
            key: "model_pi",
            label: "Pi default model",
            access: PrefAccess::Human { hint: "test" },
            scope: PrefScope::Global,
            value: PrefValue::AgentModel {
                allowed_hint: "a model id Pi offers",
            },
            default: PrefDefault::Value("gemini-4-neon"),
            description: "test",
            side_effect: PrefSideEffect::None,
        };
        static PI_EFFORT: PrefSpec = PrefSpec {
            key: "reasoning_pi",
            label: "Pi default effort",
            access: PrefAccess::Human { hint: "test" },
            scope: PrefScope::Global,
            value: PrefValue::Enum(CODING_AGENT_EFFORTS),
            default: PrefDefault::Value("medium"),
            description: "test",
            side_effect: PrefSideEffect::None,
        };
        static COPILOT_MODEL: PrefSpec = PrefSpec {
            key: "model_copilot",
            label: "Copilot default model",
            access: PrefAccess::Human { hint: "test" },
            scope: PrefScope::Global,
            value: PrefValue::AgentModel {
                allowed_hint: "a model id Copilot offers",
            },
            default: PrefDefault::Value("fusion"),
            description: "test",
            side_effect: PrefSideEffect::None,
        };
        static COPILOT_EFFORT: PrefSpec = PrefSpec {
            key: "reasoning_copilot",
            label: "Copilot default effort",
            access: PrefAccess::Human { hint: "test" },
            scope: PrefScope::Global,
            value: PrefValue::Enum(CODING_AGENT_EFFORTS),
            default: PrefDefault::Value("medium"),
            description: "test",
            side_effect: PrefSideEffect::None,
        };
        static SPECS: &[&PrefSpec] = &[
            &CC_MODEL,
            &CC_EFFORT,
            &CODEX_MODEL,
            &CODEX_EFFORT,
            &PI_MODEL,
            &PI_EFFORT,
            &COPILOT_MODEL,
            &COPILOT_EFFORT,
        ];
        SPECS
    }

    impl TestLadderCatalog {
        pub(crate) fn effort_options(&self, id: &AgentId) -> Vec<CcMenuOption> {
            builtin(id).map_or_else(Vec::new, |agent| {
                test_policy(agent).effort_options(&self.model_options(id))
            })
        }
    }

    #[async_trait::async_trait]
    impl AgentLadderCatalog for TestLadderCatalog {
        fn legacy_default_id(&self) -> &AgentId {
            &self.legacy_default
        }
        fn agent_ids(&self) -> Vec<AgentId> {
            CodingAgent::ALL.iter().map(|a| a.agent_id()).collect()
        }
        fn has_agent(&self, id: &AgentId) -> bool {
            builtin(id).is_some()
        }
        fn agent_id_for(&self, agent: CodingAgent) -> Option<AgentId> {
            Some(agent.agent_id())
        }
        fn display_name(&self, id: &AgentId) -> Option<&str> {
            match id.as_str() {
                "claude-code" => Some("Claude Code"),
                "codex" => Some("Codex"),
                "pi" => Some("Pi"),
                "copilot" => Some("Copilot"),
                _ => None,
            }
        }
        fn surface_display_name(&self, surface: &LadderSurface) -> String {
            match surface {
                LadderSurface::Chat => "Lucidos Agent".to_string(),
                LadderSurface::CodingAgent(id) => self
                    .display_name(id)
                    .unwrap_or_else(|| id.as_str())
                    .to_string(),
            }
        }
        fn model_options(&self, id: &AgentId) -> Arc<[CcMenuOption]> {
            builtin(id).map_or_else(
                || Arc::from([]),
                |agent| {
                    test_policy(agent)
                        .curated_options(&crate::llm::model_registry_db::migrated_test_registry())
                        .into()
                },
            )
        }
        fn effort_vocabulary(&self, id: &AgentId) -> &'static [&'static str] {
            builtin(id).map_or(&[], |agent| test_policy(agent).effort_vocabulary)
        }
        fn validate_model_id(&self, id: &AgentId, value: &str) -> Result<(), String> {
            validate_model_id_against(id.as_str(), value, &self.model_options(id))
        }
        fn validate_effort(
            &self,
            id: &AgentId,
            model: Option<&str>,
            effort: Option<&str>,
        ) -> Result<Option<String>, String> {
            validate_effort_against(
                id.as_str(),
                model,
                effort,
                &self.model_options(id),
                &self.effort_options(id),
            )
        }
        fn is_model_refused(&self, _id: &AgentId, _model: &str) -> bool {
            false
        }
        fn uses_workspace_provider_routes(&self, id: &AgentId) -> bool {
            id.as_str() == "pi"
        }
        fn ladder_pref_key(&self, id: &AgentId) -> Option<&'static str> {
            match id.as_str() {
                "claude-code" => Some("intelligence_ladder_claude_code"),
                "codex" => Some("intelligence_ladder_codex"),
                "pi" => Some("intelligence_ladder_pi"),
                "copilot" => Some("intelligence_ladder_copilot"),
                _ => None,
            }
        }
        fn default_model_pref_key(&self, id: &AgentId) -> Option<&'static str> {
            match id.as_str() {
                "claude-code" => Some("model_claude_code"),
                "codex" => Some("model_codex"),
                "pi" => Some("model_pi"),
                "copilot" => Some("model_copilot"),
                _ => None,
            }
        }
        fn default_effort_pref_key(&self, id: &AgentId) -> Option<&'static str> {
            match id.as_str() {
                "claude-code" => Some("reasoning_claude_code"),
                "codex" => Some("reasoning_codex"),
                "pi" => Some("reasoning_pi"),
                "copilot" => Some("reasoning_copilot"),
                _ => None,
            }
        }
        fn merged_pref_specs(&self) -> &[&'static PrefSpec] {
            all_pref_specs()
        }
        fn default_model_family(&self, _id: &AgentId) -> Option<&str> {
            None
        }
        fn review_unavailable_reason(&self, _id: &AgentId) -> Option<&str> {
            None
        }
        fn review_thread_title(&self, id: &AgentId) -> Option<String> {
            self.display_name(id).map(|n| format!("{n} review"))
        }
        async fn installed_coding_agent_ids(
            &self,
            _pool: &PgPool,
            _routes: &ModelRoutes,
        ) -> Vec<AgentId> {
            self.agent_ids()
        }
        async fn installed_and_usable(
            &self,
            id: &AgentId,
            _pool: &PgPool,
            _routes: &ModelRoutes,
        ) -> bool {
            self.has_agent(id)
        }
    }
}

fn cc_id() -> AgentId {
    AgentId::new("claude-code").unwrap()
}

fn codex_id() -> AgentId {
    AgentId::new("codex").unwrap()
}

fn pi_id() -> AgentId {
    AgentId::new("pi").unwrap()
}

fn copilot_id() -> AgentId {
    AgentId::new("copilot").unwrap()
}

fn cc_surface() -> LadderSurface {
    LadderSurface::CodingAgent(cc_id())
}

fn codex_surface() -> LadderSurface {
    LadderSurface::CodingAgent(codex_id())
}

fn pi_surface() -> LadderSurface {
    LadderSurface::CodingAgent(pi_id())
}

fn copilot_surface() -> LadderSurface {
    LadderSurface::CodingAgent(copilot_id())
}

fn all_surfaces() -> [LadderSurface; 5] {
    [
        LadderSurface::Chat,
        cc_surface(),
        codex_surface(),
        pi_surface(),
        copilot_surface(),
    ]
}

fn coding_surfaces() -> [LadderSurface; 2] {
    [cc_surface(), codex_surface()]
}

fn surface_options(
    surface: &LadderSurface,
) -> std::sync::Arc<[crate::llm::coding_agent_models::CcMenuOption]> {
    match surface {
        LadderSurface::Chat => std::sync::Arc::from([]),
        LadderSurface::CodingAgent(id) => test_coding_agent_registry().model_options(id),
    }
}

fn surface_efforts(surface: &LadderSurface) -> &'static [&'static str] {
    match surface {
        LadderSurface::Chat => CHAT_EFFORTS,
        LadderSurface::CodingAgent(id) => test_coding_agent_registry().effort_vocabulary(id),
    }
}

fn everything_offered(_: &str, _: &str) -> bool {
    true
}

fn effective_ladder(
    surface: LadderSurface,
    override_value: Option<&str>,
    offered: impl Fn(&str, &str) -> bool,
) -> Vec<IntelligenceRung> {
    super::effective_ladder(&surface, surface_efforts(&surface), override_value, offered)
}

fn copied_from_chat(
    target: LadderSurface,
    chat_on: &[IntelligenceRung],
    offered: impl Fn(&str, &str) -> bool,
) -> Vec<IntelligenceRung> {
    super::copied_from_chat(&target, &surface_options(&target), chat_on, offered)
}

fn climbs(surface: LadderSurface, on: &[IntelligenceRung]) -> bool {
    super::climbs(&surface, &surface_options(&surface), on)
}

fn sorted_by_intelligence(
    surface: LadderSurface,
    on: &[IntelligenceRung],
) -> Vec<IntelligenceRung> {
    super::sorted_by_intelligence(&surface, &surface_options(&surface), on)
}

fn estimate_for(
    surface: &LadderSurface,
    pair: &IntelligenceRung,
) -> Option<&'static EstimatedPair> {
    super::estimate_for(&surface_options(surface), pair)
}

fn fill_pick(
    agent_id: AgentId,
    model: Option<String>,
    effort: Option<String>,
    default: Option<&DefaultImplementer>,
    default_effort: impl Fn(&str) -> Option<String>,
) -> (Option<String>, Option<String>) {
    let registry = test_coding_agent_registry();
    super::fill_pick(&registry, &agent_id, model, effort, default, default_effort)
}

fn fallback_effort(
    agent_id: AgentId,
    served: &str,
    default: Option<&DefaultImplementer>,
    default_effort: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let registry = test_coding_agent_registry();
    super::fallback_effort(&registry, &agent_id, served, default, default_effort)
}

fn pairs_of(ladder: &[IntelligenceRung]) -> Vec<String> {
    ladder.iter().map(IntelligenceRung::to_string).collect()
}

fn opus_at(effort: &str) -> IntelligenceRung {
    IntelligenceRung::new("claude-opus-5-5", effort)
}

struct OfferAll {
    surface: LadderSurface,
}

impl OfferAll {
    fn for_surface(surface: &LadderSurface) -> Self {
        Self {
            surface: surface.clone(),
        }
    }
}

impl SurfaceOffer for OfferAll {
    fn offers(&self, _: &str, _: &str) -> bool {
        true
    }

    fn label(&self, model: &str) -> String {
        model.to_string()
    }

    fn is_free(&self, _: &str) -> bool {
        false
    }

    fn model_options(&self) -> std::sync::Arc<[crate::llm::coding_agent_models::CcMenuOption]> {
        surface_options(&self.surface)
    }

    fn effort_vocabulary(&self) -> &'static [&'static str] {
        surface_efforts(&self.surface)
    }
}

fn share_of(share: f64) -> LongPromptShare {
    LongPromptShare {
        effective: share,
        set: None,
        measured: None,
        line_tokens: LONG_PROMPT_TOKENS,
    }
}

pub(crate) fn served(
    surface: LadderSurface,
    override_value: Option<&str>,
    reference: &str,
    share: f64,
) -> IntelligenceLadder {
    let default = match &surface {
        LadderSurface::CodingAgent(id) if id.as_str() == "codex" => {
            IntelligenceRung::new("gpt-6.2-sol", reference)
        }
        _ => opus_at(reference),
    };
    let offer = OfferAll::for_surface(&surface);
    assemble(
        surface,
        &offer,
        override_value,
        Some(default.clone().into()),
        Some(default),
        Some(share_of(share)),
    )
}

fn served_intelligence_rung<'a>(
    ladder: &'a IntelligenceLadder,
    model: &str,
    effort: &str,
) -> &'a ServedIntelligenceRung {
    ladder
        .intelligence_rungs
        .iter()
        .find(|r| r.model == model && r.effort == effort)
        .unwrap_or_else(|| panic!("{model}={effort} is not served"))
}

fn cost_label(ladder: &IntelligenceLadder, model: &str, effort: &str) -> String {
    served_intelligence_rung(ladder, model, effort)
        .cost
        .as_ref()
        .map(|b| b.label.clone())
        .unwrap_or_default()
}

fn intelligence_label(ladder: &IntelligenceLadder, model: &str, effort: &str) -> String {
    served_intelligence_rung(ladder, model, effort)
        .intelligence
        .as_ref()
        .map(|b| b.label.clone())
        .unwrap_or_default()
}

#[test]
fn the_refresh_script_counts_bands_on_the_engine_grid() {
    let script = include_str!("../../../../.agents/skills/update-lucidos-models/estimate_rungs.py");
    for line in [
        format!("COST_STEPS_PER_DOUBLING = {COST_STEPS_PER_DOUBLING}\n"),
        format!("TIME_STEPS_PER_DOUBLING = {TIME_STEPS_PER_DOUBLING}\n"),
    ] {
        assert!(
            script.contains(&line),
            "estimate_rungs.py must say {line:?}"
        );
    }
}

#[test]
fn every_shipped_coding_pair_is_an_offered_menu_pair_under_a_dated_source() {
    let registry = test_coding_agent_registry();
    let estimates = rung_estimates();
    assert!(!estimates.source.is_empty());
    assert!(
        chrono::NaiveDate::parse_from_str(&estimates.estimated, "%Y-%m-%d").is_ok(),
        "estimate date {}",
        estimates.estimated
    );
    for surface in coding_surfaces() {
        let agent = surface.coding_agent_id().expect("a coding surface");
        assert!(!surface.shipped_pairs().is_empty());
        for p in surface.shipped_pairs() {
            assert!(
                prefs::CODING_AGENT_EFFORTS.contains(&p.effort.as_str()),
                "{}={} names no coding-agent effort",
                p.model,
                p.effort
            );
            assert!(
                is_offered(&registry, agent, &p.model, &p.effort),
                "{}={} is shipped but not offered by the {agent:?} menu",
                p.model,
                p.effort
            );
        }
    }
}

fn surfaces() -> [(String, &'static [SurfacePair]); 5] {
    all_surfaces().map(|surface| (surface.as_wire().to_string(), surface.shipped_pairs()))
}

fn surface_named(name: &str) -> LadderSurface {
    all_surfaces()
        .into_iter()
        .find(|s| s.as_wire() == name)
        .expect("a surface")
}

fn estimate_of(model: &str, effort: &str) -> Option<&'static EstimatedPair> {
    rung_estimates()
        .pairs
        .iter()
        .find(|e| e.model == model && e.effort == effort)
}

fn estimate_day() -> chrono::NaiveDate {
    chrono::NaiveDate::parse_from_str(&rung_estimates().estimated, "%Y-%m-%d")
        .expect("a dated estimate")
}

fn list_cost_on_estimate_day(pair: &EstimatedPair) -> f64 {
    let price = model_prices::price_table()
        .price_on(&pair.model, estimate_day())
        .unwrap_or_else(|| panic!("{} has no price card", pair.model));
    f64::from(pair.token_band) + steps_of(price.output)
}

fn estimated_gap_is_the_models_own(estimated: &EstimatedPair) -> bool {
    let gap = |e: &EstimatedPair| e.coding_band - e.general_band;
    let measured: Vec<i32> = rung_estimates()
        .pairs
        .iter()
        .filter(|e| e.model == estimated.model && !e.coding_estimated)
        .map(gap)
        .collect();
    match (measured.iter().min(), measured.iter().max()) {
        (Some(lowest), Some(highest)) => (lowest - 1..=highest + 1).contains(&gap(estimated)),
        _ => (-1..=0).contains(&gap(estimated)),
    }
}

#[test]
fn every_surface_pair_has_one_estimate() {
    let estimates = &rung_estimates().pairs;
    for (i, e) in estimates.iter().enumerate() {
        assert!(
            !estimates[..i]
                .iter()
                .any(|earlier| earlier.model == e.model && earlier.effort == e.effort),
            "{}={} is estimated twice",
            e.model,
            e.effort
        );
        assert!(
            !e.coding_estimated || estimated_gap_is_the_models_own(e),
            "{}={}: an estimated coding band keeps its model's measured gap",
            e.model,
            e.effort
        );
    }
    for (surface, pairs) in surfaces() {
        for (i, p) in pairs.iter().enumerate() {
            assert!(
                estimate_of(&p.model, &p.effort).is_some(),
                "{surface}: {}={} has no estimate",
                p.model,
                p.effort
            );
            assert!(
                !pairs[..i]
                    .iter()
                    .any(|earlier| earlier.model == p.model && earlier.effort == p.effort),
                "{surface}: {}={} is listed twice",
                p.model,
                p.effort
            );
        }
    }
}

#[test]
fn the_rung_estimates_ship_integer_bands_only() {
    const FIELDS: &[&str] = &[
        "_note",
        "source",
        "estimated",
        "pairs",
        "surfaces",
        "chat",
        "claude_code",
        "codex",
        "pi",
        "copilot",
        "model",
        "effort",
        "general_band",
        "coding_band",
        "coding_estimated",
        "token_band",
        "time_band",
        "on",
        "pinned",
        "dominators",
    ];
    fn bands_only(value: &serde_json::Value, path: &str) {
        match value {
            serde_json::Value::Number(n) => {
                assert!(n.is_i64(), "{path} is {n}, not an integer band");
            }
            serde_json::Value::Array(items) => {
                for (i, item) in items.iter().enumerate() {
                    bands_only(item, &format!("{path}[{i}]"));
                }
            }
            serde_json::Value::Object(fields) => {
                for (key, item) in fields {
                    assert!(FIELDS.contains(&key.as_str()), "{path} has a field {key}");
                    bands_only(item, &format!("{path}.{key}"));
                }
            }
            _ => {}
        }
    }
    let file: serde_json::Value = serde_json::from_str(RUNG_ESTIMATES_JSON).expect("valid JSON");
    bands_only(&file, "rung_estimates");
    for figure in [
        "intelligenceIndex",
        "indexScore",
        "costPerTask",
        "costUsd",
        "agentWallTimeSec",
        "outputTokens",
        "medianOutputSpeed",
    ] {
        assert!(
            !RUNG_ESTIMATES_JSON.contains(figure),
            "the rung estimates carry {figure}"
        );
    }
}

#[test]
fn chat_shipped_surface_matches_the_migrated_catalog_for_estimated_pairs() {
    use crate::llm::coding_agent_models::current_builtin;
    use std::collections::BTreeSet;

    let registry = crate::llm::model_registry_db::migrated_test_registry();
    let estimates = rung_estimates();
    let estimated: BTreeSet<_> = estimates
        .pairs
        .iter()
        .map(|p| (p.model.as_str(), p.effort.as_str()))
        .collect();
    let expected: BTreeSet<_> = {
        let rows = registry.read().unwrap();
        let mut pairs = BTreeSet::new();
        for (id, model) in rows.iter().filter(|(_, row)| current_builtin(row)) {
            for route in &model.routes {
                for &effort in crate::llm::supported_efforts(route.provider, &route.wire_id) {
                    if estimated.contains(&(id.as_str(), effort)) {
                        pairs.insert((id.clone(), effort.to_string()));
                    }
                }
            }
        }
        pairs
    };
    let shipped: BTreeSet<_> = LadderSurface::Chat
        .shipped_pairs()
        .iter()
        .map(|p| (p.model.clone(), p.effort.clone()))
        .collect();
    assert_eq!(
        shipped, expected,
        "chat surface drifted from migrated models"
    );
}

#[test]
fn builtin_successors_are_current_models() {
    let registry = crate::llm::model_registry_db::migrated_test_registry();
    let rows = registry.read().unwrap();
    for (id, model) in rows.iter().filter(|(_, row)| row.is_builtin) {
        if let Some(successor) = &model.successor {
            assert!(
                rows.get(successor)
                    .is_some_and(|row| row.is_builtin && row.successor.is_none()),
                "{id} points at missing or retired successor {successor}"
            );
        }
    }
}

#[test]
fn each_surface_runs_least_to_most_intelligent_on_its_profile() {
    for (surface, pairs) in surfaces() {
        let bands: Vec<(&SurfacePair, i32)> = pairs
            .iter()
            .filter_map(|p| {
                estimate_of(&p.model, &p.effort)
                    .map(|e| (p, surface_named(&surface).profile_band(e)))
            })
            .collect();
        assert!(
            bands.iter().all(|(_, band)| *band > 0),
            "{surface}: a pair has no intelligence band"
        );
        for pair in bands.windows(2) {
            assert!(
                pair[0].1 <= pair[1].1,
                "{surface}: {}={} is less intelligent than the pair before it",
                pair[1].0.model,
                pair[1].0.effort
            );
        }
    }
}

#[test]
fn each_coding_agent_effort_menu_matches_its_vocabulary() {
    let registry = test_coding_agent_registry();
    for agent in registry.agent_ids() {
        let options = registry.effort_options(&agent);
        let menu: Vec<&str> = options.iter().map(|o| o.value.as_str()).collect();
        assert_eq!(menu, registry.effort_vocabulary(&agent), "{agent:?}");
        assert_eq!(
            menu.contains(&"persistent"),
            agent == codex_id(),
            "{agent:?}"
        );
    }
}

#[tokio::test]
async fn each_surface_s_pairs_that_are_on_form_a_frontier_apart_from_its_shipped_default() {
    let (pool, db_name) = crate::test_support::setup_test_db().await;
    let routes = seeded_routes(&pool).await;
    let registry = test_coding_agent_registry();
    for (surface, pairs) in surfaces() {
        let default = load_with_registry(&pool, &registry, &routes, surface_named(&surface))
            .await
            .default_intelligence_rung
            .expect("every surface ships a default rung");
        let is_default = |p: &SurfacePair| p.model == default.model && p.effort == default.effort;
        let cost =
            |p: &SurfacePair| estimate_of(&p.model, &p.effort).map(list_cost_on_estimate_day);
        let on: Vec<&SurfacePair> = pairs.iter().filter(|p| p.on).collect();
        let measured_on_profile = |p: &&SurfacePair| {
            surface == "chat"
                || estimate_of(&p.model, &p.effort).is_some_and(|e| !e.coding_estimated)
        };
        let ranked_on: Vec<&SurfacePair> = on
            .iter()
            .copied()
            .filter(measured_on_profile)
            .filter(|p| !is_default(p))
            .collect();
        for pair in ranked_on.windows(2) {
            assert!(
                cost(pair[0]) <= cost(pair[1]),
                "{surface}: {}={} costs more than the smarter {}={}",
                pair[0].model,
                pair[0].effort,
                pair[1].model,
                pair[1].effort
            );
        }
        for off in pairs.iter().filter(|p| !p.on) {
            assert!(
                on.iter().any(|p| cost(p) <= cost(off)),
                "{surface}: no pair that is on costs at most {}={}",
                off.model,
                off.effort
            );
        }
    }
    crate::test_support::teardown_test_db(&db_name).await;
}

#[test]
fn gemini_coding_bands_distinguish_measured_and_estimated_efforts() {
    for model in ["gemini-4-neon", "gemini-4-hydrogen"] {
        for effort in ["low", "medium", "high", "xhigh"] {
            let pair = estimate_of(model, effort).expect("Gemini effort has estimates");
            assert_eq!(pair.coding_estimated, matches!(effort, "low" | "medium"));
        }
    }
}

#[test]
fn the_claude_code_ladder_follows_the_shipped_frontier() {
    let ladder = effective_ladder(cc_surface(), None, everything_offered);
    assert_eq!(
        pairs_of(&ladder),
        [
            "claude-haiku-5-5=low",
            "claude-haiku-5-5=medium",
            "claude-sonnet-5-6=low",
            "claude-sonnet-5-6=medium",
            "claude-opus-5-6=low",
            "claude-opus-5-6=medium",
            "claude-opus-5-6=high",
            "claude-opus-5-6=xhigh",
            "claude-opus-5-6=max",
        ]
    );
}

#[test]
fn the_codex_ladder_climbs_luna_then_sol_to_astra_max() {
    let ladder = effective_ladder(codex_surface(), None, everything_offered);
    assert_eq!(
        pairs_of(&ladder),
        [
            "gpt-6-luna=low",
            "gpt-6-luna=medium",
            "gpt-6-luna=high",
            "gpt-6-luna=xhigh",
            "gpt-6.2-sol=low",
            "gpt-6.2-sol=medium",
            "gpt-6.2-sol=high",
            "gpt-6.2-sol=xhigh",
            "gpt-6.3-astra=high",
            "gpt-6.3-astra=max",
        ]
    );
}

#[test]
fn removing_an_offer_restores_previously_dominated_pairs() {
    let predecessors =
        |model: &str, _: &str| model != "claude-haiku-5-5" && !model.ends_with("-5-6");
    let ladder = effective_ladder(cc_surface(), None, predecessors);
    assert_eq!(
        pairs_of(&ladder)[..2],
        ["claude-sonnet-5-5=low", "claude-sonnet-5-5=medium"],
        "Sonnet 5.5 low and medium return without Haiku or the 5.6 models"
    );
}

#[test]
fn an_override_keeps_its_order_and_drops_what_is_not_offered() {
    let stored = "gpt-6.2-sol=high, gpt-6.1-sol=high, gpt-9=low, gpt-6-luna=high, gpt-6-luna=max";
    let registry = test_coding_agent_registry();
    let codex = codex_id();
    let ladder = effective_ladder(codex_surface(), Some(stored), |model, effort| {
        is_offered(&registry, &codex, model, effort)
    });
    assert_eq!(
        pairs_of(&ladder),
        ["gpt-6.2-sol=high", "gpt-6-luna=high"],
        "drop a retired model, an unknown model and an unoffered effort"
    );
}

#[test]
fn a_copy_from_chat_keeps_offered_pairs_in_coding_order() {
    let chat_on = vec![
        opus_at("max"),
        IntelligenceRung::new("gemini-3.8-flash", "high"),
        IntelligenceRung::new("my-model", "high"),
        IntelligenceRung::new("claude-haiku-5-5", "high"),
        opus_at("max"),
    ];
    let no_gemini = |model: &str, _: &str| !model.starts_with("gemini");
    let copied = copied_from_chat(cc_surface(), &chat_on, no_gemini);
    assert_eq!(
        pairs_of(&copied),
        [
            "claude-haiku-5-5=high",
            "claude-opus-5-5=max",
            "my-model=high"
        ]
    );
}

#[test]
fn the_shipped_chat_ladder_copies_onto_each_coding_agent() {
    let registry = test_coding_agent_registry();
    let chat_on = effective_ladder(LadderSurface::Chat, None, everything_offered);
    for surface in coding_surfaces() {
        let agent = surface.coding_agent_id().expect("a coding surface");
        let copied = copied_from_chat(surface.clone(), &chat_on, |m, e| {
            is_offered(&registry, agent, m, e)
        });
        assert!(!copied.is_empty(), "{surface:?}");
        assert!(copied
            .iter()
            .all(|p| is_offered(&registry, agent, &p.model, &p.effort)));
        let bands: Vec<i32> = copied
            .iter()
            .map(|p| surface.profile_band(estimate_for(&surface, p).expect("an estimate")))
            .collect();
        assert!(bands.is_sorted(), "{surface:?}: {bands:?}");
    }
}

fn haiku_at(effort: &str) -> IntelligenceRung {
    IntelligenceRung::new("claude-haiku-5-5", effort)
}

#[test]
fn a_ladder_climbs_when_no_estimated_intelligence_rung_sits_below_the_one_before() {
    let climbs_on = |on: &[IntelligenceRung]| climbs(cc_surface(), on);
    assert!(climbs_on(&[]));
    assert!(climbs_on(&[
        haiku_at("low"),
        haiku_at("medium"),
        haiku_at("high")
    ]));
    assert!(!climbs_on(&[haiku_at("high"), haiku_at("medium")]));
    assert!(
        !climbs_on(&[
            IntelligenceRung::new("claude-sonnet-5-5", "medium"),
            haiku_at("high")
        ]),
        "the coding profile ranks Sonnet medium above Haiku high"
    );
}

#[test]
fn equal_bands_and_unestimated_intelligence_rungs_never_break_the_climb() {
    let sonnet_medium = IntelligenceRung::new("claude-sonnet-5-5", "medium");
    let unestimated = IntelligenceRung::new("my-model", "high");
    for tied in [
        [haiku_at("max"), sonnet_medium.clone()],
        [sonnet_medium.clone(), haiku_at("max")],
    ] {
        assert!(climbs(cc_surface(), &tied), "{tied:?}");
    }
    for on in [
        [haiku_at("medium"), unestimated.clone(), haiku_at("high")],
        [unestimated.clone(), haiku_at("medium"), haiku_at("high")],
    ] {
        assert!(climbs(cc_surface(), &on), "{on:?}");
    }
}

#[test]
fn the_shipped_ladders_climb_on_their_own_profile() {
    for surface in all_surfaces() {
        let on = effective_ladder(surface.clone(), None, everything_offered);
        assert!(climbs(surface.clone(), &on), "{surface:?}");
    }
}

#[test]
fn sorting_by_intelligence_is_stable_and_keeps_the_same_intelligence_rungs() {
    let sonnet_medium = IntelligenceRung::new("claude-sonnet-5-5", "medium");
    let unestimated = IntelligenceRung::new("my-model", "high");
    let on = vec![
        unestimated.clone(),
        sonnet_medium.clone(),
        haiku_at("max"),
        haiku_at("xhigh"),
        haiku_at("low"),
    ];
    let sorted = sorted_by_intelligence(cc_surface(), &on);
    assert_eq!(
        pairs_of(&sorted),
        [
            "claude-haiku-5-5=low",
            "claude-haiku-5-5=xhigh",
            "claude-sonnet-5-5=medium",
            "claude-haiku-5-5=max",
            "my-model=high"
        ],
        "tied rungs keep the owner's order and an unestimated rung comes last"
    );
    assert!(climbs(cc_surface(), &sorted));
    let mut before = pairs_of(&on);
    let mut after = pairs_of(&sorted);
    before.sort();
    after.sort();
    assert_eq!(before, after);
}

#[test]
fn the_served_ladder_says_whether_its_intelligence_rungs_climb() {
    assert!(served(cc_surface(), None, "medium", 0.0).climbs);
    let descending_order = "claude-sonnet-5-5=medium, claude-haiku-5-5=high";
    let ladder = served(cc_surface(), Some(descending_order), "medium", 0.0);
    assert!(ladder.customised);
    assert!(
        !ladder.climbs,
        "the coding profile ranks Sonnet medium above Haiku high"
    );
}

#[test]
fn the_served_intelligence_rungs_show_every_shipped_pair_with_the_off_ones_marked() {
    let ladder = served(cc_surface(), None, "medium", 0.0);
    assert_eq!(
        ladder.intelligence_rungs.len(),
        cc_surface().shipped_pairs().len()
    );
    assert_eq!(ladder.pairs(), ladder.shipped_intelligence_rungs);
    assert!(!served_intelligence_rung(&ladder, "claude-sonnet-5-5", "xhigh").on);
    assert!(served_intelligence_rung(&ladder, "claude-sonnet-5-6", "low").on);
    assert!(!ladder.customised);
}

#[test]
fn the_prompt_bar_lists_only_the_on_intelligence_rungs_without_a_context_twin() {
    for surface in coding_surfaces() {
        let ladder = served(surface.clone(), None, "medium", 0.0);
        let listed = ladder.on_intelligence_rungs();
        assert_eq!(
            listed
                .iter()
                .map(|r| IntelligenceRung::new(&r.model, &r.effort))
                .collect::<Vec<_>>(),
            ladder.pairs(),
            "{surface:?}: the list is the effective ladder's on rungs, in order"
        );
        assert!(
            listed.iter().all(|r| !r.model.ends_with(CONTEXT_VARIANT)),
            "{surface:?}: no 1M twin is listed"
        );
        assert!(listed.iter().all(|r| !r.label.is_empty()));
    }
}

#[test]
fn the_prompt_bar_intelligence_rungs_carry_the_bands_the_ladder_route_serves() {
    for surface in coding_surfaces() {
        let ladder = served(surface.clone(), None, "medium", 0.0);
        let on: Vec<_> = ladder.intelligence_rungs.iter().filter(|r| r.on).collect();
        for (listed, served) in ladder.on_intelligence_rungs().iter().zip(on) {
            assert_eq!(listed.intelligence, served.intelligence, "{surface:?}");
            assert_eq!(listed.cost, served.cost, "{surface:?}");
            assert_eq!(listed.time, served.time, "{surface:?}");
        }
    }
}

#[test]
fn the_prompt_bar_lists_the_override_and_the_default_intelligence_rung() {
    let ladder = served(
        cc_surface(),
        Some("claude-sonnet-5-5=low,claude-opus-5-5=high"),
        "medium",
        0.0,
    );
    assert_eq!(
        ladder
            .on_intelligence_rungs()
            .iter()
            .map(|r| format!("{}={}", r.model, r.effort))
            .collect::<Vec<_>>(),
        [
            "claude-sonnet-5-5=low",
            "claude-opus-5-5=medium",
            "claude-opus-5-5=high",
        ]
    );
}

#[test]
fn under_an_override_an_off_pair_follows_the_shipped_pair_before_it() {
    let ladder = served(
        cc_surface(),
        Some("claude-opus-5-6=max, claude-haiku-5-5=low, claude-opus-5-5=medium"),
        "medium",
        0.0,
    );
    let order: Vec<String> = ladder
        .intelligence_rungs
        .iter()
        .map(|r| format!("{}={}{}", r.model, r.effort, if r.on { "" } else { " off" }))
        .collect();
    assert_eq!(
        order[..4],
        [
            "claude-opus-5-6=max",
            "claude-haiku-5-5=low",
            "claude-haiku-5-5=medium off",
            "claude-haiku-5-5=high off",
        ]
    );
    assert_eq!(order.len(), cc_surface().shipped_pairs().len(), "{order:?}");
    assert!(ladder.customised);
}

#[test]
fn a_one_million_twin_is_the_same_intelligence_rung_as_its_base_model() {
    let ladder = served(cc_surface(), None, "medium", 0.0);
    let base = ladder.position_of(&opus_at("medium"));
    assert!(base.is_some());
    assert_eq!(
        ladder.position_of(&IntelligenceRung::new("claude-opus-5-5[1m]", "medium")),
        base
    );
    assert!(ladder
        .check_pick(&IntelligenceRung::new("claude-sonnet-5-6[1m]", "low"))
        .is_ok());
}

#[test]
fn an_off_intelligence_rung_is_served_but_refused_naming_every_one_that_is_on() {
    let ladder = served(cc_surface(), None, "medium", 0.0);
    let off = IntelligenceRung::new("claude-sonnet-5-5", "max");
    assert!(ladder.position_of(&off).is_some());
    let err = ladder.check_pick(&off).unwrap_err();
    assert!(err.contains("claude-sonnet-5-5=max is not a rung"), "{err}");
    assert!(!err.contains("claude-fable-5-2=max"), "{err}");
    assert!(err.contains("claude-opus-5-6=high"), "{err}");
    assert!(!err.contains("claude-sonnet-5-5=xhigh"), "{err}");
    assert!(err.contains("lucidos intelligence-ladder"), "{err}");
}

#[test]
fn an_agent_pick_of_a_refused_model_names_the_swap() {
    let ladder = served(
        cc_surface(),
        Some("claude-fable-5-2=high, claude-opus-5-5=medium"),
        "medium",
        0.0,
    );
    let fable = IntelligenceRung::new("claude-fable-5-2", "high");
    let cc = cc_id();
    let fable_refused =
        |agent: &AgentId, model: &str| agent == &cc && model.starts_with("claude-fable-5-2");
    assert_eq!(ladder.check_pick(&fable), Ok(()), "still on the ladder");
    let err = ladder
        .check_runnable_pick(&fable, fable_refused)
        .unwrap_err();
    assert!(err.contains("swapped claude-fable-5-2"), "{err}");
    assert!(!err.contains("claude-fable-5-2=high"), "{err}");
    assert!(err.contains(&opus_at("medium").to_string()), "{err}");
    assert_eq!(
        ladder.check_runnable_pick(&opus_at("medium"), fable_refused),
        Ok(())
    );
    let off = IntelligenceRung::new("claude-sonnet-5-5", "max");
    assert!(ladder
        .check_runnable_pick(&off, fable_refused)
        .unwrap_err()
        .contains("is not a rung"));
}

#[test]
fn swap_suggestions_are_the_nearest_intelligence_rungs_on_another_model() {
    let registry = test_coding_agent_registry();
    let cc = cc_id();
    let ladder = served(cc_surface(), None, "medium", 0.0);
    let on = ladder.pairs();
    let on_index = |pair: &IntelligenceRung| on.iter().position(|p| p == pair).unwrap();
    let check = |refused: &IntelligenceRung| {
        let suggestions = ladder.swap_suggestions(refused, |_| false);
        assert!(
            !suggestions.is_empty() && suggestions.len() <= 4,
            "{suggestions:?}"
        );
        let at = ladder.position_of(refused).unwrap();
        let mut last = 0;
        for pair in &suggestions {
            assert!(on.contains(pair), "{pair} is not on the ladder");
            assert!(!runs_same_model(
                &registry,
                &cc,
                &pair.model,
                &refused.model
            ));
            let distance = ladder.position_of(pair).unwrap().abs_diff(at);
            assert!(distance >= last, "{suggestions:?} is not nearest first");
            last = distance;
        }
        suggestions
    };
    let top = on.last().unwrap().clone();
    let from_top = check(&top);
    let top_others: Vec<_> = on
        .iter()
        .rev()
        .filter(|p| !runs_same_model(&registry, &cc, &p.model, &top.model))
        .take(4)
        .cloned()
        .collect();
    assert_eq!(from_top, top_others);
    let middle = opus_at("medium");
    let around_middle = check(&middle);
    let middle_at = on_index(&middle);
    assert!(
        around_middle.iter().any(|p| on_index(p) > middle_at),
        "{around_middle:?}"
    );
    assert!(
        around_middle.iter().any(|p| on_index(p) < middle_at),
        "{around_middle:?}"
    );
    let off_ladder = IntelligenceRung::new("claude-opus-5-5", "no-such-effort");
    let lowest_opus = ladder
        .intelligence_rungs
        .iter()
        .find(|r| runs_same_model(&registry, &cc, &r.model, "claude-opus-5-5"))
        .map(|r| IntelligenceRung::new(&r.model, &r.effort))
        .unwrap();
    assert_eq!(
        ladder.swap_suggestions(&off_ladder, |_| false),
        ladder.swap_suggestions(&lowest_opus, |_| false)
    );
    let also = &around_middle[0].model;
    let without = ladder.swap_suggestions(&middle, |m| m == also);
    assert!(without.iter().all(|p| &p.model != also), "{without:?}");
}

#[test]
fn the_switch_suggestion_prefers_the_failing_models_own_provider() {
    use crate::llm::model_registry::ProviderKind;
    let ladder = served(cc_surface(), None, "medium", 0.0);
    let failing = opus_at("medium");
    let nearest = ladder.swap_suggestions(&failing, |_| false);
    let far = nearest.last().unwrap().model.clone();
    let on_failing_provider = |model: &str| {
        Some(if model == failing.model || model == far {
            ProviderKind::Anthropic
        } else {
            ProviderKind::OpenRouter
        })
    };
    let pick = ladder
        .switch_suggestion(&failing, on_failing_provider)
        .unwrap();
    assert_eq!(pick.model, far, "the failing model's provider wins");
    assert_eq!(pick.provider, ProviderKind::Anthropic);

    let failing_unrouted = |model: &str| (model != failing.model).then_some(ProviderKind::Vertex);
    let pick = ladder
        .switch_suggestion(&failing, failing_unrouted)
        .unwrap();
    assert_eq!(pick.model, nearest[0].model, "else the nearest served rung");
    assert_eq!(pick.reasoning_effort.as_deref(), Some(&*nearest[0].effort));
    assert_ne!(pick.model, failing.model);

    assert_eq!(
        ladder.switch_suggestion(&failing, |model| (model == failing.model)
            .then_some(ProviderKind::Anthropic)),
        None,
        "no suggestion when nothing else is served"
    );
}

#[test]
fn switches_keep_hidden_pairs_and_do_not_require_an_unavailable_default() {
    let mut ladder = served(
        cc_surface(),
        Some("claude-sonnet-5-5=low,claude-opus-5-5=high"),
        "medium",
        0.0,
    );
    let at = ladder.position_of(&opus_at("medium")).unwrap();
    ladder.intelligence_rungs[at].on = false;
    let low = IntelligenceRung::new("claude-sonnet-5-5", "low");
    let hidden = IntelligenceRung::new("unlisted", "max");
    let mut saved = vec![hidden.clone(), low.clone(), opus_at("high")];
    let kept = ladder
        .validate_switch(std::slice::from_ref(&low), None)
        .unwrap();
    assert_eq!(kept, vec![low.clone()]);
    assert!(ladder.validate_switch(&[], None).is_err());
    ladder
        .update_saved_switch(&mut saved, &opus_at("high"), false)
        .unwrap();
    assert_eq!(saved, vec![hidden.clone(), low.clone()]);
    ladder
        .update_saved_switch(&mut saved, &opus_at("high"), true)
        .unwrap();
    assert_eq!(saved, vec![hidden, low, opus_at("high")]);
}

#[test]
fn setting_the_intelligence_rungs_keeps_the_asked_order_and_refuses_a_bad_list() {
    let ladder = served(cc_surface(), None, "medium", 0.0);
    let haiku = IntelligenceRung::new("claude-haiku-5-5", "low");
    let fable = IntelligenceRung::new("claude-fable-5-2", "high");
    let asked = [fable.clone(), opus_at("medium"), haiku.clone()];
    assert_eq!(
        ladder.intelligence_rungs_set_to(&asked, None),
        Ok(asked.to_vec())
    );

    let refusal =
        |asked: &[IntelligenceRung]| ladder.intelligence_rungs_set_to(asked, None).unwrap_err();
    assert!(refusal(&[]).contains("at least one"));
    assert!(refusal(&[opus_at("medium"), opus_at("medium")]).contains("twice"));
    assert!(refusal(std::slice::from_ref(&haiku)).contains("default rung"));
    let unknown = IntelligenceRung::new("no-such-model", "low");
    assert!(refusal(&[opus_at("medium"), unknown]).contains("not offered"));
}

#[test]
fn removing_a_model_turns_off_its_intelligence_rungs_but_never_the_default_or_the_last() {
    let ladder = served(cc_surface(), None, "medium", 0.0);
    let default = "claude-opus-5-5";
    let left = ladder
        .intelligence_rungs_without("claude-sonnet-5-6", Some(default))
        .unwrap();
    assert!(!left.is_empty());
    assert!(left
        .iter()
        .all(|p| !p.model.starts_with("claude-sonnet-5-6")));
    assert_eq!(left, ladder.on_without_model("claude-sonnet-5-6"));

    let refusal = |model: &str| {
        ladder
            .intelligence_rungs_without(model, Some(default))
            .unwrap_err()
    };
    assert!(refusal(default).contains("default rung"));
    assert!(refusal("no-such-model").contains("No rung that is on"));
    let only_opus = served(cc_surface(), Some("claude-opus-5-5=medium"), "medium", 0.0);
    let last = only_opus
        .intelligence_rungs_without(default, Some("claude-haiku-5-5"))
        .unwrap_err();
    assert!(last.contains("only model"), "{last}");
}

#[test]
fn with_no_default_intelligence_rung_the_default_model_still_stays_on() {
    let mut ladder = served(cc_surface(), None, "medium", 0.0);
    ladder.default_intelligence_rung = None;
    let default = "claude-opus-5-5";
    let fable = IntelligenceRung::new("claude-fable-5-2", "high");

    let set = ladder
        .intelligence_rungs_set_to(std::slice::from_ref(&fable), Some(default))
        .unwrap_err();
    assert!(set.contains("default model"), "{set}");
    assert!(ladder
        .intelligence_rungs_set_to(&[fable.clone(), opus_at("high")], Some(default))
        .is_ok());
    let removed = ladder
        .intelligence_rungs_without(default, Some(default))
        .unwrap_err();
    assert!(removed.contains("default rung"), "{removed}");

    assert!(ladder
        .intelligence_rungs_set_to(std::slice::from_ref(&fable), None)
        .is_ok());
    assert!(ladder.intelligence_rungs_without(default, None).is_ok());
}

#[test]
fn an_on_position_counts_only_the_intelligence_rungs_that_are_on() {
    let ladder = served(cc_surface(), None, "medium", 0.0);
    let pairs = ladder.pairs();
    for (at, pair) in pairs.iter().enumerate() {
        assert_eq!(ladder.on_position_of(pair), Some(at), "{pair}");
    }
    assert_eq!(
        ladder.on_position_of(&IntelligenceRung::new("claude-sonnet-5-5", "max")),
        None
    );
}

#[test]
fn a_time_band_reads_as_a_rounded_multiple() {
    let labels: Vec<String> = [-17, -4, -3, -2, -1, 0, 1, 4, 6, 7]
        .into_iter()
        .map(|steps| Band::from_time_steps(steps).label)
        .collect();
    assert_eq!(
        labels,
        ["0.02×", "0.4×", "0.5×", "0.6×", "0.8×", "1.0×", "1.3×", "2.5×", "4.0×", "5.0×"]
    );
    assert_eq!(Band::from_time_steps(3).multiple, 2.0);
}

#[test]
fn a_cost_band_reads_on_the_finer_grid() {
    let labels: Vec<String> = [-6, -2, -1, 0, 1, 2, 3, 6]
        .into_iter()
        .map(|steps| Band::from_cost_steps(steps).label)
        .collect();
    assert_eq!(
        labels,
        ["0.5×", "0.8×", "0.9×", "1.0×", "1.1×", "1.3×", "1.4×", "2.0×"]
    );
    assert_eq!(Band::from_cost_steps(6).multiple, 2.0);
}

#[test]
fn an_explicit_historical_pair_without_evidence_has_no_cost_band() {
    let chat = served(
        LadderSurface::Chat,
        Some("gpt-6-astra=medium"),
        "medium",
        0.0,
    );
    let historical = served_intelligence_rung(&chat, "gpt-6-astra", "medium");
    assert!(historical.on && !historical.estimated && historical.cost.is_none());
}

#[test]
fn an_intelligence_band_reads_in_hundredths() {
    let labels: Vec<String> = [(15, 25), (24, 25), (25, 25), (26, 25), (29, 25), (3, 100)]
        .into_iter()
        .map(|(band, reference)| Band::from_intelligence(band, reference).unwrap().label)
        .collect();
    assert_eq!(labels, ["0.6×", "0.96×", "1.0×", "1.04×", "1.16×", "0.03×"]);
    assert_eq!(Band::from_intelligence(5, 0), None);
    assert_eq!(Band::from_intelligence(0, 10), None);
}

#[test]
fn the_bands_follow_the_reference_intelligence_rung() {
    let at_medium = served(cc_surface(), None, "medium", 0.0);
    assert_eq!(cost_label(&at_medium, "claude-opus-5-5", "medium"), "1.0×");
    assert_eq!(cost_label(&at_medium, "claude-opus-5-5", "max"), "4.0×");
    assert_eq!(cost_label(&at_medium, "claude-haiku-5-5", "low"), "0.06×");
    assert_eq!(
        intelligence_label(&at_medium, "claude-opus-5-5", "medium"),
        "1.0×"
    );
    assert_eq!(
        intelligence_label(&at_medium, "claude-opus-5-5", "max"),
        "1.25×"
    );
    assert_eq!(
        intelligence_label(&at_medium, "claude-haiku-5-5", "low"),
        "0.29×"
    );
    let at_high = served(cc_surface(), None, "high", 0.0);
    assert_eq!(cost_label(&at_high, "claude-opus-5-5", "high"), "1.0×");
    assert_eq!(cost_label(&at_high, "claude-opus-5-5", "medium"), "0.7×");
    assert_eq!(
        intelligence_label(&at_high, "claude-opus-5-5", "high"),
        "1.0×"
    );
    assert_eq!(
        intelligence_label(&at_high, "claude-opus-5-5", "medium"),
        "0.92×"
    );
    assert!(served_intelligence_rung(&at_high, "claude-opus-5-5", "high").is_default);
    assert_eq!(at_high.reference, Some(opus_at("high")));
}

#[test]
fn a_models_higher_efforts_read_as_more_intelligent() {
    let ladder = served(LadderSurface::Chat, None, "medium", 0.0);
    for (model, efforts) in [
        ("gpt-6.2-sol", ["low", "medium", "high"]),
        ("claude-opus-5-5", ["high", "xhigh", "max"]),
    ] {
        assert_efforts_rise(&ladder, model, &efforts);
    }
}

#[test]
fn covered_coding_scores_keep_their_profile_after_smoothing() {
    let max = estimate_of("claude-haiku-5-5", "max").expect("Haiku max is estimated");
    assert!(!max.coding_estimated, "the index measured Haiku at max");
    assert!(
        max.coding_band < max.general_band,
        "coding stays distinct from general after smoothing: {max:?}"
    );
}

#[test]
fn the_coding_ladder_keeps_a_models_unmeasured_efforts_rising() {
    let ladder = served(cc_surface(), None, "medium", 0.0);
    assert_efforts_rise(
        &ladder,
        "claude-opus-5-5",
        &["low", "medium", "high", "xhigh"],
    );
    for effort in ["low", "medium", "high", "xhigh", "max"] {
        let opus = estimate_of("claude-opus-5-5", effort).expect("Opus has estimates");
        assert_eq!(opus.coding_estimated, !matches!(effort, "medium" | "max"));
    }
    assert_efforts_rise(&ladder, "claude-opus-5-5", &["xhigh", "max"]);
    let codex = served(codex_surface(), None, "medium", 0.0);
    assert_efforts_rise(&codex, "gpt-6-luna", &["low", "medium", "high", "xhigh"]);
    assert_efforts_rise(&codex, "gpt-6.3-astra", &["low", "medium", "high", "max"]);
    assert_eq!(
        intelligence_label(&codex, "gpt-6.3-astra", "high"),
        intelligence_label(&codex, "gpt-6.3-astra", "xhigh")
    );
}

fn assert_efforts_rise(ladder: &IntelligenceLadder, model: &str, efforts: &[&str]) {
    let bands: Vec<&Band> = efforts
        .iter()
        .map(|effort| {
            served_intelligence_rung(ladder, model, effort)
                .intelligence
                .as_ref()
                .unwrap()
        })
        .collect();
    assert!(
        bands
            .windows(2)
            .all(|w| w[0].multiple < w[1].multiple && w[0].label != w[1].label),
        "{model}: {bands:?}"
    );
}

#[test]
fn codex_compares_against_its_own_default() {
    let ladder = served(codex_surface(), None, "medium", 0.0);
    assert_eq!(
        ladder.reference,
        Some(IntelligenceRung::new("gpt-6.2-sol", "medium"))
    );
    assert_eq!(cost_label(&ladder, "gpt-6.2-sol", "medium"), "1.0×");
    assert!(served_intelligence_rung(&ladder, "gpt-6.2-sol", "medium").is_default);
}

#[test]
fn a_pair_with_no_estimate_has_no_band() {
    let ladder = served(codex_surface(), Some("gpt-5.4=low"), "medium", 0.0);
    let only = served_intelligence_rung(&ladder, "gpt-5.4", "low");
    assert!(only.on);
    assert_eq!(only.intelligence, None);
    assert_eq!(only.cost, None);
    assert_eq!(only.time, None);
}

#[test]
fn the_long_prompt_share_prices_in_only_a_model_with_a_long_tier() {
    let base = served(cc_surface(), None, "medium", 0.0);
    let long = served(cc_surface(), None, "medium", 0.8);
    assert_eq!(cost_label(&long, "claude-haiku-5-5", "low"), "0.25×");
    assert_eq!(cost_label(&long, "claude-haiku-5-5", "max"), "3.2×");
    assert_eq!(cost_label(&long, "claude-sonnet-5-5", "high"), "0.7×");
    assert_eq!(
        served_intelligence_rung(&long, "claude-haiku-5-5", "low").time,
        served_intelligence_rung(&base, "claude-haiku-5-5", "low").time,
        "price moves cost, never time"
    );
}

#[tokio::test]
async fn the_measured_share_counts_claude_code_calls_past_the_line() {
    let (pool, db_name) = crate::test_support::setup_test_db().await;
    assert_eq!(measure_long_prompt_share(&pool).await, None);
    for (producer, tokens) in [
        ("claude_code", 150_000),
        ("claude_code", 40_000),
        ("claude_code", 120_000),
        ("claude_code", 90_000),
        ("main_llm", 300_000),
    ] {
        sqlx::query(
            "INSERT INTO events (id, aggregate, event_type, payload) VALUES \
             (gen_random_uuid(), 'thread', 'ContextCaptured', \
              jsonb_build_object('producer', $1::text, 'usage', jsonb_build_object('input_tokens', $2::bigint)))",
        )
        .bind(producer)
        .bind(tokens)
        .execute(&pool)
        .await
        .expect("seed a capture");
    }
    assert_eq!(measure_long_prompt_share(&pool).await, Some(0.5));
    crate::test_support::teardown_test_db(&db_name).await;
}

fn opus_medium() -> DefaultImplementer {
    DefaultImplementer {
        model: "claude-opus-5-5".into(),
        effort: Some("medium".into()),
    }
}

#[test]
fn no_pick_takes_the_default_implementer() {
    assert_eq!(
        fill_pick(cc_id(), None, None, Some(&opus_medium()), |_| None),
        (Some("claude-opus-5-5".into()), Some("medium".into()))
    );
}

#[test]
fn an_effort_only_pick_keeps_the_default_model() {
    assert_eq!(
        fill_pick(
            cc_id(),
            None,
            Some("high".into()),
            Some(&opus_medium()),
            |_| None
        ),
        (Some("claude-opus-5-5".into()), Some("high".into()))
    );
}

#[test]
fn a_model_only_pick_runs_at_the_models_default_effort() {
    let registry = |model: &str| (model == "claude-sonnet-5-5").then(|| "high".to_string());
    assert_eq!(
        fill_pick(
            cc_id(),
            Some("claude-sonnet-5-5".into()),
            None,
            Some(&opus_medium()),
            registry
        ),
        (Some("claude-sonnet-5-5".into()), Some("high".into()))
    );
}

#[test]
fn a_registry_tier_claude_code_does_not_take_is_not_pinned() {
    assert_eq!(
        fill_pick(
            cc_id(),
            Some("claude-opus-4-8@default".into()),
            None,
            None,
            |_| Some("none".to_string())
        ),
        (Some("claude-opus-4-8@default".into()), None)
    );
}

#[test]
fn a_swap_to_the_default_model_runs_at_the_default_effort() {
    assert_eq!(
        fallback_effort(cc_id(), "claude-opus-5-5", Some(&opus_medium()), |_| {
            Some("high".to_string())
        }),
        Some("medium".into())
    );
}

#[test]
fn a_swap_to_another_model_runs_at_that_models_default_effort() {
    let registry = |model: &str| (model == "claude-sonnet-5-5").then(|| "high".to_string());
    assert_eq!(
        fallback_effort(cc_id(), "claude-sonnet-5-5", Some(&opus_medium()), registry),
        Some("high".into())
    );
}

#[test]
fn a_swap_with_no_default_implementer_runs_at_the_models_default_effort() {
    assert_eq!(
        fallback_effort(cc_id(), "claude-opus-5-5", None, |_| {
            Some("medium".to_string())
        }),
        Some("medium".into())
    );
}

fn sol_medium() -> DefaultImplementer {
    DefaultImplementer {
        model: "gpt-6.1-sol".into(),
        effort: Some("medium".into()),
    }
}

#[test]
fn a_codex_spawn_with_no_pick_takes_the_codex_default_implementer() {
    assert_eq!(
        fill_pick(codex_id(), None, None, Some(&sol_medium()), |_| None),
        (Some("gpt-6.1-sol".into()), Some("medium".into()))
    );
}

#[test]
fn a_codex_model_only_pick_runs_at_the_models_codex_default_effort() {
    let agent_registry = test_coding_agent_registry();
    let registry = model_registry::empty();
    let codex = codex_id();
    let filled = |model: &str| {
        fill_pick(
            codex.clone(),
            Some(model.into()),
            None,
            Some(&sol_medium()),
            |m| model_default_effort(&agent_registry, &codex, &registry, m),
        )
    };
    assert_eq!(
        filled("gpt-6.3-astra"),
        (Some("gpt-6.3-astra".into()), None),
        "an undocumented default stays unset"
    );
    assert_eq!(
        filled("gpt-6-luna"),
        (Some("gpt-6-luna".into()), Some("medium".into()))
    );
    assert_eq!(
        filled("default"),
        (Some("default".into()), None),
        "the sentinel leaves the effort to Codex's config"
    );
}

#[test]
fn every_codex_model_names_an_effort_it_accepts() {
    let registry = test_coding_agent_registry();
    let codex = codex_id();
    for row in registry
        .model_options(&codex)
        .iter()
        .filter(|row| row.value != "default")
    {
        assert!(row
            .reasoning_efforts
            .as_ref()
            .is_some_and(|tiers| !tiers.is_empty()));
        if let Some(effort) = row.default_effort.as_deref() {
            assert!(
                registry
                    .validate_effort(&codex, Some(&row.value), Some(effort))
                    .is_ok(),
                "{}: {effort} is not an effort it accepts",
                row.value
            );
        }
    }
}

#[test]
fn codex_with_no_offered_default_picks_nothing() {
    assert_eq!(
        fill_pick(codex_id(), None, None, None, |_| None),
        (None, None)
    );
}

#[tokio::test]
async fn the_shipped_claude_code_default_is_an_intelligence_rung_on_the_shipped_claude_code_ladder()
{
    let (pool, db_name) = crate::test_support::setup_test_db().await;
    let routes = seeded_routes(&pool).await;
    let registry = test_coding_agent_registry();
    assert_eq!(
        default_implementer_with_registry(&pool, &registry, &cc_id()).await,
        Some(DefaultImplementer {
            model: "claude-opus-5-6".into(),
            effort: Some("medium".into())
        })
    );
    let ladder = load_with_registry(&pool, &registry, &routes, cc_surface()).await;
    assert!(
        ladder.intelligence_rungs.iter().any(|r| r.on
            && r.is_default
            && r.intelligence.is_some()
            && r.model == "claude-opus-5-6"
            && r.effort == "medium"),
        "the default reads as an on rung of the ladder, with a band"
    );
    crate::test_support::teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_shipped_codex_default_is_an_intelligence_rung_on_the_shipped_codex_ladder() {
    let (pool, db_name) = crate::test_support::setup_test_db().await;
    let routes = seeded_routes(&pool).await;
    let registry = test_coding_agent_registry();
    assert_eq!(
        default_implementer_with_registry(&pool, &registry, &codex_id()).await,
        Some(DefaultImplementer {
            model: "gpt-6.2-sol".into(),
            effort: Some("medium".into())
        })
    );
    let ladder = load_with_registry(&pool, &registry, &routes, codex_surface()).await;
    let default = ladder
        .default_intelligence_rung
        .clone()
        .expect("the shipped Codex default is a rung");
    assert!(
        ladder.intelligence_rungs.iter().any(|r| r.on
            && r.is_default
            && r.model == default.model
            && r.effort == default.effort),
        "the default reads as an on rung of the ladder"
    );
    assert_eq!(
        ladder.reference.as_ref(),
        Some(&default),
        "Codex bands compare against Codex's own default"
    );
    crate::test_support::teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn unestimated_astra_efforts_reach_the_picker_only_after_opt_in() {
    let (pool, db_name) = crate::test_support::setup_test_db().await;
    let mut routes = seeded_routes(&pool).await;
    routes.configured = vec![ProviderKind::OpenAi];
    let registry = test_coding_agent_registry();
    let bus = crate::test_support::MockEventEmitter::with_pool(pool.clone());
    for (surface, key, model, effort, expected_efforts) in [
        (
            LadderSurface::Chat,
            prefs::INTELLIGENCE_LADDER_CHAT.key(),
            "gpt-6.2-astra",
            "max",
            &["low", "medium", "high", "xhigh", "max"][..],
        ),
        (
            codex_surface(),
            registry.ladder_pref_key(&codex_id()).unwrap(),
            "gpt-6.3-astra",
            "persistent",
            &["low", "medium", "high", "xhigh", "max", "persistent"][..],
        ),
    ] {
        let astra = IntelligenceRung::new(model, effort);
        let load = || load_with_registry(&pool, &registry, &routes, surface.clone());
        let before = load().await;
        let rows: Vec<_> = before
            .intelligence_rungs
            .iter()
            .filter(|row| row.model == astra.model)
            .collect();
        assert_eq!(
            rows.iter()
                .map(|row| row.effort.as_str())
                .collect::<Vec<_>>(),
            expected_efforts,
            "Astra offers every supported effort in Settings on {surface:?}"
        );
        let unestimated = rows.iter().find(|row| row.effort == effort).unwrap();
        assert!(!unestimated.estimated && unestimated.intelligence.is_none());
        let picker_has_astra = |ladder: &IntelligenceLadder| {
            ladder
                .on_intelligence_rungs()
                .iter()
                .any(|row| row.model == astra.model && row.effort == astra.effort)
        };
        assert!(!picker_has_astra(&before));
        assert_eq!(
            before
                .intelligence_rungs
                .iter()
                .filter(|row| row.model == "default")
                .count(),
            0
        );
        let mut enabled = before.pairs();
        enabled.push(astra.clone());
        let value = pairs_of(&enabled).join(", ");
        crate::core::PreferenceStore::set(&pool, &bus, key, &value, None)
            .await
            .unwrap();
        let after = load().await;
        assert!(picker_has_astra(&after));
        assert_eq!(after.pairs(), enabled);
        assert_eq!(
            after
                .intelligence_rungs
                .iter()
                .filter(|row| row.model == astra.model)
                .count(),
            rows.len(),
            "enabling one effort does not hide the rest or duplicate the pick"
        );
        assert_eq!(
            after.shipped_intelligence_rungs,
            before.shipped_intelligence_rungs
        );
        assert_eq!(
            after.default_intelligence_rung,
            before.default_intelligence_rung
        );
        crate::core::PreferenceStore::delete(&pool, &bus, key, None)
            .await
            .unwrap();
        assert!(!picker_has_astra(&load().await));
    }
    crate::test_support::teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn astra_joins_available_frontiers_on_its_shipped_surfaces() {
    let (pool, db_name) = crate::test_support::setup_test_db().await;
    let mut routes = seeded_routes(&pool).await;
    let registry = test_coding_agent_registry();
    let has_banded_astra = |ladder: &IntelligenceLadder| {
        ladder
            .intelligence_rungs
            .iter()
            .any(|r| r.on && r.model == "gpt-6.3-astra" && r.estimated && r.intelligence.is_some())
    };
    for surface in all_surfaces() {
        let ships_astra = surface != cc_surface() && surface != pi_surface();
        let shipped = surface.shipped_pairs();
        assert_eq!(
            shipped.iter().any(|r| r.on && r.model == "gpt-6.3-astra"),
            ships_astra,
            "{surface:?}"
        );
        assert!(shipped.iter().all(|r| !r.on || r.model != "gpt-6.2-astra"));
        let ladder = load_with_registry(&pool, &registry, &routes, surface.clone()).await;
        assert_eq!(has_banded_astra(&ladder), ships_astra, "{surface:?}");
    }
    for (surface, provider) in [
        (LadderSurface::Chat, ProviderKind::OpenAi),
        (codex_surface(), ProviderKind::ChatGptPlan),
        (pi_surface(), ProviderKind::OpenAi),
        (copilot_surface(), ProviderKind::GitHubCopilot),
    ] {
        routes.configured = vec![provider];
        let ladder = load_with_registry(&pool, &registry, &routes, surface.clone()).await;
        assert!(has_banded_astra(&ladder), "{surface:?} with {provider:?}");
    }
    crate::test_support::teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_saved_unestimated_codex_default_keeps_its_available_efforts() {
    let (pool, db_name) = crate::test_support::setup_test_db().await;
    let routes = seeded_routes(&pool).await;
    let registry = test_coding_agent_registry();
    let codex = codex_id();
    let model_key = registry.default_model_pref_key(&codex).unwrap();
    let default = IntelligenceRung::new("gpt-6.2-astra", "medium");
    crate::test_support::seed_preference(&pool, model_key, &default.model)
        .await
        .unwrap();
    let load = || load_with_registry(&pool, &registry, &routes, codex_surface());
    let automatic = load().await;
    assert_eq!(automatic.default_intelligence_rung.as_ref(), Some(&default));
    let astra_rows: Vec<_> = automatic
        .intelligence_rungs
        .iter()
        .filter(|r| r.model == default.model)
        .collect();
    assert_eq!(
        astra_rows
            .iter()
            .map(|r| r.effort.as_str())
            .collect::<Vec<_>>(),
        ["low", "medium", "high", "xhigh", "max"]
    );
    assert!(astra_rows.iter().all(|r| r.on && !r.estimated));

    let custom = IntelligenceRung::new("gpt-6.2-sol", "high");
    let ladder_key = registry.ladder_pref_key(&codex).unwrap();
    let saved = custom.to_string();
    crate::test_support::seed_preference(&pool, ladder_key, &saved)
        .await
        .unwrap();
    let customised = load().await;
    assert_eq!(
        customised.default_intelligence_rung.as_ref(),
        Some(&default)
    );
    assert_eq!(customised.pairs(), [custom, default]);
    assert_eq!(
        crate::core::preferences::read_pref_optional(&pool, ladder_key)
            .await
            .as_deref(),
        Some(saved.as_str())
    );
    crate::test_support::teardown_test_db(&db_name).await;
}

#[test]
fn a_default_the_backend_no_longer_offers_reads_as_none() {
    let registry = test_coding_agent_registry();
    let stored = |model: &str, effort: &str| DefaultImplementer {
        model: model.into(),
        effort: Some(effort.into()),
    };
    assert_eq!(
        offered_default_with_registry(&registry, &cc_id(), stored("claude-opus-55", "medium"),),
        None,
        "a typo must not pin every spawn to a model Claude Code refuses"
    );
    assert_eq!(
        offered_default_with_registry(&registry, &codex_id(), stored("gpt-5.5", "medium"),),
        None,
        "retired models are not automatic defaults"
    );
    assert_eq!(
        offered_default_with_registry(&registry, &codex_id(), stored("gpt-6-luna", "max"),),
        Some(DefaultImplementer {
            model: "gpt-6-luna".into(),
            effort: None
        }),
        "an effort the model does not take is dropped, the model kept"
    );
    assert_eq!(
        offered_default_with_registry(&registry, &cc_id(), stored("claude-opus-5-5", "medium"),),
        Some(stored("claude-opus-5-5", "medium"))
    );
}

#[test]
fn every_estimated_model_has_a_price_card() {
    for pair in &rung_estimates().pairs {
        assert!(
            model_prices::price_table()
                .price_on(&pair.model, estimate_day())
                .is_some(),
            "{} is estimated but has no price card, so its cost cannot be computed",
            pair.model
        );
    }
}

const HAIKU: &str = "claude-haiku-5-5";

fn haiku_registry() -> ModelRegistry {
    let registry = model_registry::empty();
    let routing = model_registry::ModelRouting {
        routes: vec![
            model_registry::RouteEntry::new(ProviderKind::Vertex, HAIKU),
            model_registry::RouteEntry::new(ProviderKind::Anthropic, HAIKU),
            model_registry::RouteEntry::new(ProviderKind::ClaudeGateway, HAIKU),
            model_registry::RouteEntry::new(ProviderKind::OpenRouter, "anthropic/claude-haiku-5-5"),
            model_registry::RouteEntry::new(ProviderKind::OpenCodeFree, HAIKU),
        ],
        default_effort: Some("medium"),
        ..model_registry::ModelRouting::single(ProviderKind::Vertex, HAIKU)
    };
    registry
        .write()
        .expect("registry lock")
        .insert(HAIKU.to_string(), routing);
    registry
}

fn haiku_chat_ladder(route: ProviderKind) -> IntelligenceLadder {
    let offer = ChatOffer {
        routes: ModelRoutes {
            registry: haiku_registry(),
            configured: vec![route],
            provider: None,
        },
        unavailable_routes: Default::default(),
        labels: HashMap::from([(HAIKU.to_string(), "Haiku 5.5".to_string())]),
    };
    assemble(
        LadderSurface::Chat,
        &offer,
        None,
        None,
        Some(opus_at("medium")),
        None,
    )
}

#[test]
fn a_route_never_splits_an_intelligence_rung_and_only_a_free_one_reads_included() {
    let routes = [
        ProviderKind::Vertex,
        ProviderKind::Anthropic,
        ProviderKind::OpenRouter,
        ProviderKind::ClaudeGateway,
        ProviderKind::OpenCodeFree,
    ];
    let ladders = routes.map(haiku_chat_ladder);
    let shipped_haiku: Vec<&str> = LadderSurface::Chat
        .shipped_pairs()
        .iter()
        .filter(|p| p.model == HAIKU)
        .map(|p| p.effort.as_str())
        .collect();
    for (route, ladder) in routes.iter().zip(&ladders) {
        let efforts: Vec<&str> = ladder
            .intelligence_rungs
            .iter()
            .map(|r| {
                assert_eq!(r.model, HAIKU, "{route:?}: only Haiku is offered");
                r.effort.as_str()
            })
            .collect();
        let mut expected = shipped_haiku.clone();
        let wire_id = if *route == ProviderKind::OpenRouter {
            "anthropic/claude-haiku-5-5"
        } else {
            HAIKU
        };
        expected.extend(
            crate::llm::reasoning::supported_efforts(*route, wire_id)
                .iter()
                .copied()
                .filter(|effort| !shipped_haiku.contains(effort)),
        );
        assert_eq!(efforts, expected, "{route:?}: one row per effort");
        assert!(ladder
            .intelligence_rungs
            .iter()
            .all(|r| r.label == "Haiku 5.5"));
    }
    let [vertex, anthropic, openrouter, gateway, free] = &ladders;
    for effort in &shipped_haiku {
        let label = cost_label(vertex, HAIKU, effort);
        assert!(label.ends_with('×'), "{effort}: {label}");
        assert_eq!(cost_label(anthropic, HAIKU, effort), label);
        assert_eq!(cost_label(openrouter, HAIKU, effort), label);
        assert_eq!(
            cost_label(gateway, HAIKU, effort),
            label,
            "a subscription is still paid for"
        );
        assert_eq!(cost_label(free, HAIKU, effort), "included");
        assert_eq!(
            intelligence_label(free, HAIKU, effort),
            intelligence_label(vertex, HAIKU, effort),
            "a route never moves intelligence"
        );
    }
}

#[test]
fn chat_ranks_on_the_general_profile_and_coding_on_the_coding_one() {
    let pick = IntelligenceRung::new(HAIKU, "low");
    let estimate = estimate_for(&LadderSurface::Chat, &pick).expect("Haiku low is estimated");
    let chat = served(LadderSurface::Chat, None, "medium", 0.0);
    let reference = estimate_of("claude-opus-5-5", "medium").expect("the reference");
    assert_eq!(
        served_intelligence_rung(&chat, HAIKU, "low").intelligence,
        Band::from_intelligence(estimate.general_band, reference.general_band)
    );
    let coding = served(cc_surface(), None, "medium", 0.0);
    assert_eq!(
        served_intelligence_rung(&coding, HAIKU, "low").intelligence,
        Band::from_intelligence(estimate.coding_band, reference.coding_band)
    );
}

#[test]
fn a_served_intelligence_rung_is_estimated_when_its_pair_has_an_estimate() {
    let override_value = Some("claude-haiku-5-5=low, my-model=high");
    for reference in [Some(opus_at("medium")), None] {
        let ladder = assemble(
            LadderSurface::Chat,
            &OfferAll::for_surface(&LadderSurface::Chat),
            override_value,
            None,
            reference,
            None,
        );
        assert!(served_intelligence_rung(&ladder, HAIKU, "low").estimated);
        assert!(!served_intelligence_rung(&ladder, "my-model", "high").estimated);
        let on: Vec<(String, bool)> = ladder
            .on_intelligence_rungs()
            .into_iter()
            .map(|r| (r.model, r.estimated))
            .collect();
        assert_eq!(
            on,
            [(HAIKU.to_string(), true), ("my-model".to_string(), false)]
        );
    }
}

#[test]
fn a_chat_override_takes_none_and_drops_an_unoffered_pair() {
    let offered = |model: &str, _: &str| model != "grok-4.6";
    let ladder = effective_ladder(
        LadderSurface::Chat,
        Some("gpt-6-luna=none, grok-4.6=low, claude-opus-5-5[1m]=high"),
        offered,
    );
    assert_eq!(
        pairs_of(&ladder),
        ["gpt-6-luna=none", "claude-opus-5-5[1m]=high"]
    );
    assert!(
        effective_ladder(cc_surface(), Some("gpt-6-luna=none"), offered)
            .iter()
            .all(|p| p.effort != "none"),
        "a coding override cannot name none, so it reads as no override"
    );
}

#[test]
fn chat_offers_a_current_model_at_a_tier_one_of_its_routes_takes() {
    let registry = haiku_registry();
    let offer = ChatOffer {
        routes: ModelRoutes {
            registry: registry.clone(),
            configured: ProviderKind::ALL.to_vec(),
            provider: None,
        },
        unavailable_routes: Default::default(),
        labels: HashMap::new(),
    };
    assert!(offer.offers(HAIKU, "xhigh"), "Anthropic takes xhigh");
    assert!(!offer.offers(HAIKU, "turbo"));
    assert!(!offer.offers("claude-unknown-1", "low"));
    assert_eq!(offer.label(HAIKU), HAIKU, "no label falls back to the id");
    registry
        .write()
        .expect("registry lock")
        .get_mut(HAIKU)
        .expect("Haiku")
        .successor = Some("claude-haiku-6".into());
    assert!(
        !offer.offers(HAIKU, "low"),
        "a retired model is not offered"
    );
}

#[test]
fn a_chat_refusal_names_the_lucidos_agent_ladder_and_its_surface_flag() {
    let ladder = served(LadderSurface::Chat, None, "medium", 0.0);
    let err = ladder
        .check_pick(&IntelligenceRung::new("claude-sonnet-5-5", "low"))
        .unwrap_err();
    assert!(
        err.contains("on the Lucidos Agent intelligence ladder"),
        "{err}"
    );
    assert!(err.contains("--surface chat"), "{err}");
    assert!(ladder
        .check_pick(&IntelligenceRung::new("claude-opus-5-5[1m]", "medium"))
        .is_ok());
}

async fn seeded_routes(pool: &PgPool) -> ModelRoutes {
    let registry = model_registry::empty();
    model_registry::reload(&registry, pool).await;
    ModelRoutes {
        registry,
        configured: ProviderKind::ALL.to_vec(),
        provider: None,
    }
}

#[tokio::test]
async fn an_agents_chat_pick_is_bound_to_the_chat_ladder() {
    let (pool, db_name) = crate::test_support::setup_test_db().await;
    let routes = seeded_routes(&pool).await;
    let check = |model: Option<&'static str>, effort: Option<&'static str>| {
        let (pool, routes) = (pool.clone(), routes.clone());
        async move { check_agent_pick(&pool, &routes, LadderSurface::Chat, model, effort, None).await }
    };
    assert_eq!(check(None, None).await, Ok(()), "no pick is the default");
    assert_eq!(
        check(Some("claude-opus-5-6[1m]"), Some("medium")).await,
        Ok(())
    );
    let err = check(Some("claude-sonnet-5-5"), Some("low"))
        .await
        .unwrap_err();
    assert!(
        err.contains("claude-sonnet-5-5=low is not a rung on the Lucidos Agent"),
        "{err}"
    );
    assert!(err.contains("claude-opus-5-6=max"), "{err}");
    let err = check(Some("claude-sonnet-5-5"), None).await.unwrap_err();
    assert!(
        err.contains("claude-sonnet-5-5=high"),
        "a model-only pick runs at its default effort: {err}"
    );
    crate::test_support::teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_chat_ladder_loads_with_the_account_default_marked() {
    let (pool, db_name) = crate::test_support::setup_test_db().await;
    let routes = seeded_routes(&pool).await;
    let ladder = load(&pool, &routes, LadderSurface::Chat).await;
    assert_eq!(ladder.surface, LadderSurface::Chat);
    assert_eq!(ladder.coding_agent, None);
    assert_eq!(ladder.long_prompt_share, None);
    let default = ladder
        .default_intelligence_rung
        .clone()
        .expect("the shipped chat model has a default effort");
    assert_eq!(default.model, prefs::CHAT_MODEL.read(&pool).await);
    assert!(ladder.intelligence_rungs.iter().any(|r| r.is_default
        && r.on
        && r.intelligence.is_some()
        && r.model == default.model
        && r.effort == default.effort));
    assert!(!ladder.pairs().is_empty());
    crate::test_support::teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_chat_default_without_an_estimate_counts_from_the_claude_code_default() {
    let (pool, db_name) = crate::test_support::setup_test_db().await;
    let routes = seeded_routes(&pool).await;
    let model = "user-added-model";
    crate::test_support::seed_preference(&pool, prefs::CHAT_MODEL.key(), model)
        .await
        .unwrap();
    crate::test_support::seed_preference(
        &pool,
        prefs::CHAT_REASONING_EFFORTS.key(),
        &format!("{model}=high"),
    )
    .await
    .unwrap();
    let registry = test_coding_agent_registry();
    let ladder = load_with_registry(&pool, &registry, &routes, LadderSurface::Chat).await;
    assert_eq!(
        ladder.default_intelligence_rung,
        Some(IntelligenceRung::new(model, "high"))
    );
    let claude_code = default_implementer_with_registry(&pool, &registry, &cc_id())
        .await
        .and_then(|d| d.intelligence_rung())
        .expect("Claude Code ships a default rung");
    assert_eq!(ladder.reference, Some(claude_code));
    assert!(ladder
        .intelligence_rungs
        .iter()
        .any(|r| r.on && r.intelligence.is_some()));
    crate::test_support::teardown_test_db(&db_name).await;
}

#[test]
fn every_models_effort_bands_are_nondecreasing() {
    let efforts = ["none", "low", "medium", "high", "xhigh", "max"];
    for model in rung_estimates().pairs.iter().map(|pair| &pair.model) {
        let mut previous: Option<&EstimatedPair> = None;
        for effort in efforts {
            let Some(pair) = estimate_of(model, effort) else {
                continue;
            };
            if let Some(prev) = previous {
                assert!(
                    pair.general_band >= prev.general_band,
                    "{model}: {} to {effort} lowers general capability",
                    prev.effort
                );
                assert!(
                    pair.coding_band >= prev.coding_band,
                    "{model}: {} to {effort} lowers coding capability",
                    prev.effort
                );
            }
            previous = Some(pair);
        }
    }
}

#[test]
fn other_backends_exclude_the_current_and_uninstalled_agents() {
    let registry = test_coding_agent_registry();
    let other = |current: AgentId, installed: AgentId| {
        other_coding_agents(&registry, &current, |a| a == &installed)
    };
    assert_eq!(other(cc_id(), codex_id()), vec![codex_id()]);
    assert!(other(cc_id(), cc_id()).is_empty());
    assert!(other_coding_agents(&registry, &codex_id(), |_| false).is_empty());
}

#[test]
fn codex_can_count_from_the_claude_code_reference() {
    let registry = test_coding_agent_registry();
    let codex = codex_id();
    let reference = opus_at("medium");
    let ladder = assemble(
        codex_surface(),
        &CodingAgentOffer {
            registry: &registry,
            agent_id: codex,
        },
        None,
        Some(IntelligenceRung::new("gpt-6.2-sol", "medium").into()),
        Some(reference.clone()),
        Some(share_of(0.0)),
    );
    assert_eq!(ladder.reference, Some(reference));
    assert!(ladder
        .intelligence_rungs
        .iter()
        .filter(|r| r.on)
        .all(|r| r.cost.is_some() && r.intelligence.is_some()));
}

#[tokio::test]
async fn chat_frontier_uses_available_routes_without_rewriting_overrides() {
    let (pool, db_name) = crate::test_support::setup_test_db().await;
    let mut routes = seeded_routes(&pool).await;
    routes.configured = vec![ProviderKind::Anthropic];
    let ladder = load(&pool, &routes, LadderSurface::Chat).await;
    let restored = IntelligenceRung::new(HAIKU, "low");
    assert!(ladder.pairs().contains(&restored));
    assert!(check_agent_pick(
        &pool,
        &routes,
        LadderSurface::Chat,
        Some(HAIKU),
        Some("low"),
        None,
    )
    .await
    .is_ok());
    assert!(ladder
        .pairs()
        .iter()
        .all(|p| p.model.starts_with("claude-")));
    assert!(ladder
        .intelligence_rungs
        .iter()
        .any(|p| p.model == "gpt-6.2-sol"));
    let bus = crate::test_support::MockEventEmitter::default();
    let value = "gpt-6.2-sol=high, claude-haiku-5-5=low";
    crate::core::PreferenceStore::set(
        &pool,
        &bus,
        prefs::INTELLIGENCE_LADDER_CHAT.key(),
        value,
        None,
    )
    .await
    .unwrap();
    let overridden = load(&pool, &routes, LadderSurface::Chat).await;
    let default = overridden.default_intelligence_rung.as_ref().unwrap();
    assert_eq!(overridden.check_pick(default), Ok(()));
    let saved_order: Vec<_> = overridden
        .pairs()
        .into_iter()
        .filter(|p| p != default)
        .collect();
    assert_eq!(
        pairs_of(&saved_order),
        ["gpt-6.2-sol=high", "claude-haiku-5-5=low"]
    );
    assert_eq!(
        prefs::INTELLIGENCE_LADDER_CHAT.read(&pool).await.as_deref(),
        Some(value)
    );
    crate::core::PreferenceStore::delete(&pool, &bus, prefs::INTELLIGENCE_LADDER_CHAT.key(), None)
        .await
        .unwrap();
    assert_eq!(
        load(&pool, &routes, LadderSurface::Chat).await.pairs(),
        ladder.pairs()
    );
    crate::test_support::teardown_test_db(&db_name).await;
}

#[test]
fn availability_uses_the_selected_routes_efforts_and_preserves_catalogue_support() {
    let mut offer = ChatOffer {
        routes: ModelRoutes {
            registry: haiku_registry(),
            configured: vec![ProviderKind::Vertex, ProviderKind::Anthropic],
            provider: None,
        },
        labels: HashMap::new(),
        unavailable_routes: Default::default(),
    };
    offer
        .routes
        .registry
        .write()
        .unwrap()
        .get_mut(HAIKU)
        .unwrap()
        .routes[0]
        .wire_id = "gemini-4-carbon".into();
    assert!(offer.offers(HAIKU, "xhigh"));
    assert!(
        !offer.available(HAIKU, "xhigh"),
        "the selected wire model does not support xhigh"
    );
    offer
        .unavailable_routes
        .insert((ProviderKind::Vertex, HAIKU.to_string()));
    assert!(
        !offer.available(HAIKU, "high"),
        "the router does not skip a configured route after a model refusal"
    );
    offer.routes.configured = vec![ProviderKind::Anthropic];
    assert!(
        offer.available(HAIKU, "xhigh"),
        "Anthropic serves xhigh when selected"
    );
    offer
        .routes
        .registry
        .write()
        .unwrap()
        .get_mut(HAIKU)
        .unwrap()
        .preferred = Some(ProviderKind::Vertex);
    assert!(
        !offer.available(HAIKU, "high"),
        "an unavailable explicit route pin is not substituted"
    );
    assert!(offer.offers(HAIKU, "high"));
}

#[tokio::test]
async fn every_provider_subset_keeps_only_routes_it_can_serve() {
    let (pool, db_name) = crate::test_support::setup_test_db().await;
    let mut routes = seeded_routes(&pool).await;
    for kind in ProviderKind::ALL {
        routes.configured = vec![kind];
        let offer = ChatOffer::load(&pool, routes.clone()).await;
        let served = load(&pool, &routes, LadderSurface::Chat).await;
        assert!(
            !served.intelligence_rungs.is_empty(),
            "catalogue stays visible for {kind:?}"
        );
        for pair in served.pairs() {
            assert!(
                offer.available(&pair.model, &pair.effort),
                "{kind:?}: {pair}"
            );
        }
    }
    routes.configured = vec![ProviderKind::Anthropic];
    routes
        .registry
        .write()
        .unwrap()
        .get_mut(HAIKU)
        .unwrap()
        .routes
        .iter_mut()
        .find(|r| r.provider == ProviderKind::Anthropic)
        .unwrap()
        .wire_id = format!("{HAIKU}-20261101");
    let ledger = crate::llm::not_served::NotServedLedger::default();
    let router = crate::llm::RoutingProvider::new(
        crate::llm::RoutingBackends {
            anthropic: Some(std::sync::Arc::new(crate::llm::mock::MockProvider::new(
                HAIKU.into(),
            ))),
            ..Default::default()
        },
        routes.registry.clone(),
        HAIKU.into(),
    )
    .observing(ledger.clone());
    routes.provider = Some(std::sync::Arc::new(router));
    assert!(load(&pool, &routes, LadderSurface::Chat)
        .await
        .pairs()
        .iter()
        .any(|p| p.model == HAIKU));
    ledger.mark(ProviderKind::Anthropic, HAIKU);
    let refused = load(&pool, &routes, LadderSurface::Chat).await;
    assert!(!refused.pairs().iter().any(|p| p.model == HAIKU));
    assert!(refused.intelligence_rungs.iter().any(|p| p.model == HAIKU));
    crate::test_support::teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn vertex_chat_defaults_to_neon_and_respects_availability_and_pins() {
    let (pool, db) = crate::test_support::setup_test_db().await;
    let mut routes = seeded_routes(&pool).await;
    routes.configured = vec![ProviderKind::Vertex];
    let mut offer = ChatOffer::load(&pool, routes.clone()).await;
    let neon = IntelligenceRung::new("gemini-4-neon", "high");
    assert_eq!(
        default_chat_selection(&pool, &offer)
            .await
            .intelligence_rung(),
        Some(neon.clone())
    );
    let ladder = load(&pool, &routes, LadderSurface::Chat).await;
    assert_eq!(ladder.default_intelligence_rung.as_ref(), Some(&neon));
    assert_eq!(ladder.check_pick(&neon), Ok(()));
    offer
        .unavailable_routes
        .insert((ProviderKind::Vertex, "gemini-4-neon".into()));
    assert_eq!(
        default_chat_selection(&pool, &offer).await.model,
        "gemini-4-carbon"
    );

    crate::test_support::seed_preference(&pool, prefs::CHAT_MODEL.key(), "gemini-4-carbon")
        .await
        .unwrap();
    let offer = ChatOffer::load(&pool, routes).await;
    assert_eq!(
        default_chat_selection(&pool, &offer).await.model,
        "gemini-4-carbon"
    );
    crate::test_support::teardown_test_db(&db).await;
}

#[tokio::test]
async fn claude_defaults_step_down_only_for_fresh_selections() {
    use ProviderKind::{Anthropic, ClaudeGateway, GitHubCopilot, OpenAi, OpenRouter, Vertex};
    struct Listing;
    #[async_trait::async_trait]
    impl crate::llm::LlmProvider for Listing {
        async fn chat(
            &self,
            _: Vec<crate::llm::Message>,
            _: Vec<crate::llm::provider::ToolDefinition>,
            _: crate::llm::ModelSelection<'_>,
            _: Option<&str>,
            _: Option<crate::llm::TokenCallback>,
            _: crate::llm::metered::CallToken,
        ) -> Result<crate::llm::provider::LlmResponse, Box<dyn std::error::Error + Send + Sync>>
        {
            unreachable!()
        }
        async fn route_available(
            &self,
            kind: ProviderKind,
            model: &str,
            _: &str,
        ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
            Ok(kind != ClaudeGateway || model == "claude-sonnet-5-5")
        }
    }
    let (pool, db) = crate::test_support::setup_test_db().await;
    let mut routes = seeded_routes(&pool).await;
    assert_eq!(
        trigger_model_override(
            &pool,
            &routes.registry,
            |kind| kind == ClaudeGateway,
            Some(&Listing),
            None
        )
        .await
        .as_deref(),
        Some("claude-sonnet-5-5")
    );
    for (providers, opus, sonnet) in [
        (vec![GitHubCopilot], "claude-opus-5-5", "claude-sonnet-5-5"),
        (
            vec![GitHubCopilot, Anthropic],
            "claude-opus-5-6",
            "claude-sonnet-5-6",
        ),
        (vec![OpenRouter], "claude-opus-5-6", "claude-sonnet-5-6"),
        (vec![Vertex], "gemini-4-neon", "claude-sonnet-5-6"),
        (vec![Vertex, OpenAi], "claude-opus-5-6", "claude-sonnet-5-6"),
    ] {
        routes.configured = providers;
        let mut offer = ChatOffer::load(&pool, routes.clone()).await;
        assert_eq!(default_chat_selection(&pool, &offer).await.model, opus);
        let served = serde_json::to_value(load_chat_with_offer(&pool, &offer, None).await).unwrap();
        assert_eq!(served["automatic_trigger_model"], sonnet);
        let api = load_with_registry(
            &pool,
            &test_coding_agent_registry(),
            &routes,
            LadderSurface::Chat,
        )
        .await;
        assert_eq!(api.automatic_trigger_model.as_deref(), Some(sonnet));
        let configured = |kind| routes.configured.contains(&kind);
        assert_eq!(
            trigger_model_override(&pool, &routes.registry, configured, None, None)
                .await
                .as_deref(),
            Some(sonnet)
        );
        if configured(Vertex) {
            let ledger = crate::llm::not_served::NotServedLedger::default();
            ledger.mark(Vertex, sonnet);
            let router = crate::llm::RoutingProvider::new(
                crate::llm::RoutingBackends {
                    vertex: Some(std::sync::Arc::new(Listing)),
                    ..Default::default()
                },
                routes.registry.clone(),
                opus.into(),
            )
            .observing(ledger);
            assert_eq!(
                trigger_model_override(&pool, &routes.registry, configured, Some(&router), None)
                    .await
                    .as_deref(),
                Some("claude-sonnet-5-5")
            );
            assert_eq!(
                trigger_model_override(
                    &pool,
                    &routes.registry,
                    configured,
                    Some(&router),
                    Some(sonnet)
                )
                .await
                .as_deref(),
                Some(sonnet)
            );
            offer
                .unavailable_routes
                .insert((Vertex, "claude-opus-5-6".into()));
            assert_eq!(
                default_chat_selection(&pool, &offer).await.model,
                if configured(OpenAi) {
                    "claude-opus-5-5"
                } else {
                    opus
                }
            );
        }
    }
    crate::test_support::teardown_test_db(&db).await;
}

#[tokio::test]
async fn automatic_chat_defaults_share_routes_efforts_and_preserve_pins() {
    let (pool, db) = crate::test_support::setup_test_db().await;
    let mut routes = seeded_routes(&pool).await;
    for provider in [
        ProviderKind::OpenAi,
        ProviderKind::ChatGptPlan,
        ProviderKind::OpenRouter,
    ] {
        routes.configured = vec![provider];
        let offer = ChatOffer::load(&pool, routes.clone()).await;
        let default = default_chat_selection(&pool, &offer).await;
        assert_eq!(
            default.intelligence_rung(),
            Some(IntelligenceRung::new(
                if provider == ProviderKind::OpenRouter {
                    "claude-opus-5-6"
                } else {
                    "gpt-6.2-sol"
                },
                "medium"
            ))
        );
        let ladder = load(&pool, &routes, LadderSurface::Chat).await;
        assert_eq!(
            ladder.default_intelligence_rung,
            default.intelligence_rung()
        );
        assert_eq!(ladder.reference, default.intelligence_rung());
        let astra = "gpt-6.3-astra";
        let rows: Vec<_> = ladder
            .intelligence_rungs
            .iter()
            .filter(|row| row.model == astra)
            .collect();
        assert_eq!(
            rows.iter()
                .map(|row| row.effort.as_str())
                .collect::<Vec<_>>(),
            ["low", "medium", "high", "xhigh", "max"]
        );
        assert!(rows
            .iter()
            .all(|row| row.estimated && row.intelligence.is_some()));
        assert!(rows.iter().any(|row| row.on), "{provider:?} Astra frontier");
        assert!(rows
            .iter()
            .filter(|row| row.on)
            .all(|row| offer.available(astra, &row.effort)));
        assert!(offer.available(astra, "high"));
        assert_eq!(
            offer.available(astra, "max"),
            provider != ProviderKind::OpenRouter
        );
        assert!(check_agent_pick(
            &pool,
            &routes,
            LadderSurface::Chat,
            None,
            Some("medium"),
            None
        )
        .await
        .is_ok());
    }
    crate::test_support::seed_preference(
        &pool,
        prefs::CHAT_REASONING_EFFORTS.key(),
        "gpt-6.2-sol=high",
    )
    .await
    .unwrap();
    routes.configured = vec![ProviderKind::OpenAi];
    let mut offer = ChatOffer::load(&pool, routes.clone()).await;
    assert_eq!(
        default_chat_selection(&pool, &offer)
            .await
            .effort
            .as_deref(),
        Some("high")
    );
    for provider in ProviderKind::ALL {
        offer
            .unavailable_routes
            .insert((provider, "gpt-6.2-sol".into()));
    }
    assert_eq!(
        default_chat_selection(&pool, &offer).await.model,
        "gpt-6-luna"
    );
    crate::test_support::seed_preference(&pool, prefs::CHAT_MODEL.key(), "gpt-6.1-sol")
        .await
        .unwrap();
    assert_eq!(
        default_chat_selection(&pool, &offer).await.model,
        "gpt-6.1-sol"
    );
    crate::test_support::seed_preference(&pool, prefs::CHAT_MODEL.key(), "claude-opus-5-5")
        .await
        .unwrap();
    assert_eq!(
        default_chat_selection(&pool, &offer).await.model,
        "claude-opus-5-5",
        "an unavailable explicit pin remains authoritative"
    );
    assert_eq!(
        prefs::CHAT_MODEL.stored(&pool).await.as_deref(),
        Some("claude-opus-5-5")
    );
    crate::test_support::teardown_test_db(&db).await;
}

#[test]
fn current_openai_default_keeps_the_standard_price_tier() {
    let table: serde_json::Value = serde_json::from_str(include_str!(
        "../../../lucidos-events/src/llm/model_prices.json"
    ))
    .unwrap();
    let card = |model: &str| &table["models"][model][0];
    for field in [
        "uncached_in",
        "cache_write",
        "cache_write_12h",
        "cache_read",
        "out",
    ] {
        let price = |model| card(model)[field].as_f64().unwrap();
        assert_eq!(price("gpt-6.2-sol"), price("gpt-6.1-sol"), "{field}");
        assert!(
            price("gpt-6-luna") < price("gpt-6.2-sol"),
            "cheaper tiers stay distinct: {field}"
        );
        for astra in ["gpt-6.2-astra", "gpt-6.3-astra"] {
            assert!(
                price(astra) >= 4.0 * price("gpt-6.2-sol"),
                "{astra} remains a premium choice: {field}"
            );
        }
    }
}

#[test]
fn customised_ladders_keep_the_offered_default_on() {
    let registry = test_coding_agent_registry();
    let codex = codex_id();
    let offer = CodingAgentOffer {
        registry: &registry,
        agent_id: codex,
    };
    let surface = codex_surface();
    let default = IntelligenceRung::new("gpt-6.2-sol", "medium");
    let low = IntelligenceRung::new("gpt-6.2-sol", "low");
    let high = IntelligenceRung::new("gpt-6.2-sol", "high");
    let cases = [
        (
            vec![high.clone(), low.clone()],
            vec![default.clone(), high.clone(), low.clone()],
        ),
        (
            vec![low.clone(), high.clone()],
            vec![low.clone(), default.clone(), high.clone()],
        ),
        (vec![low.clone()], vec![low.clone(), default.clone()]),
        (
            vec![high.clone(), default.clone()],
            vec![high, default.clone()],
        ),
    ];
    assert!(offer.available(&default.model, &default.effort));
    for (stored, expected) in cases {
        let value = pairs_of(&stored).join(", ");
        let ladder = assemble(
            surface.clone(),
            &offer,
            Some(&value),
            Some(default.clone().into()),
            None,
            None,
        );
        assert_eq!(ladder.pairs(), expected);
        assert_eq!(ladder.check_pick(&default), Ok(()));
    }

    let unknown = IntelligenceRung::new("unestimated-model", "low");
    let value = low.to_string();
    let appended = assemble(
        surface.clone(),
        &OfferAll::for_surface(&surface),
        Some(&value),
        Some(unknown.clone().into()),
        None,
        None,
    );
    assert_eq!(appended.pairs(), vec![low.clone(), unknown.clone()]);
    let unavailable = assemble(
        surface,
        &offer,
        Some(&value),
        Some(unknown.into()),
        None,
        None,
    );
    assert_eq!(unavailable.pairs(), vec![low]);
}

#[tokio::test]
async fn workspace_override_excludes_skipped_retirements_from_new_chat_choices() {
    let (pool, db) = crate::test_support::setup_test_db().await;
    sqlx::query(
        "UPDATE models SET successor=NULL WHERE id IN ('gemini-3.8-flash','gemini-4-argon')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let mut routes = seeded_routes(&pool).await;
    routes.configured = vec![ProviderKind::Vertex];
    let offer = ChatOffer::load(&pool, routes.clone()).await;
    for id in ["gemini-3.8-flash", "gemini-4-argon"] {
        assert!(!offer.offers(id, "medium"));
        assert!(offer.available_route(id).is_none());
        assert!(check_agent_pick(
            &pool,
            &routes,
            LadderSurface::Chat,
            Some(id),
            Some("medium"),
            None
        )
        .await
        .is_err());
    }
    pool.close().await;
    crate::test_support::teardown_test_db(&db).await;
}

#[tokio::test]
async fn chat_route_checks_overlap_and_each_route_is_checked_once() {
    struct Routes {
        both_started: tokio::sync::Barrier,
        checks: std::sync::Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl crate::llm::LlmProvider for Routes {
        async fn chat(
            &self,
            _: Vec<crate::llm::Message>,
            _: Vec<crate::llm::provider::ToolDefinition>,
            _: crate::llm::ModelSelection<'_>,
            _: Option<&str>,
            _: Option<crate::llm::TokenCallback>,
            _: crate::llm::metered::CallToken,
        ) -> Result<crate::llm::provider::LlmResponse, Box<dyn std::error::Error + Send + Sync>>
        {
            unreachable!("checking a route never calls the model")
        }

        async fn route_available(
            &self,
            _: ProviderKind,
            model: &str,
            _: &str,
        ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
            self.checks.lock().unwrap().push(model.to_string());
            self.both_started.wait().await;
            Ok(model == HAIKU)
        }
    }

    let (pool, db_name) = crate::test_support::setup_test_db().await;
    let registry = haiku_registry();
    let provider_kind = {
        let mut registry = registry.write().unwrap();
        let mut row = registry[HAIKU].clone();
        let duplicate = row.routes[0].clone();
        let kind = duplicate.provider;
        row.routes = vec![duplicate.clone(), duplicate];
        registry.insert("other-model".into(), row);
        kind
    };
    let provider = std::sync::Arc::new(Routes {
        both_started: tokio::sync::Barrier::new(2),
        checks: Default::default(),
    });
    let offer = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        ChatOffer::load(
            &pool,
            ModelRoutes {
                registry,
                configured: vec![provider_kind],
                provider: Some(provider.clone()),
            },
        ),
    )
    .await
    .expect("both route checks must start before either can finish");
    let mut checks = provider.checks.lock().unwrap().clone();
    checks.sort();
    assert_eq!(checks, [HAIKU, "other-model"]);
    assert_eq!(
        offer.unavailable_routes,
        [(provider_kind, "other-model".into())].into()
    );
    pool.close().await;
    crate::test_support::teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn pi_ladder_preserves_the_default_and_follows_configured_routes() {
    let (pool, db) = crate::test_support::setup_test_db().await;
    let registry = test_coding_agent_registry();
    let pi = pi_id();
    let surface = pi_surface();
    let pairs = surface.shipped_pairs();
    let default = default_implementer_with_registry(&pool, &registry, &pi)
        .await
        .unwrap();
    assert_eq!(default.model, "gemini-4-neon");
    assert_eq!(default.effort.as_deref(), Some("medium"));
    let pi_ladder_key = registry.ladder_pref_key(&pi).expect("pi ladder pref key");
    assert!(
        crate::core::preferences::read_pref_optional(&pool, pi_ladder_key)
            .await
            .is_none()
    );

    let default = default.intelligence_rung().unwrap();
    let ladder = load_with_registry(
        &pool,
        &registry,
        &seeded_routes(&pool).await,
        surface.clone(),
    )
    .await;
    assert_eq!(
        ladder.pairs(),
        pairs
            .iter()
            .filter(|pair| pair.on)
            .map(|pair| IntelligenceRung::new(&pair.model, &pair.effort))
            .collect::<Vec<_>>()
    );
    assert!(served_intelligence_rung(&ladder, &default.model, &default.effort).is_default);

    let mut routes = seeded_routes(&pool).await;
    for (provider, admitted, excluded) in [
        (ProviderKind::Vertex, "gemini-4-neon", "gpt-6.2-sol"),
        (ProviderKind::GitHubCopilot, "gemini-4-neon", ""),
        (ProviderKind::OpenAi, "gpt-6.2-sol", "gemini-4-neon"),
    ] {
        routes.configured = vec![provider];
        let ladder = load_with_registry(&pool, &registry, &routes, surface.clone()).await;
        let active = ladder.pairs();
        assert!(active.iter().any(|p| p.model == admitted), "{provider:?}");
        assert!(!active.iter().any(|p| p.model == excluded), "{provider:?}");
        assert_eq!(ladder.default_intelligence_rung.as_ref(), Some(&default));
    }

    crate::test_support::teardown_test_db(&db).await;
}

#[tokio::test]
async fn retired_stored_pi_default_falls_back_to_shipped_default() {
    let (pool, db) = crate::test_support::setup_test_db().await;
    let registry = test_coding_agent_registry();
    let pi = pi_id();
    crate::test_support::seed_preference(&pool, "model_pi", "gpt-6.1-sol")
        .await
        .unwrap();
    crate::test_support::seed_preference(&pool, "reasoning_pi", "high")
        .await
        .unwrap();

    let default = default_implementer_with_registry(&pool, &registry, &pi)
        .await
        .expect("retired stored model_pi falls back to shipped default");
    assert_eq!(default.model, "gemini-4-neon");
    assert_eq!(default.effort.as_deref(), Some("medium"));

    crate::test_support::teardown_test_db(&db).await;
}

#[test]
fn pi_ladder_cost_uses_the_shipped_price_table() {
    let registry = test_coding_agent_registry();
    let pi = pi_id();
    let offer = CodingAgentOffer {
        registry: &registry,
        agent_id: pi,
    };
    let surface = pi_surface();
    let reference = IntelligenceRung::new("gemini-4-neon", "medium");
    let ladder = assemble(
        surface.clone(),
        &offer,
        None,
        Some(reference.clone().into()),
        Some(reference.clone()),
        None,
    );
    let reference_tokens = estimate_for(&surface, &reference).unwrap().token_band;
    let reference_price = model_prices::price_of(&reference.model).unwrap().output;
    for pair in surface.shipped_pairs() {
        let estimate =
            estimate_for(&surface, &IntelligenceRung::new(&pair.model, &pair.effort)).unwrap();
        let price = model_prices::price_of(&pair.model).unwrap().output;
        let expected = Band::from_cost_steps(
            (f64::from(estimate.token_band - reference_tokens) + steps_of(price / reference_price))
                .round() as i32,
        );
        assert_eq!(
            served_intelligence_rung(&ladder, &pair.model, &pair.effort)
                .cost
                .as_ref(),
            Some(&expected)
        );
    }
}

#[tokio::test]
async fn the_copilot_ladder_exposes_fusion_default_and_shipped_single_models() {
    let (pool, db) = crate::test_support::setup_test_db().await;
    let registry = test_coding_agent_registry();
    let copilot = copilot_id();
    let menu = registry.model_options(&copilot);
    assert!(menu.iter().any(|row| row.value == "fusion"));

    let surface = copilot_surface();
    let pairs = surface.shipped_pairs();
    assert!(!pairs.is_empty());
    for pair in pairs {
        assert!(menu.iter().any(|row| row.value == pair.model));
        assert!(
            crate::llm::supported_efforts(ProviderKind::GitHubCopilot, &pair.model)
                .contains(&pair.effort.as_str()),
            "Copilot shipped pair {}={} not in GitHubCopilot supported_efforts",
            pair.model,
            pair.effort
        );
    }

    let default = default_implementer_with_registry(&pool, &registry, &copilot)
        .await
        .unwrap();
    assert_eq!(default.model, "fusion");
    assert_eq!(default.effort.as_deref(), Some("medium"));

    let ladder = load_with_registry(
        &pool,
        &registry,
        &seeded_routes(&pool).await,
        surface.clone(),
    )
    .await;
    assert_eq!(
        ladder.default_intelligence_rung,
        Some(IntelligenceRung::new("fusion", "medium"))
    );
    assert_eq!(
        ladder.reference,
        Some(IntelligenceRung::new("claude-opus-5-6", "medium")),
        "unbanded Fusion default falls back reference to the banded legacy default"
    );
    let mut expected: Vec<IntelligenceRung> = pairs
        .iter()
        .filter(|pair| pair.on)
        .map(|pair| IntelligenceRung::new(&pair.model, &pair.effort))
        .collect();
    for effort in ["medium", "high", "max"] {
        let pair = IntelligenceRung::new("fusion", effort);
        assert_eq!(ladder.check_pick(&pair), Ok(()));
        expected.push(pair);
    }
    assert_eq!(ladder.pairs(), expected);

    crate::test_support::teardown_test_db(&db).await;
}

#[test]
fn copilot_ladder_respects_fusion_entitlements_and_overrides() {
    struct WithoutFusionMax<'a>(CodingAgentOffer<'a>);

    impl SurfaceOffer for WithoutFusionMax<'_> {
        fn offers(&self, model: &str, effort: &str) -> bool {
            (model, effort) != ("fusion", "max") && self.0.offers(model, effort)
        }

        fn label(&self, model: &str) -> String {
            self.0.label(model)
        }

        fn is_free(&self, model: &str) -> bool {
            self.0.is_free(model)
        }

        fn effort_vocabulary(&self) -> &'static [&'static str] {
            self.0.effort_vocabulary()
        }
    }

    let registry = test_coding_agent_registry();
    let offer = CodingAgentOffer {
        registry: &registry,
        agent_id: copilot_id(),
    };
    let default = IntelligenceRung::new("fusion", "medium");
    let limited = assemble(
        copilot_surface(),
        &WithoutFusionMax(offer),
        None,
        Some(DefaultImplementer {
            model: "fusion".into(),
            effort: None,
        }),
        None,
        None,
    );
    assert_eq!(
        limited.check_pick(&IntelligenceRung::new("fusion", "high")),
        Ok(())
    );
    assert!(!limited
        .intelligence_rungs
        .iter()
        .any(|pair| { pair.model == "fusion" && pair.effort == "max" }));

    let overridden = assemble(
        copilot_surface(),
        &CodingAgentOffer {
            registry: &registry,
            agent_id: copilot_id(),
        },
        Some("gpt-6.2-sol=medium"),
        Some(default.clone().into()),
        None,
        None,
    );
    assert_eq!(
        overridden.pairs(),
        vec![IntelligenceRung::new("gpt-6.2-sol", "medium"), default]
    );
    for effort in ["high", "max"] {
        assert!(!served_intelligence_rung(&overridden, "fusion", effort).on);
    }
}

#[test]
fn enabling_an_estimated_catalogue_intelligence_rung_keeps_the_ladder_climbing() {
    let registry = test_coding_agent_registry();
    let surface = pi_surface();
    let ladder = assemble(
        surface.clone(),
        &CodingAgentOffer {
            registry: &registry,
            agent_id: pi_id(),
        },
        None,
        None,
        None,
        None,
    );
    let haiku = IntelligenceRung::new(HAIKU, "xhigh");
    assert!(ladder.on_position_of(&haiku).is_none());
    let next = ladder.on_with(&haiku).expect("an offered catalogue pair");
    assert!(climbs(surface.clone(), &next));
    assert!(next.contains(&haiku));

    let sol = IntelligenceRung::new("gpt-6.2-sol", "low");
    let stronger = IntelligenceRung::new(&sol.model, "medium");
    let ladder = assemble(
        surface,
        &CodingAgentOffer {
            registry: &registry,
            agent_id: pi_id(),
        },
        Some("gpt-6.2-sol=low"),
        Some(sol.clone().into()),
        None,
        None,
    );
    assert_eq!(ladder.on_with(&stronger), Some(vec![sol, stronger]));
}

#[test]
fn the_catalogue_groups_pinned_variants_without_adding_unresolved_aliases() {
    let registry = test_coding_agent_registry();
    let ladder = assemble(
        cc_surface(),
        &CodingAgentOffer {
            registry: &registry,
            agent_id: cc_id(),
        },
        Some("claude-opus-5-5[1m]=medium"),
        None,
        None,
        None,
    );
    assert!(ladder
        .intelligence_rungs
        .iter()
        .all(|row| row.model != "opus" && row.model != "opus[1m]"));
    let rows = serde_json::to_value(&ladder).unwrap();
    let pinned = rows["rungs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["model"] == "claude-opus-5-5[1m]")
        .unwrap();
    assert_eq!(pinned["model_group"], "claude-opus-5-5");
    assert_eq!(pinned["on"], true);
}

#[test]
fn copilot_fusion_intelligence_rungs_can_join_at_every_supported_effort() {
    let registry = test_coding_agent_registry();
    let surface = copilot_surface();
    let ladder = assemble(
        surface,
        &CodingAgentOffer {
            registry: &registry,
            agent_id: copilot_id(),
        },
        None,
        Some(IntelligenceRung::new("gpt-6.2-sol", "medium").into()),
        None,
        None,
    );
    let fusion: Vec<_> = ladder
        .intelligence_rungs
        .iter()
        .filter(|row| row.model == "fusion")
        .collect();
    assert_eq!(
        fusion
            .iter()
            .map(|row| row.effort.as_str())
            .collect::<Vec<_>>(),
        ["medium", "high", "max"]
    );
    assert!(fusion.iter().all(|row| !row.on && !row.is_default));
}

#[test]
fn banded_default_model_does_not_enable_unshipped_efforts() {
    let surface = codex_surface();
    let ladder = assemble(
        surface.clone(),
        &OfferAll::for_surface(&surface),
        None,
        Some(IntelligenceRung::new("gpt-6.3-astra", "max").into()),
        None,
        None,
    );
    assert!(ladder
        .check_pick(&IntelligenceRung::new("gpt-6.3-astra", "persistent"))
        .is_err());
}

#[test]
fn disabled_fusion_tiers_keep_their_position_relative_to_max() {
    let registry = test_coding_agent_registry();
    let ladder = assemble(
        copilot_surface(),
        &CodingAgentOffer {
            registry: &registry,
            agent_id: copilot_id(),
        },
        Some("fusion=max"),
        Some(IntelligenceRung::new("fusion", "max").into()),
        None,
        None,
    );
    let tiers: Vec<_> = ladder
        .intelligence_rungs
        .iter()
        .filter(|pair| pair.model == "fusion")
        .map(|pair| (pair.effort.as_str(), pair.on))
        .collect();
    assert_eq!(
        tiers,
        vec![("medium", false), ("high", false), ("max", true)]
    );
}

#[tokio::test]
async fn default_implementer_clamps_saved_effort_through_catalog_hook() {
    use lucidos_events::core::coding_agent::CodingAgent;
    use lucidos_store::core::preference_catalog::PrefSpec;
    struct ClampingCatalog {
        inner: TestLadderCatalog,
    }
    #[async_trait::async_trait]
    impl AgentLadderCatalog for ClampingCatalog {
        fn legacy_default_id(&self) -> &AgentId {
            self.inner.legacy_default_id()
        }
        fn agent_ids(&self) -> Vec<AgentId> {
            self.inner.agent_ids()
        }
        fn has_agent(&self, id: &AgentId) -> bool {
            self.inner.has_agent(id)
        }
        fn agent_id_for(&self, agent: CodingAgent) -> Option<AgentId> {
            self.inner.agent_id_for(agent)
        }
        fn display_name(&self, id: &AgentId) -> Option<&str> {
            self.inner.display_name(id)
        }
        fn surface_display_name(&self, surface: &LadderSurface) -> String {
            self.inner.surface_display_name(surface)
        }
        fn model_options(&self, id: &AgentId) -> Arc<[CcMenuOption]> {
            self.inner.model_options(id)
        }
        fn effort_vocabulary(&self, id: &AgentId) -> &'static [&'static str] {
            self.inner.effort_vocabulary(id)
        }
        fn validate_model_id(&self, id: &AgentId, value: &str) -> Result<(), String> {
            self.inner.validate_model_id(id, value)
        }
        fn validate_effort(
            &self,
            id: &AgentId,
            model: Option<&str>,
            effort: Option<&str>,
        ) -> Result<Option<String>, String> {
            if effort == Some("xhigh") {
                return Err("capped at high".into());
            }
            self.inner.validate_effort(id, model, effort)
        }
        fn clamp_default_effort(
            &self,
            _id: &AgentId,
            _model: &str,
            effort: &str,
        ) -> Option<String> {
            Some(if effort == "xhigh" { "high" } else { effort }.to_string())
        }
        fn is_model_refused(&self, id: &AgentId, model: &str) -> bool {
            self.inner.is_model_refused(id, model)
        }
        fn uses_workspace_provider_routes(&self, id: &AgentId) -> bool {
            self.inner.uses_workspace_provider_routes(id)
        }
        fn ladder_pref_key(&self, id: &AgentId) -> Option<&'static str> {
            self.inner.ladder_pref_key(id)
        }
        fn default_model_pref_key(&self, id: &AgentId) -> Option<&'static str> {
            self.inner.default_model_pref_key(id)
        }
        fn default_effort_pref_key(&self, id: &AgentId) -> Option<&'static str> {
            self.inner.default_effort_pref_key(id)
        }
        fn merged_pref_specs(&self) -> &[&'static PrefSpec] {
            self.inner.merged_pref_specs()
        }
        fn default_model_family(&self, id: &AgentId) -> Option<&str> {
            self.inner.default_model_family(id)
        }
        fn review_unavailable_reason(&self, id: &AgentId) -> Option<&str> {
            self.inner.review_unavailable_reason(id)
        }
        fn review_thread_title(&self, id: &AgentId) -> Option<String> {
            self.inner.review_thread_title(id)
        }
        async fn installed_coding_agent_ids(
            &self,
            pool: &PgPool,
            routes: &ModelRoutes,
        ) -> Vec<AgentId> {
            self.inner.installed_coding_agent_ids(pool, routes).await
        }
        async fn installed_and_usable(
            &self,
            id: &AgentId,
            pool: &PgPool,
            routes: &ModelRoutes,
        ) -> bool {
            self.inner.installed_and_usable(id, pool, routes).await
        }
    }

    let (pool, db_name) = lucidos_store::test_support::setup_test_db().await;
    let catalog = ClampingCatalog {
        inner: test_coding_agent_registry(),
    };
    let pi = CodingAgent::Pi.agent_id();
    crate::core::preferences::PreferenceStore::set_row_for_test(
        &pool,
        catalog.default_model_pref_key(&pi).unwrap(),
        "gemini-4-neon",
    )
    .await
    .unwrap();
    crate::core::preferences::PreferenceStore::set_row_for_test(
        &pool,
        catalog.default_effort_pref_key(&pi).unwrap(),
        "xhigh",
    )
    .await
    .unwrap();

    let default = default_implementer_with_registry(&pool, &catalog, &pi)
        .await
        .expect("clamped default");
    assert_eq!(default.model, "gemini-4-neon");
    assert_eq!(
        default.effort.as_deref(),
        Some("high"),
        "saved xhigh must clamp to high rather than dropping to None"
    );

    pool.close().await;
    lucidos_store::test_support::teardown_test_db(&db_name).await;
}

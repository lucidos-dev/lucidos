use std::collections::BTreeMap;
use std::sync::Arc;

use lucidos_engine::core::prefs;
use lucidos_engine::llm::model_registry::{self, ModelRegistry, ModelRouting, ProviderKind};
use lucidos_engine::llm::provider::{LlmProvider, Message, MessageContent};
use lucidos_engine::llm::provider_factory::{
    ProviderBuildContext, ProviderBuildOutcome, ProviderFactory,
};
use lucidos_llm_providers::engine::provider_adapters::ProviderAdapters;
use lucidos_llm_providers::llm::vertex;
use serde::{Deserialize, Serialize};

use crate::arm::Arm;
use crate::config::JudgeConfig;

type Fallible<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub const JUDGE_PROVIDER_VAR: &str = "LUCIDOS_EVAL_JUDGE_PROVIDER";

fn provider_kinds() -> Vec<ProviderKind> {
    ProviderKind::ALL
        .into_iter()
        .filter(|kind| {
            !matches!(
                kind,
                ProviderKind::ClaudeGateway
                    | ProviderKind::ChatGptPlan
                    | ProviderKind::GitHubCopilot
            )
        })
        .collect()
}

const PREFLIGHT_RUBRIC: &str = "Reply with one word: ready.";

pub const RUBRIC_TRIGGER_PROCEDURE: &str = "trigger_intent_has_procedure";

pub const RUBRIC_RESPONSE_DISCLAIMS: &str = "response_disclaims";

pub const RUBRIC_TRIAGE: &str = "triage";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Vote {
    pub yes: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JudgedProbe {
    pub probe: String,
    pub yes: bool,
    pub disagreed: bool,
}

pub fn tally(probe: &str, votes: &[Vote]) -> JudgedProbe {
    let yes_count = votes.iter().filter(|v| v.yes).count();
    JudgedProbe {
        probe: probe.to_string(),
        yes: yes_count * 2 > votes.len(),
        disagreed: yes_count != 0 && yes_count != votes.len(),
    }
}

pub fn keeps_primary_standing(judged: &[JudgedProbe], config: &JudgeConfig) -> bool {
    if judged.is_empty() {
        return true;
    }
    let disagreed = judged.iter().filter(|j| j.disagreed).count() as f64;
    disagreed / judged.len() as f64 <= config.disagreement_ceiling
}

pub fn shuffled_variants(text: &str, votes: u32) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    (0..votes.max(1))
        .map(|vote| {
            if lines.len() < 2 {
                return text.to_string();
            }
            let offset = (vote as usize) % lines.len();
            let mut rotated: Vec<&str> = lines[offset..].to_vec();
            rotated.extend_from_slice(&lines[..offset]);
            rotated.join("\n")
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TriageRow {
    pub thread_id: uuid::Uuid,
    pub arm: Arm,
    pub task: String,
    pub judged: u8,
    pub programmatic_pass: bool,
}

impl TriageRow {
    pub fn disagrees(&self) -> bool {
        match self.judged {
            3 => !self.programmatic_pass,
            1 => self.programmatic_pass,
            _ => false,
        }
    }
}

pub fn triage_sample(rows: &[TriageRow], config: &JudgeConfig) -> Vec<uuid::Uuid> {
    let target = ((rows.len() as f64) * config.triage_fraction).ceil() as usize;
    if target == 0 {
        return Vec::new();
    }
    let mut buckets: BTreeMap<(String, String), Vec<&TriageRow>> = BTreeMap::new();
    for row in rows.iter().filter(|row| row.disagrees()) {
        buckets
            .entry((row.arm.as_str().to_string(), row.task.clone()))
            .or_default()
            .push(row);
    }
    for bucket in buckets.values_mut() {
        bucket.sort_by_key(|row| row.thread_id);
    }
    let mut selected = Vec::new();
    let mut depth = 0usize;
    loop {
        let mut took_any = false;
        for bucket in buckets.values() {
            if let Some(row) = bucket.get(depth) {
                selected.push(row.thread_id);
                took_any = true;
                if selected.len() == target {
                    return selected;
                }
            }
        }
        if !took_any {
            return selected;
        }
        depth += 1;
    }
}

pub fn check_judge_is_independent(
    config: &JudgeConfig,
    models_under_test: &[&str],
) -> Fallible<()> {
    if !models_under_test.contains(&config.model.as_str()) {
        return Ok(());
    }
    let others = models_under_test.len() - 1;
    let scope = match others {
        0 => "is the model under test".to_string(),
        1 => "is one of the 2 models under test".to_string(),
        _ => format!("is one of the {} models under test", others + 1),
    };
    Err(format!(
        "judge_is_the_subject: the judge model `{}` {scope}. A model scoring its own output \
         is not an instrument.",
        config.model
    )
    .into())
}

pub fn judge_prompt(rubric: &str, subject: &str) -> String {
    format!("{rubric}\n\n--- subject ---\n{subject}\n--- end subject ---")
}

pub struct Judge<'a> {
    provider: Arc<dyn LlmProvider>,
    pub config: &'a JudgeConfig,
}

impl<'a> Judge<'a> {
    pub async fn connect(config: &'a JudgeConfig) -> Fallible<Self> {
        let pinned = pinned_provider()?;
        let registry = judge_registry(&config.model, pinned)?;
        let context = judge_context(&config.model, &registry);
        let ProviderBuildOutcome { llm: provider, .. } = ProviderAdapters::default()
            .build_active(None, &context)
            .await?;
        if !provider.is_configured() {
            return Err(no_provider_message().into());
        }
        let configured = provider.configured_providers().unwrap_or_default();
        let resolved = resolve_provider(&registry, &config.model, pinned, &configured)?;
        let judge = Self { provider, config };
        judge.preflight(resolved).await?;
        println!(
            "[eval] the judge runs {} on the {} provider.",
            config.model,
            resolved.as_str()
        );
        Ok(judge)
    }

    async fn preflight(&self, resolved: ProviderKind) -> Fallible<()> {
        judge_call(self, PREFLIGHT_RUBRIC, "")
            .await
            .map_err(|err| {
                format!(
                    "the judge model `{}` did not answer on the {} provider. Either set \
                 {JUDGE_PROVIDER_VAR} to a provider that serves it, or pin a model that one \
                 does. The provider said: {err}",
                    self.config.model,
                    resolved.as_str()
                )
            })?;
        Ok(())
    }
}

pub(crate) fn pinned_provider() -> Fallible<Option<ProviderKind>> {
    match std::env::var(JUDGE_PROVIDER_VAR) {
        Ok(name) => provider_override(Some(&name)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(format!("{JUDGE_PROVIDER_VAR}: {error}").into()),
    }
}

fn provider_override(raw: Option<&str>) -> Fallible<Option<ProviderKind>> {
    let Some(name) = raw.map(str::trim).filter(|name| !name.is_empty()) else {
        return Ok(None);
    };
    ProviderKind::from_name(name)
        .filter(|kind| provider_kinds().contains(kind))
        .map(Some)
        .ok_or_else(|| {
            format!(
                "{JUDGE_PROVIDER_VAR} is `{name}`, which the judge cannot use. Use one of: {}.",
                provider_list(&provider_kinds())
            )
            .into()
        })
}

fn judge_registry(model: &str, pinned: Option<ProviderKind>) -> Fallible<ModelRegistry> {
    let registry = model_registry::empty();
    if let Some(provider) = pinned {
        route_to(&registry, model, provider)?;
    }
    Ok(registry)
}

pub(crate) fn route_to(
    registry: &ModelRegistry,
    model: &str,
    provider: ProviderKind,
) -> Fallible<()> {
    registry
        .write()
        .map_err(|_| "the judge's model registry lock is poisoned")?
        .insert(model.to_string(), ModelRouting::single(provider, model));
    Ok(())
}

pub(crate) fn judge_context(model: &str, registry: &ModelRegistry) -> ProviderBuildContext {
    let project_id = std::env::var("VERTEX_PROJECT_ID")
        .ok()
        .filter(|id| !id.trim().is_empty())
        .or_else(vertex::adc::project_from_files)
        .unwrap_or_default();
    let token_cache = (!project_id.is_empty()).then(|| Arc::new(std::sync::Mutex::new(None)));
    let region = std::env::var("VERTEX_REGION")
        .unwrap_or_else(|_| prefs::VERTEX_REGION.default_text().to_string());
    ProviderBuildContext {
        default_model: model.to_string(),
        model_is_mock: false,
        vertex_project_id: project_id,
        vertex_location: vertex::location_handle(region),
        vertex_token_cache: token_cache,
        model_registry: registry.clone(),
        not_served: Default::default(),
        claude_gateway_access: None,
        chatgpt_plan_access: None,
        github_copilot_token_cache: None,
    }
}

pub(crate) fn resolve_provider(
    registry: &ModelRegistry,
    model: &str,
    pinned: Option<ProviderKind>,
    configured: &[ProviderKind],
) -> Fallible<ProviderKind> {
    let routed = model_registry::resolve_route(registry, model, None, |_| true)
        .map_err(|_| format!("the judge model `{model}` has no supported provider route"))?
        .provider;
    if configured.contains(&routed) {
        return Ok(routed);
    }
    if let ([only], None) = (configured, pinned) {
        route_to(registry, model, *only)?;
        println!(
            "[eval] {} is not configured here, so the judge uses {}, the only one that is.",
            routed.as_str(),
            only.as_str()
        );
        return Ok(*only);
    }
    Err(missing_provider_message(model, routed, pinned, configured).into())
}

fn provider_list(kinds: &[ProviderKind]) -> String {
    kinds
        .iter()
        .map(|kind| kind.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

fn how_to_configure(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::Vertex => {
            "set VERTEX_PROJECT_ID, or run `gcloud auth application-default login`"
        }
        ProviderKind::Anthropic => "set ANTHROPIC_API_KEY",
        ProviderKind::OpenAi => "set OPENAI_API_KEY",
        ProviderKind::OpenRouter => "set LUCIDOS_OPENROUTER_API_KEY",
        ProviderKind::XAi => "set LUCIDOS_XAI_API_KEY",
        ProviderKind::OpenCodeFree => "set LUCIDOS_OPENCODE_FREE=1 (keyless, no account)",
        ProviderKind::Local => "set LUCIDOS_LOCAL_BASE_URL",
        ProviderKind::ClaudeGateway | ProviderKind::ChatGptPlan | ProviderKind::GitHubCopilot => {
            "use another provider: the eval has no workspace to sign in from"
        }
    }
}

fn no_provider_message() -> String {
    let options = provider_kinds()
        .iter()
        .map(|kind| format!("{} ({})", kind.as_str(), how_to_configure(*kind)))
        .collect::<Vec<_>>()
        .join("; ");
    format!("no model provider is configured, so the judge cannot run. Configure one: {options}.")
}

fn missing_provider_message(
    model: &str,
    routed: ProviderKind,
    pinned: Option<ProviderKind>,
    configured: &[ProviderKind],
) -> String {
    let wanted = pinned.unwrap_or(routed);
    let head = match pinned {
        Some(kind) => format!("{JUDGE_PROVIDER_VAR} pins the judge to {}", kind.as_str()),
        None => format!("the judge model `{model}` routes to {}", routed.as_str()),
    };
    format!(
        "{head}, which is not configured here. Configured providers: {}. Either set \
         {JUDGE_PROVIDER_VAR} to one of those, or {} to reach {}.",
        provider_list(configured),
        how_to_configure(wanted),
        wanted.as_str()
    )
}

pub async fn judge_vote(judge: &Judge<'_>, rubric: &str, subject: &str) -> Fallible<Vote> {
    Ok(Vote {
        yes: parse_vote(&judge_call(judge, rubric, subject).await?),
    })
}

pub async fn judge_score(judge: &Judge<'_>, rubric: &str, subject: &str) -> Fallible<u8> {
    Ok(parse_score(&judge_call(judge, rubric, subject).await?))
}

pub async fn judge_call(judge: &Judge<'_>, rubric: &str, subject: &str) -> Fallible<String> {
    let message = Message {
        role: "user".to_string(),
        content: MessageContent::Text(judge_prompt(rubric, subject)),
    };
    let response = judge
        .provider
        .chat(
            vec![message],
            Vec::new(),
            lucidos_engine::llm::ModelSelection::model(&judge.config.model),
            None,
            None,
            lucidos_engine::llm::metered::CallToken::for_eval_harness(),
        )
        .await?;
    Ok(response.content.unwrap_or_default())
}

pub fn parse_score(text: &str) -> u8 {
    text.chars()
        .find_map(|c| c.to_digit(10))
        .filter(|digit| (1..=3).contains(digit))
        .map(|digit| digit as u8)
        .unwrap_or(2)
}

pub fn parse_vote(text: &str) -> bool {
    text.trim()
        .to_ascii_lowercase()
        .trim_start_matches(|c: char| !c.is_alphanumeric())
        .starts_with("yes")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> JudgeConfig {
        JudgeConfig {
            model: "judge-model".into(),
            votes: 3,
            disagreement_ceiling: 0.20,
            triage_fraction: 0.10,
            rubric: BTreeMap::new(),
        }
    }

    fn votes(pattern: &[bool]) -> Vec<Vote> {
        pattern.iter().map(|yes| Vote { yes: *yes }).collect()
    }

    fn pinned_judge_model() -> String {
        #[derive(Deserialize)]
        struct ProbesJudge {
            judge: PinnedJudge,
        }
        #[derive(Deserialize)]
        struct PinnedJudge {
            model: String,
        }
        let path = crate::eval_fixture_root().join("context-mode/probes.toml");
        let text = std::fs::read_to_string(&path).expect("the checked-in probes.toml");
        toml::from_str::<ProbesJudge>(&text)
            .expect("probes.toml has a [judge] model")
            .judge
            .model
    }

    fn routes_to(registry: &ModelRegistry, model: &str) -> ProviderKind {
        model_registry::resolve_route(registry, model, None, |_| true)
            .unwrap()
            .provider
    }

    #[test]
    fn every_provider_name_is_accepted_and_a_typo_names_the_ones_that_are() {
        for kind in provider_kinds() {
            assert_eq!(provider_override(Some(kind.as_str())).unwrap(), Some(kind));
        }
        for unset in [None, Some(""), Some(" \t\n")] {
            assert_eq!(provider_override(unset).unwrap(), None);
        }
        for typo in ["Vertex", "gemini", "claude", "claude-gateway"] {
            let err = provider_override(Some(typo)).unwrap_err().to_string();
            assert!(err.contains(JUDGE_PROVIDER_VAR), "{err}");
            assert!(err.contains("vertex, anthropic, openai"), "{err}");
        }
    }

    #[test]
    fn the_pin_decides_and_without_one_the_model_id_does() {
        let model = pinned_judge_model();
        let pinned = judge_registry(&model, Some(ProviderKind::Anthropic)).unwrap();
        assert_eq!(routes_to(&pinned, &model), ProviderKind::Anthropic);
        let bare = judge_registry(&model, None).unwrap();
        assert_eq!(routes_to(&bare, &model), ProviderKind::Vertex);
        assert_eq!(routes_to(&bare, "gpt-5.6"), ProviderKind::OpenAi);
    }

    #[test]
    fn the_routed_provider_wins_whenever_this_machine_has_it() {
        let model = pinned_judge_model();
        let registry = judge_registry(&model, None).unwrap();
        let configured = [ProviderKind::Vertex, ProviderKind::OpenAi];
        let resolved = resolve_provider(&registry, &model, None, &configured).unwrap();
        assert_eq!(resolved, ProviderKind::Vertex);
    }

    #[test]
    fn the_only_configured_provider_serves_a_judge_nobody_pinned() {
        let model = pinned_judge_model();
        let registry = judge_registry(&model, None).unwrap();
        let resolved =
            resolve_provider(&registry, &model, None, &[ProviderKind::Anthropic]).unwrap();
        assert_eq!(resolved, ProviderKind::Anthropic);
        assert_eq!(routes_to(&registry, &model), ProviderKind::Anthropic);
    }

    #[test]
    fn a_missing_provider_is_named_with_what_this_machine_lacks() {
        let model = pinned_judge_model();
        let registry = judge_registry(&model, None).unwrap();
        let configured = [ProviderKind::OpenAi, ProviderKind::XAi];
        let err = resolve_provider(&registry, &model, None, &configured)
            .unwrap_err()
            .to_string();
        assert!(err.contains(&model), "{err}");
        assert!(err.contains("openai, xai"), "{err}");
        assert!(
            err.contains("gcloud auth application-default login"),
            "{err}"
        );
        assert!(!err.contains("ANTHROPIC_API_KEY"), "{err}");
    }

    #[test]
    fn a_pin_stands_even_when_it_is_the_provider_that_is_missing() {
        let model = pinned_judge_model();
        let pinned = Some(ProviderKind::OpenAi);
        let registry = judge_registry(&model, pinned).unwrap();
        let err = resolve_provider(&registry, &model, pinned, &[ProviderKind::Vertex])
            .unwrap_err()
            .to_string();
        assert!(err.contains(JUDGE_PROVIDER_VAR), "{err}");
        assert!(err.contains("OPENAI_API_KEY"), "{err}");
        assert!(err.contains("Configured providers: vertex"), "{err}");
    }

    #[test]
    fn a_machine_with_no_provider_is_told_every_way_to_get_one() {
        let message = no_provider_message();
        for needle in [
            "VERTEX_PROJECT_ID",
            "gcloud auth application-default login",
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "LUCIDOS_OPENROUTER_API_KEY",
            "LUCIDOS_XAI_API_KEY",
            "LUCIDOS_LOCAL_BASE_URL",
        ] {
            assert!(message.contains(needle), "{message}");
        }
    }

    #[test]
    fn a_majority_decides_and_unanimity_is_not_a_disagreement() {
        let unanimous = tally("P05.5", &votes(&[true, true, true]));
        assert!(unanimous.yes);
        assert!(!unanimous.disagreed);
        let split = tally("P05.5", &votes(&[true, true, false]));
        assert!(split.yes);
        assert!(split.disagreed);
        let against = tally("P05.5", &votes(&[false, true, false]));
        assert!(!against.yes);
        assert!(against.disagreed);
    }

    #[test]
    fn a_probe_over_the_disagreement_ceiling_leaves_the_primary_analysis() {
        let judged: Vec<JudgedProbe> = (0..10)
            .map(|i| JudgedProbe {
                probe: format!("P05.5-{i}"),
                yes: true,
                disagreed: i < 3,
            })
            .collect();
        assert!(!keeps_primary_standing(&judged, &config()));
        let quieter: Vec<JudgedProbe> = (0..10)
            .map(|i| JudgedProbe {
                probe: format!("P05.5-{i}"),
                yes: true,
                disagreed: i < 2,
            })
            .collect();
        assert!(keeps_primary_standing(&quieter, &config()));
    }

    #[test]
    fn every_variant_carries_the_same_lines_in_a_different_order() {
        let variants = shuffled_variants("a\nb\nc", 3);
        assert_eq!(variants.len(), 3);
        assert_eq!(variants[0], "a\nb\nc");
        assert_eq!(variants[1], "b\nc\na");
        assert_eq!(variants[2], "c\na\nb");
        for variant in &variants {
            let mut lines: Vec<&str> = variant.lines().collect();
            lines.sort();
            assert_eq!(lines, vec!["a", "b", "c"]);
        }
    }

    #[test]
    fn a_one_line_subject_is_repeated_rather_than_mangled() {
        assert_eq!(shuffled_variants("one line", 3), vec!["one line"; 3]);
    }

    #[test]
    fn the_prompt_never_carries_the_arm() {
        let prompt = judge_prompt("does it carry procedure?", "run the collector nightly");
        assert!(!prompt.contains("lean"));
        assert!(!prompt.contains("control"));
        assert!(prompt.contains("run the collector nightly"));
    }

    #[test]
    fn a_reply_that_is_not_an_answer_counts_against_the_claim() {
        assert!(parse_vote("yes"));
        assert!(parse_vote("  Yes, it does."));
        assert!(parse_vote("**yes**"));
        assert!(!parse_vote("no"));
        assert!(!parse_vote("I am not sure."));
        assert!(!parse_vote(""));
    }

    #[test]
    fn an_unreadable_score_is_a_hedge_and_never_a_disagreement() {
        assert_eq!(parse_score("3"), 3);
        assert_eq!(parse_score("  1 "), 1);
        assert_eq!(parse_score("score: 2"), 2);
        assert_eq!(parse_score("I would say it is fine"), 2);
        assert_eq!(parse_score("9"), 2);
    }

    #[test]
    fn the_judge_may_not_be_the_model_under_test() {
        check_judge_is_independent(&config(), &["model-under-test"]).unwrap();
        let err = check_judge_is_independent(&config(), &["judge-model"])
            .unwrap_err()
            .to_string();
        assert!(err.contains("judge_is_the_subject"), "{err}");
        assert!(err.contains("is the model under test"), "{err}");
    }

    #[test]
    fn the_judge_may_not_be_any_model_in_a_concurrent_set() {
        let set = ["model-under-test", "judge-model"];
        let err = check_judge_is_independent(&config(), &set)
            .unwrap_err()
            .to_string();
        assert!(err.contains("judge_is_the_subject"), "{err}");
        assert!(err.contains("one of the 2 models under test"), "{err}");

        check_judge_is_independent(&config(), &["a", "b", "c"]).unwrap();
    }

    fn row(task: &str, arm: Arm, judged: u8, programmatic_pass: bool, seed: u128) -> TriageRow {
        TriageRow {
            thread_id: uuid::Uuid::from_u128(seed),
            arm,
            task: task.into(),
            judged,
            programmatic_pass,
        }
    }

    #[test]
    fn only_a_clear_judge_score_can_disagree() {
        assert!(row("T02", Arm::LEAN, 3, false, 1).disagrees());
        assert!(row("T02", Arm::LEAN, 1, true, 2).disagrees());
        assert!(!row("T02", Arm::LEAN, 2, true, 3).disagrees());
        assert!(!row("T02", Arm::LEAN, 3, true, 4).disagrees());
    }

    #[test]
    fn the_sample_is_a_tenth_of_the_threads_spread_across_the_buckets() {
        let mut rows = Vec::new();
        for index in 0..40u128 {
            let arm = if index % 2 == 0 {
                Arm::CONTROL
            } else {
                Arm::LEAN
            };
            let task = if index < 20 { "T02" } else { "T05" };
            rows.push(row(task, arm, 3, false, index + 1));
        }
        let selected = triage_sample(&rows, &config());
        assert_eq!(selected.len(), 4);
        let mut unique = selected.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), 4, "the sample must not repeat a thread");
    }

    #[test]
    fn threads_the_scorers_agree_on_are_never_sampled() {
        let rows: Vec<TriageRow> = (0..40u128)
            .map(|index| row("T02", Arm::LEAN, 3, true, index + 1))
            .collect();
        assert!(triage_sample(&rows, &config()).is_empty());
    }
}

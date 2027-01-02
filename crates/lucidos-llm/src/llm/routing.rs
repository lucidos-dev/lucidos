use crate::llm::model_registry::{
    default_effort, no_supported_route_message, reaches, resolve_generation, resolve_route,
    vision_flag, Generation, ModelRegistry, ProviderKind, RouteEntry, Unconfigured,
};
use crate::llm::not_served::{GenerationStepRefused, ModelNotServed, NotServedLedger};
use crate::llm::provider::{
    forward, replace_image_blocks, LlmProvider, LlmResponse, Message, MessageContent,
    ModelSelection, SharedCallback, TokenCallback, ToolDefinition,
};
use crate::llm::reasoning::clamp_effort;
use crate::llm::served_model::served_as_sent;
use async_trait::async_trait;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Default)]
pub struct RoutingBackends {
    pub vertex: Option<Arc<dyn LlmProvider>>,
    pub openai: Option<Arc<dyn LlmProvider>>,
    pub anthropic: Option<Arc<dyn LlmProvider>>,
    pub openrouter: Option<Arc<dyn LlmProvider>>,
    pub xai: Option<Arc<dyn LlmProvider>>,
    pub opencode_free: Option<Arc<dyn LlmProvider>>,
    pub local: Option<Arc<dyn LlmProvider>>,
    pub claude_gateway: Option<Arc<dyn LlmProvider>>,
    pub chatgpt_plan: Option<Arc<dyn LlmProvider>>,
    pub github_copilot: Option<Arc<dyn LlmProvider>>,
}

pub struct RoutingProvider {
    backends: RoutingBackends,
    registry: ModelRegistry,
    default_model: String,
    not_served: NotServedLedger,
}

impl RoutingProvider {
    pub fn new(backends: RoutingBackends, registry: ModelRegistry, default_model: String) -> Self {
        Self {
            backends,
            registry,
            default_model,
            not_served: NotServedLedger::default(),
        }
    }

    /// INVARIANT: Route around the not-found answers in `ledger`, and record new ones
    /// there. A shared ledger outlives this router, so a rebuild keeps it.
    pub fn observing(mut self, ledger: NotServedLedger) -> Self {
        self.not_served = ledger;
        self
    }

    fn backend(&self, kind: ProviderKind) -> Option<&dyn LlmProvider> {
        match kind {
            ProviderKind::Vertex => self.backends.vertex.as_deref(),
            ProviderKind::Anthropic => self.backends.anthropic.as_deref(),
            ProviderKind::OpenAi => self.backends.openai.as_deref(),
            ProviderKind::OpenRouter => self.backends.openrouter.as_deref(),
            ProviderKind::XAi => self.backends.xai.as_deref(),
            ProviderKind::OpenCodeFree => self.backends.opencode_free.as_deref(),
            ProviderKind::Local => self.backends.local.as_deref(),
            ProviderKind::ClaudeGateway => self.backends.claude_gateway.as_deref(),
            ProviderKind::ChatGptPlan => self.backends.chatgpt_plan.as_deref(),
            ProviderKind::GitHubCopilot => self.backends.github_copilot.as_deref(),
        }
    }

    fn is_configured(&self, kind: ProviderKind) -> bool {
        self.backend(kind).is_some()
    }

    /// INVARIANT: Snap a reasoning effort onto the closest tier the route's backend
    /// actually supports.
    ///
    /// **This is the chokepoint** for effort clamping. The registry route
    /// supplies both the backend and wire model before a call is sent. It
    /// covers every producer of an effort at once, the chat picker, a trigger's
    /// pinned effort, the `preferences` tool, the HTTP API, and a per-thread
    /// value remembered from a model the thread no longer runs on.
    ///
    /// It reads the ROUTE, so a model served by two backends is clamped against
    /// the one the turn will actually reach.
    ///
    /// No effort runs `model` at its *default effort*, so every caller follows
    /// one rule. A model with none sends none, and its provider decides.
    #[doc(hidden)]
    pub fn effort_for_route<'a>(
        &self,
        model: &str,
        route: &RouteEntry,
        effort: Option<&'a str>,
    ) -> Option<&'a str> {
        let effort = effort.or_else(|| default_effort(&self.registry, model))?;
        let model = route.wire_id.as_str();
        let Some(clamped) = clamp_effort(effort, route.provider, model) else {
            // INVARIANT: Not one of our tiers at all, so there is nothing to snap it onto.
            // Send no effort and let the provider default apply, rather than
            // guessing a tier a typo would then be billed for.
            crate::log_legacy!(
                "[Routing] dropping unrecognised reasoning effort '{}' for '{}'; provider default applies",
                effort,
                model
            );
            return None;
        };
        if clamped != effort {
            crate::log_legacy!(
                "[Routing] reasoning effort '{}' is unavailable on '{}'; using closest supported '{}'",
                effort,
                model,
                clamped
            );
        }
        Some(clamped)
    }

    fn messages_for_model(&self, model: &str, mut messages: Vec<Message>) -> Vec<Message> {
        if vision_flag(&self.registry, model) != Some(false) {
            return messages;
        }
        let note = || {
            format!(
                "[Image not sent: {model} does not read images. Turn on its vision flag in Settings → Models to send images.]"
            )
        };
        let withheld: usize = messages
            .iter_mut()
            .filter_map(|message| match &mut message.content {
                MessageContent::Blocks(blocks) => Some(blocks),
                MessageContent::Text(_) => None,
            })
            .map(|blocks| replace_image_blocks(blocks, note))
            .sum();
        if withheld > 0 {
            crate::log_legacy!(
                "[Routing] '{model}' does not read images; withheld {withheld} base64 bytes of images"
            );
        }
        messages
    }

    /// INVARIANT: Resolve which backend serves `model` and what id to send it, or say what
    /// the user has to configure.
    ///
    /// `chosen` is the turn's own provider pick, which outranks the row's
    /// stored one. Either is honoured or refused, never substituted: a turn
    /// pinned to a parked backend errors rather than leaving for another vendor.
    #[doc(hidden)]
    pub fn route_for(
        &self,
        model: &str,
        chosen: Option<ProviderKind>,
    ) -> Result<RouteEntry, Box<dyn std::error::Error + Send + Sync>> {
        resolve_route(&self.registry, model, chosen, |kind| {
            self.is_configured(kind)
        })
        .map_err(|error| match error {
            Unconfigured::Provider(kind) => unconfigured_message(kind).into(),
            Unconfigured::NoSupportedRoute => no_supported_route_message(model).into(),
        })
    }
}

struct Resolved {
    model: String,
    generation: Generation,
    route: RouteEntry,
}

impl RoutingProvider {
    fn resolve(&self, selection: &ModelSelection<'_>) -> Result<Resolved, BoxError> {
        self.resolve_refusing(selection, None)
    }

    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn model_and_route_for_test(
        &self,
        selection: &ModelSelection<'_>,
    ) -> Result<(String, RouteEntry), BoxError> {
        self.resolve(selection)
            .map(|resolved| (resolved.model, resolved.route))
    }

    fn resolve_refusing(
        &self,
        selection: &ModelSelection<'_>,
        also_refused: Option<(ProviderKind, &str)>,
    ) -> Result<Resolved, BoxError> {
        let named = selection.model.unwrap_or(&self.default_model);
        let refused = |provider, model: &str| {
            also_refused == Some((provider, model)) || self.not_served.refused(provider, model)
        };
        let resolved = resolve_generation(&self.registry, named, selection.generation_rule, |m| {
            reaches(
                &self.registry,
                m,
                selection.provider,
                |kind| self.is_configured(kind),
                refused,
            )
        });
        let route = self.route_for(&resolved.model, selection.provider)?;
        Ok(Resolved {
            model: resolved.model,
            generation: resolved.generation,
            route,
        })
    }

    fn log_generation(named: &str, resolved: &Resolved) {
        let model = &resolved.model;
        match &resolved.generation {
            Generation::Named => {}
            Generation::Successor => {
                crate::log_legacy!("[Routing] '{named}' is retired; sending its successor '{model}'")
            }
            Generation::Predecessor => crate::log_legacy!(
                "[Routing] nothing from '{named}' on is reachable; sending the earlier '{model}'"
            ),
            Generation::Held { successor } => crate::log_legacy!(
                "[Routing] '{named}' is retired, but '{successor}' is not reachable; keeping '{named}'"
            ),
        }
    }

    async fn send(
        &self,
        resolved: &Resolved,
        (messages, tools): (Vec<Message>, Vec<ToolDefinition>),
        selection: &ModelSelection<'_>,
        system_prompt: Option<&str>,
        on_token: Option<TokenCallback>,
        call: crate::llm::metered::CallToken,
    ) -> Result<LlmResponse, BoxError> {
        let Resolved { model, route, .. } = resolved;
        crate::llm::metered::check_provider(route.provider).await?;
        let provider = self
            .backend(route.provider)
            .ok_or_else(|| unconfigured_message(route.provider))?;
        let leaf = ModelSelection::model(&route.wire_id)
            .with_effort(self.effort_for_route(model, route, selection.reasoning_effort))
            .with_attempt_timeout(selection.attempt_timeout)
            .with_forced_tool(selection.forced_tool)
            .with_service_tier(selection.service_tier)
            .with_cache_mode(selection.cache_mode)
            .with_cache_affinity(selection.cache_affinity);
        let messages = self.messages_for_model(model, messages);
        crate::llm::call_trace::routed_to(route.provider);
        let outcome = provider
            .chat(messages, tools, leaf, system_prompt, on_token, call)
            .await;
        outcome.map_err(|err| self.record_refusal(err, route.provider, model))
    }

    fn record_refusal(&self, err: BoxError, provider: ProviderKind, model: &str) -> BoxError {
        match err.downcast::<ModelNotServed>() {
            Ok(refusal) => {
                self.not_served.mark(provider, model);
                Box::new(refusal.refused_by(provider, model))
            }
            Err(other) => other,
        }
    }
}

/// INVARIANT: What the user has to set up for `kind` to serve a turn.
///
/// The Vertex project id is an ALREADY-RESOLVED value. It comes from
/// `VERTEX_PROJECT_ID`, then the ADC `quota_project_id` or gcloud config file,
/// then a `gcloud config` subprocess. Naming only the env var would send a user
/// who authenticated with ADC to fix the wrong thing.
#[doc(hidden)]
pub fn unconfigured_message(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::Vertex => "Vertex AI model requested but no Google Cloud project is configured (set VERTEX_PROJECT_ID or run `gcloud auth application-default login`)",
        ProviderKind::Anthropic => concat!("Anthropic model requested but no Anthropic credential is configured (", providers_settings!(), ") and ANTHROPIC_API_KEY is not set"),
        ProviderKind::OpenAi => concat!("OpenAI model requested but no OpenAI credential is configured (", providers_settings!(), ") and OPENAI_API_KEY is not set"),
        ProviderKind::OpenRouter => concat!("OpenRouter model requested but no OpenRouter credential is configured (", providers_settings!(), ") and LUCIDOS_OPENROUTER_API_KEY is not set"),
        ProviderKind::XAi => concat!("xAI model requested but no xAI credential is configured (", providers_settings!(), ") and LUCIDOS_XAI_API_KEY is not set"),
        ProviderKind::OpenCodeFree => concat!("Free model requested but the keyless OpenCode Free tier is turned off (", providers_settings!(), ")"),
        ProviderKind::Local => concat!("Local model requested but the local OpenAI-compatible provider is not configured (", providers_settings!(), ")"),
        ProviderKind::ClaudeGateway => concat!("Claude gateway model requested but Lucidos is not signed in to a Claude gateway (", providers_settings!(), ")"),
        ProviderKind::ChatGptPlan => concat!("ChatGPT plan model requested but Lucidos is not signed in with ChatGPT (", providers_settings!(), ")"),
        ProviderKind::GitHubCopilot => concat!("GitHub Copilot model requested but Lucidos is not signed in with GitHub Copilot (", providers_settings!(), ")"),
    }
}

#[async_trait]
impl LlmProvider for RoutingProvider {
    async fn route_available(
        &self,
        provider: crate::llm::ProviderKind,
        model: &str,
        wire_id: &str,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        let Some(backend) = self.backend(provider) else {
            return Ok(false);
        };
        if self.not_served.refused(provider, model) {
            return Ok(false);
        }
        backend.route_available(provider, model, wire_id).await
    }

    fn resolved_provider_kind(
        &self,
        selection: &ModelSelection<'_>,
    ) -> Result<Option<crate::llm::ProviderKind>, Box<dyn std::error::Error + Send + Sync>> {
        Ok(Some(self.resolve(selection)?.route.provider))
    }

    async fn chat(
        &self,
        messages: Vec<Message>,
        tools: Vec<ToolDefinition>,
        selection: ModelSelection<'_>,
        system_prompt: Option<&str>,
        on_token: Option<TokenCallback>,
        call: crate::llm::metered::CallToken,
    ) -> Result<LlmResponse, BoxError> {
        let named = selection.model.unwrap_or(&self.default_model);
        let first = self.resolve(&selection)?;
        if let Some(pinned) = selection.pinned_model.filter(|pin| *pin != first.model) {
            return Err(Box::new(GenerationStepRefused {
                pinned: pinned.to_string(),
                next: first.model,
            }));
        }
        Self::log_generation(named, &first);
        let retry_on = self
            .resolve_refusing(&selection, Some((first.route.provider, &first.model)))
            .ok()
            .filter(|next| next.model != first.model);
        let kept = retry_on.as_ref().map(|_| (messages.clone(), tools.clone()));
        let streamed = Arc::new(AtomicBool::new(false));
        let shared: Option<SharedCallback> = on_token.map(|cb| {
            let streamed = streamed.clone();
            Arc::new(move |token: &str| {
                streamed.store(true, Ordering::SeqCst);
                cb(token)
            }) as SharedCallback
        });
        let outcome = self
            .send(
                &first,
                (messages, tools),
                &selection,
                system_prompt,
                forward(&shared),
                call,
            )
            .await;
        let (outcome, resolved) = match (outcome, kept) {
            (Err(err), Some(request))
                if err.is::<ModelNotServed>() && !streamed.load(Ordering::SeqCst) =>
            {
                // INVARIANT: The ledger now holds the refusal, so this resolves afresh.
                let next = self.resolve(&selection)?;
                if next.model == first.model {
                    return Err(err);
                }
                if let Some(pinned) = selection.pinned_model {
                    return Err(
                        match self.not_served.refused(next.route.provider, &next.model) {
                            true => err,
                            false => Box::new(GenerationStepRefused {
                                pinned: pinned.to_string(),
                                next: next.model,
                            }),
                        },
                    );
                }
                crate::log_legacy!(
                    "[Routing] {} does not serve '{}'; retrying once on '{}'",
                    first.route.provider.as_str(),
                    first.model,
                    next.model
                );
                let outcome = self
                    .send(
                        &next,
                        request,
                        &selection,
                        system_prompt,
                        forward(&shared),
                        call,
                    )
                    .await;
                (outcome, next)
            }
            (outcome, _) => (outcome, first),
        };
        let mut response = outcome?;
        let route = resolved.route;
        response.provider = Some(route.provider);
        if route.provider != ProviderKind::OpenRouter {
            if let Some(usage) = response.usage.as_mut() {
                usage.cache_creation_requested_ttl = None;
            }
        }
        if let Some(pair) = response.prefill.as_mut() {
            pair.routed(route.provider, &resolved.model);
        }
        if let Some(served) = response.served_model.as_deref() {
            if !served_as_sent(&route.wire_id, served) {
                crate::log_legacy!(
                    "[Routing] WARNING: sent '{}' to {}, but '{served}' served it",
                    route.wire_id,
                    route.provider.as_str()
                );
            }
        }
        Ok(response)
    }

    async fn prefill(
        &self,
        body: &crate::llm::prefill::PrefillBody,
        call: crate::llm::metered::CallToken,
    ) -> Result<LlmResponse, BoxError> {
        let kind = body
            .provider
            .ok_or_else(|| crate::llm::prefill::cannot_prefill(None))?;
        if kind == ProviderKind::GitHubCopilot {
            return Err(crate::llm::prefill::cannot_prefill(Some(kind)));
        }
        let backend = self
            .backend(kind)
            .ok_or_else(|| unconfigured_message(kind))?;
        crate::llm::call_trace::routed_to(kind);
        let mut response = backend.prefill(body, call).await?;
        response.provider = Some(kind);
        Ok(response)
    }

    fn effort_sent(&self, selection: &ModelSelection<'_>) -> Option<String> {
        match self.resolve(selection) {
            Ok(Resolved { model, route, .. }) => {
                self.effort_for_route(&model, &route, selection.reasoning_effort)
            }
            Err(_) => selection.reasoning_effort,
        }
        .map(str::to_string)
    }

    fn default_model(&self) -> &str {
        &self.default_model
    }

    fn configured_providers(&self) -> Option<Vec<ProviderKind>> {
        Some(
            ProviderKind::ALL
                .into_iter()
                .filter(|kind| self.is_configured(*kind))
                .collect(),
        )
    }

    fn not_served_ledger(&self) -> Option<NotServedLedger> {
        Some(self.not_served.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::model_registry::ModelRouting;
    use std::collections::HashMap;
    use std::sync::RwLock;

    fn router(rows: &[(&str, ProviderKind)]) -> RoutingProvider {
        let registry: ModelRegistry = Arc::new(RwLock::new(
            rows.iter()
                .map(|(id, provider)| (id.to_string(), ModelRouting::single(*provider, *id)))
                .collect::<HashMap<_, _>>(),
        ));
        RoutingProvider::new(
            RoutingBackends::default(),
            registry,
            "claude-opus-5".to_string(),
        )
    }

    impl RoutingProvider {
        fn effort_for_model<'a>(&self, model: &str, effort: Option<&'a str>) -> Option<&'a str> {
            let route = resolve_route(&self.registry, model, None, |_| true)
                .expect("every provider counts as configured here");
            self.effort_for_route(model, &route, effort)
        }
    }

    #[tokio::test]
    async fn workspace_override_preserves_provider_effort_until_restore() {
        use crate::llm::model_registry_db::reload;
        use crate::test_support::{setup_test_db, teardown_test_db};
        let (pool, db) = setup_test_db().await;
        let router = router(&[]);
        let id = "gemini-4-hydrogen";
        sqlx::query("UPDATE models SET default_effort=NULL WHERE id=$1")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        reload(&router.registry, &pool).await;
        assert_eq!(router.effort_for_model(id, None), None);
        sqlx::query(
            "UPDATE models SET default_effort=builtin_defaults->>'default_effort' WHERE id=$1",
        )
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
        reload(&router.registry, &pool).await;
        assert_eq!(router.effort_for_model(id, None), Some("high"));
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[test]
    fn effort_is_clamped_against_the_registry_provider() {
        let router = router(&[
            ("claude-opus-5", ProviderKind::Vertex),
            ("gemini-3.8-flash", ProviderKind::Vertex),
            ("gpt-5.6-sol", ProviderKind::OpenAi),
            ("gpt-5.4", ProviderKind::OpenAi),
            ("muse-glimmer:30b-mlx", ProviderKind::Local),
            ("z-ai/glm-5.2", ProviderKind::OpenRouter),
            ("grok-4.6", ProviderKind::XAi),
            ("x-ai/grok-4.6", ProviderKind::OpenRouter),
            ("x-preview-f-free", ProviderKind::OpenCodeFree),
            ("laguna-s-2.1-free", ProviderKind::OpenCodeFree),
        ]);
        for (model, expected) in [
            ("claude-opus-5", "max"),
            ("gemini-3.8-flash", "high"),
            ("gpt-5.6-sol", "max"),
            ("gpt-5.4", "xhigh"),
            ("muse-glimmer:30b-mlx", "high"),
            ("z-ai/glm-5.2", "high"),
            ("grok-4.6", "high"),
            ("x-ai/grok-4.6", "high"),
            ("x-preview-f-free", "max"),
            ("laguna-s-2.1-free", "high"),
        ] {
            assert_eq!(
                router.effort_for_model(model, Some("max")),
                Some(expected),
                "{model}"
            );
        }
    }

    #[test]
    fn a_third_party_model_never_leaves_the_chokepoint_carrying_xhigh() {
        let router = router(&[
            ("muse-glimmer:30b-mlx", ProviderKind::Local),
            ("grok-4.6", ProviderKind::XAi),
        ]);
        for model in ["muse-glimmer:30b-mlx", "grok-4.6"] {
            for effort in crate::llm::reasoning::EFFORT_LADDER {
                let sent = router.effort_for_model(model, Some(effort));
                assert_ne!(sent, Some("xhigh"), "{model} asked for {effort}");
            }
        }
    }

    #[test]
    fn a_free_model_is_hidden_and_actionable_while_the_tier_is_off() {
        let router = router(&[("laguna-s-2.1-free", ProviderKind::OpenCodeFree)]);
        assert_eq!(router.configured_providers(), Some(Vec::new()));
        let Err(err) = router.route_for("laguna-s-2.1-free", None) else {
            panic!("the tier is off, so there is no provider to route to");
        };
        let err = err.to_string();
        assert!(err.contains("OpenCode Free"), "{err}");
        assert!(err.contains(providers_settings!()), "{err}");
    }

    #[test]
    fn a_pin_to_a_gateway_not_signed_in_says_where_to_sign_in() {
        let router = router(&[("claude-opus-5-5", ProviderKind::ClaudeGateway)]);
        let Err(err) = router.route_for("claude-opus-5-5", Some(ProviderKind::ClaudeGateway))
        else {
            panic!("no gateway is configured");
        };
        let err = err.to_string();
        assert!(err.contains("not signed in to a Claude gateway"), "{err}");
        assert!(err.contains(providers_settings!()), "{err}");
    }

    #[test]
    fn an_unregistered_model_clamps_against_its_heuristic_provider() {
        let router = router(&[]);
        assert_eq!(
            router.effort_for_model("gpt-5.4", Some("max")),
            Some("xhigh")
        );
        assert_eq!(
            router.effort_for_model("claude-opus-5", Some("max")),
            Some("max")
        );
    }

    #[test]
    fn no_effort_runs_the_default_effort_or_stays_absent() {
        let router = router(&[
            ("gpt-5.4", ProviderKind::OpenAi),
            ("claude-opus-5-5", ProviderKind::Vertex),
        ]);
        router
            .registry
            .write()
            .unwrap()
            .get_mut("claude-opus-5-5")
            .unwrap()
            .default_effort = Some("medium");
        assert_eq!(router.effort_for_model("gpt-5.4", None), None);
        assert_eq!(
            router.effort_for_model("claude-opus-5-5", None),
            Some("medium")
        );
        assert_eq!(
            router.effort_for_model("claude-opus-5-5", Some("max")),
            Some("max")
        );
    }

    #[test]
    fn an_unrecognised_effort_is_dropped_not_promoted() {
        let router = router(&[("gpt-5.4", ProviderKind::OpenAi)]);
        for junk in ["", "ultra", "MAX"] {
            assert_eq!(
                router.effort_for_model("gpt-5.4", Some(junk)),
                None,
                "{junk:?}"
            );
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod lineage_stub {
    use super::*;
    use crate::llm::model_registry::ModelRouting;
    use std::collections::HashMap;
    use std::sync::RwLock;

    pub fn lineage_registry() -> ModelRegistry {
        Arc::new(RwLock::new(HashMap::from([
            (
                "old".to_string(),
                ModelRouting {
                    successor: Some("new".to_string()),
                    ..ModelRouting::single(ProviderKind::Local, "old")
                },
            ),
            (
                "new".to_string(),
                ModelRouting::single(ProviderKind::Local, "new"),
            ),
        ])))
    }
}

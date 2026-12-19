//! Band-targeted review roster resolution across installed coding-agent families.
//!
//! Each installed and servable coding-agent family selects the lowest runnable
//! rung whose estimated `coding_band` meets or exceeds the tier target,
//! skipping refused models. Uninstalled or unservable families are reported as
//! `unavailable` rather than failing the spawn.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::llm::intelligence_rungs::{intelligence_rung_model_base, rung_estimates};
use crate::llm::reasoning::supported_efforts;
use lucidos_events::core::coding_agent::{AgentId, CodingAgent};
use lucidos_events::llm::billing_provider::BillingProvider;

use super::intelligence_ladder::{
    is_refused_with_registry, load_with_registry, ChatOffer, IntelligenceLadder, IntelligenceRung,
    LadderSurface, ModelRoutes, ServedIntelligenceRung, OFF_LADDER_REASON,
};
use super::AgentLadderCatalog;

pub const CODEX_REVIEW_UNAVAILABLE: &str =
    "Codex reviews are disabled (ADR 0858). Use an OpenAI model with Pi instead.";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReviewScope {
    /// Round 1 full-branch review sized by diff risk tier.
    #[default]
    Full,
    /// Round 2+ reassessment pass over a fix delta.
    Delta,
}

/// Risk-based review panel tier (ADR 0854).
///
/// Ordered from lightest to deepest so callers may only escalate upward with
/// `floor.max(requested)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReviewTier {
    /// 1 cross-family reviewer targeting `coding_band` 24.
    Light,
    /// 2 cross-family reviewers (excluding the author) targeting `coding_band` 25.
    Standard,
    /// All servable families targeting `coding_band` 26.
    Deep,
}

impl ReviewTier {
    /// Target `coding_band` from `rung_estimates.json` for this tier.
    ///
    /// Keeps every family in band parity. Standard and Deep land Claude at 25
    /// to 26, Codex at 25 to 26, and Pi at 27 rather than Pi's band-30 `high`.
    pub const fn target_coding_band(self) -> i32 {
        match self {
            Self::Light => 24,
            Self::Standard => 25,
            Self::Deep => 26,
        }
    }

    /// Maximum reviewer count for this tier, or `None` for all servable families.
    pub const fn panel_size(self) -> Option<usize> {
        match self {
            Self::Light => Some(1),
            Self::Standard => Some(2),
            Self::Deep => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Standard => "standard",
            Self::Deep => "deep",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFamilyEntry {
    pub coding_agent: CodingAgent,
    pub agent_id: String,
    pub display_name: String,
    pub thread_title: String,
    pub model: String,
    pub effort: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnavailableReviewFamily {
    pub coding_agent: CodingAgent,
    pub agent_id: String,
    pub display_name: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewRoster {
    pub available: Vec<ReviewFamilyEntry>,
    pub unavailable: Vec<UnavailableReviewFamily>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewSlotRequest {
    pub coding_agent: CodingAgent,
    pub model: String,
    pub effort: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewAuthorCapabilities {
    pub coding_agent: Option<CodingAgent>,
    pub model: Option<String>,
    pub model_family: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewModelCapability {
    pub model: String,
    pub model_family: String,
    pub efforts: Vec<String>,
    pub route_provider: Option<String>,
    pub route_is_plan: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewHarnessCapability {
    pub coding_agent: CodingAgent,
    pub installed_and_usable: bool,
    pub review_unavailable_reason: Option<String>,
    pub native_billing_is_plan: Option<bool>,
    pub models: Vec<ReviewModelCapability>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewCapabilitiesResponse {
    pub author: Option<ReviewAuthorCapabilities>,
    pub harnesses: Vec<ReviewHarnessCapability>,
}

pub fn model_family_display_name(family: &str) -> String {
    match family {
        "anthropic" => "Anthropic".to_string(),
        "openai" => "OpenAI".to_string(),
        "google" => "Google".to_string(),
        "xai" => "xAI".to_string(),
        "fusion" => "Fusion".to_string(),
        other => {
            let mut chars = other.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            }
        }
    }
}

pub fn qualify_thread_title(base_title: &str, family_label: &str) -> String {
    if family_label.is_empty() {
        return base_title.to_string();
    }
    if let Some(prefix) = base_title.strip_suffix(')') {
        format!("{prefix} · {family_label})")
    } else {
        format!("{base_title} ({family_label})")
    }
}

/// Model-family key used to keep review panels diverse when a multi-provider
/// harness (such as Pi) has models from several vendors on its intelligence
/// ladder.
pub fn model_family(model: &str) -> String {
    let canonical = intelligence_rung_model_base(model);
    let lower = canonical.to_ascii_lowercase();
    let (prefix, bare) = match lower.split_once('/') {
        Some((p, rest)) => (Some(p), rest),
        None => (None, lower.as_str()),
    };
    if bare.starts_with("claude-")
        || matches!(bare, "opus" | "sonnet" | "haiku")
        || bare.starts_with("opus-")
        || bare.starts_with("sonnet-")
        || bare.starts_with("haiku-")
        || prefix == Some("anthropic")
    {
        return "anthropic".to_string();
    }
    if bare.starts_with("gpt-")
        || bare.starts_with("chatgpt-")
        || bare.starts_with("o1")
        || bare.starts_with("o3")
        || bare.starts_with("o4")
        || prefix == Some("openai")
    {
        return "openai".to_string();
    }
    if bare.starts_with("gemini-") || prefix == Some("google") {
        return "google".to_string();
    }
    if bare.starts_with("grok-") || prefix == Some("xai") {
        return "xai".to_string();
    }
    if let Some(p) = prefix.filter(|p| !p.is_empty()) {
        return p.to_string();
    }
    bare.split('-').next().unwrap_or(bare).to_string()
}

pub fn author_model_family(
    author: ReviewAuthor<'_>,
    registry: &dyn AgentLadderCatalog,
) -> Option<String> {
    if let Some(model) = author
        .model
        .map(str::trim)
        .filter(|m| !m.is_empty() && !m.eq_ignore_ascii_case("default"))
    {
        return Some(model_family(model));
    }
    author
        .agent
        .and_then(|agent| registry.agent_id_for(agent))
        .and_then(|id| registry.default_model_family(&id))
        .map(str::to_string)
}

fn pick_rung_from_runnable(
    runnable: &[&ServedIntelligenceRung],
    tier: ReviewTier,
) -> Option<IntelligenceRung> {
    if runnable.is_empty() {
        return None;
    }

    let estimates = rung_estimates();
    let target = tier.target_coding_band();
    let estimated: Vec<(usize, &ServedIntelligenceRung, i32)> = runnable
        .iter()
        .enumerate()
        .filter_map(|(idx, r)| {
            estimates
                .coding_band(&r.model, &r.effort)
                .map(|b| (idx, *r, b))
        })
        .collect();

    let picked = if !estimated.is_empty() {
        estimated
            .iter()
            .filter(|(_, _, band)| *band >= target)
            .min_by_key(|(idx, _, band)| (*band, *idx))
            .or_else(|| {
                estimated
                    .iter()
                    .max_by(|(a_idx, _, a_band), (b_idx, _, b_band)| {
                        a_band.cmp(b_band).then_with(|| b_idx.cmp(a_idx))
                    })
            })
            .map(|(_, rung, _)| *rung)?
    } else {
        match runnable.iter().position(|r| r.is_default) {
            Some(at) => match tier {
                ReviewTier::Light => runnable[at],
                ReviewTier::Standard | ReviewTier::Deep => {
                    runnable.get(at + 1).copied().unwrap_or(runnable[at])
                }
            },
            None => *runnable.last()?,
        }
    };

    Some(IntelligenceRung::new(&picked.model, &picked.effort))
}

/// Select a rung on `ladder` for `tier` among runnable (`on` and not refused)
/// rungs by targeting `tier.target_coding_band()` in `rung_estimates()`.
///
/// Picks the lowest runnable rung with `coding_band >= target`, breaking ties
/// by ladder order. If every estimated runnable rung sits below `target`, picks
/// the highest-band runnable rung. When no runnable rung has an estimate (for
/// example a custom local model), falls back to `default` for `Light` and
/// `default + 1` for `Standard`/`Deep`.
pub fn review_rung_for_tier(
    ladder: &IntelligenceLadder,
    tier: ReviewTier,
    refused: impl Fn(&AgentId, &str) -> bool,
) -> Option<IntelligenceRung> {
    let coding_agent = ladder.coding_agent.as_ref()?;
    let runnable: Vec<_> = ladder
        .intelligence_rungs
        .iter()
        .filter(|r| r.on && !refused(coding_agent, &r.model))
        .collect();
    pick_rung_from_runnable(&runnable, tier)
}

/// Assign rungs across selected reviewer harnesses to diversify model families.
///
/// Multi-provider harnesses (such as Pi) avoid families already claimed by peer
/// reviewers or the authoring thread whenever another family is runnable.
/// Harnesses with fewer distinct families pick first.
fn assign_panel_rungs(
    entries: &mut [ReviewFamilyEntry],
    ladders: &[IntelligenceLadder],
    tier: ReviewTier,
    author_family: Option<&str>,
    refused: &impl Fn(&AgentId, &str) -> bool,
) {
    let runnable_per_slot: Vec<Vec<&ServedIntelligenceRung>> = ladders
        .iter()
        .map(|ladder| {
            let Some(agent_id) = ladder.coding_agent.as_ref() else {
                return Vec::new();
            };
            ladder
                .intelligence_rungs
                .iter()
                .filter(|r| r.on && !refused(agent_id, &r.model))
                .collect()
        })
        .collect();

    let mut order: Vec<usize> = (0..entries.len()).collect();
    order.sort_by_key(|&idx| {
        let distinct_families: HashSet<String> = runnable_per_slot[idx]
            .iter()
            .map(|r| model_family(&r.model))
            .collect();
        (distinct_families.len(), idx)
    });

    let estimates = rung_estimates();
    let target_band = tier.target_coding_band();
    let mut taken_families: HashSet<String> = HashSet::new();
    let mut taken_models: HashSet<String> = HashSet::new();

    for idx in order {
        let runnable = &runnable_per_slot[idx];
        let unconstrained = pick_rung_from_runnable(runnable, tier);
        let min_band = unconstrained
            .as_ref()
            .and_then(|r| estimates.coding_band(&r.model, &r.effort))
            .map(|b| b.min(target_band));
        let meets_floor = |rung: &IntelligenceRung| match min_band {
            Some(floor) => estimates
                .coding_band(&rung.model, &rung.effort)
                .is_some_and(|b| b >= floor),
            None => true,
        };
        let mut chosen: Option<IntelligenceRung> = None;

        // 1. Prefer a family unused by both the panel and the author.
        if let Some(af) = author_family {
            let filtered: Vec<&ServedIntelligenceRung> = runnable
                .iter()
                .copied()
                .filter(|r| {
                    let fam = model_family(&r.model);
                    fam != af && !taken_families.contains(&fam)
                })
                .collect();
            chosen = pick_rung_from_runnable(&filtered, tier).filter(meets_floor);
        }

        // 2. Otherwise prefer a family unused by the rest of the panel.
        if chosen.is_none() && !taken_families.is_empty() {
            let filtered: Vec<&ServedIntelligenceRung> = runnable
                .iter()
                .copied()
                .filter(|r| !taken_families.contains(&model_family(&r.model)))
                .collect();
            chosen = pick_rung_from_runnable(&filtered, tier).filter(meets_floor);
        }

        // 3. Otherwise avoid duplicating an exact canonical model already picked.
        if chosen.is_none() && !taken_models.is_empty() {
            let filtered: Vec<&ServedIntelligenceRung> = runnable
                .iter()
                .copied()
                .filter(|r| !taken_models.contains(&intelligence_rung_model_base(&r.model)))
                .collect();
            chosen = pick_rung_from_runnable(&filtered, tier).filter(meets_floor);
        }

        // 4. Final fallback: keep the initial unconstrained pick.
        if let Some(rung) = chosen.or(unconstrained) {
            taken_families.insert(model_family(&rung.model));
            taken_models.insert(intelligence_rung_model_base(&rung.model));
            entries[idx].model = rung.model;
            entries[idx].effort = rung.effort;
        }
    }
}

/// Select reviewer families for the default tier limits.
///
/// On a 3-family host:
/// - `Light` picks 1 cross-family reviewer.
/// - `Standard` picks 2 cross-family reviewers, excluding `parent_agent`.
/// - `Deep` keeps all servable families.
///
/// On 1- or 2-family hosts, fills up to the tier's panel size with remaining
/// servable families so review stays available everywhere.
pub fn select_families_for_tier(
    available: Vec<ReviewFamilyEntry>,
    tier: ReviewTier,
    parent_agent: Option<CodingAgent>,
    author_family: Option<&str>,
    preferred_family: Option<CodingAgent>,
) -> Vec<ReviewFamilyEntry> {
    select_review_families(
        available,
        tier.panel_size(),
        parent_agent,
        author_family,
        preferred_family,
    )
}

fn select_review_families(
    mut available: Vec<ReviewFamilyEntry>,
    limit: Option<usize>,
    parent_agent: Option<CodingAgent>,
    author_family: Option<&str>,
    preferred_family: Option<CodingAgent>,
) -> Vec<ReviewFamilyEntry> {
    let Some(limit) = limit else {
        return available;
    };
    let limit = limit.min(available.len());
    if limit == 0 {
        return available;
    }

    let mut chosen = Vec::with_capacity(limit);

    // 1. Preferred cross-family reviewer first (e.g. hardest Round 1 findings).
    if let Some(pref) = preferred_family {
        if Some(pref) != parent_agent {
            if let Some(pos) = available.iter().position(|e| e.coding_agent == pref) {
                chosen.push(available.remove(pos));
            }
        }
    }

    // 2a. Cross-harness reviewers whose initial model family also differs from the author.
    if let Some(af) = author_family {
        let mut idx = 0;
        while chosen.len() < limit && idx < available.len() {
            if Some(available[idx].coding_agent) != parent_agent
                && model_family(&available[idx].model) != af
            {
                chosen.push(available.remove(idx));
            } else {
                idx += 1;
            }
        }
    }

    // 2b. Remaining cross-harness reviewers in canonical order.
    let mut idx = 0;
    while chosen.len() < limit && idx < available.len() {
        if Some(available[idx].coding_agent) != parent_agent {
            chosen.push(available.remove(idx));
        } else {
            idx += 1;
        }
    }

    // 3. Fallback to remaining families (e.g. 2-family host on Standard).
    while chosen.len() < limit && !available.is_empty() {
        chosen.push(available.remove(0));
    }

    chosen
}

fn candidate_families(filter: Option<&[CodingAgent]>) -> Vec<CodingAgent> {
    match filter {
        Some(requested) if !requested.is_empty() => CodingAgent::ALL
            .into_iter()
            .filter(|agent| requested.contains(agent))
            .collect(),
        _ => CodingAgent::ALL.to_vec(),
    }
}

/// Identity of the parent thread that authored the change under review.
///
/// Keeps cross-family reviewers off the author's harness and model family
/// whenever another runnable option exists.
#[derive(Debug, Clone, Copy, Default)]
pub struct ReviewAuthor<'a> {
    pub agent: Option<CodingAgent>,
    pub model: Option<&'a str>,
}

pub struct ReviewPanel {
    pub tier: ReviewTier,
    pub reviewers: Option<std::num::NonZeroUsize>,
}

/// Resolve the available and unavailable review families from `registry`,
/// `routes`, and each family's intelligence ladder for `tier`.
pub async fn resolve_review_roster(
    pool: &PgPool,
    registry: &dyn AgentLadderCatalog,
    routes: &ModelRoutes,
    filter_families: Option<&[CodingAgent]>,
    panel: ReviewPanel,
    author: ReviewAuthor<'_>,
    preferred_family: Option<CodingAgent>,
) -> ReviewRoster {
    let ReviewPanel { tier, reviewers } = panel;
    let mut available = Vec::new();
    let mut ladders_by_agent: Vec<(CodingAgent, IntelligenceLadder)> = Vec::new();
    let mut unavailable = Vec::new();
    let explicit_families = filter_families.is_some_and(|f| !f.is_empty());

    let is_unrunnable = |id: &AgentId, model: &str| {
        registry.is_model_refused(id, model)
            || (registry.uses_workspace_provider_routes(id)
                && crate::llm::model_registry::resolve_route(
                    &routes.registry,
                    model,
                    None,
                    |kind| routes.configured.contains(&kind),
                )
                .is_err())
    };

    for agent in candidate_families(filter_families) {
        let Some(agent_id) = registry.agent_id_for(agent) else {
            unavailable.push(UnavailableReviewFamily {
                coding_agent: agent,
                agent_id: agent.as_str().to_string(),
                display_name: agent.display_name().to_string(),
                reason: "not registered".to_string(),
            });
            continue;
        };
        let display_name = registry
            .display_name(&agent_id)
            .unwrap_or_else(|| agent.display_name())
            .to_string();

        if let Some(reason) = registry.review_unavailable_reason(&agent_id) {
            // Skip permanently disabled review drivers on default rosters so
            // they are neither called nor reported as unavailable every run.
            // Still report the reason when the caller explicitly requests them.
            if explicit_families {
                unavailable.push(UnavailableReviewFamily {
                    coding_agent: agent,
                    agent_id: agent_id.as_str().to_string(),
                    display_name,
                    reason: reason.to_string(),
                });
            }
            continue;
        }
        if !registry.installed_and_usable(&agent_id, pool, routes).await {
            unavailable.push(UnavailableReviewFamily {
                coding_agent: agent,
                agent_id: agent_id.as_str().to_string(),
                display_name,
                reason: "not installed or not servable".to_string(),
            });
            continue;
        }

        let ladder = load_with_registry(
            pool,
            registry,
            routes,
            LadderSurface::from(agent_id.clone()),
        )
        .await;
        let rung = review_rung_for_tier(&ladder, tier, is_unrunnable);
        match rung {
            Some(rung) => {
                available.push(ReviewFamilyEntry {
                    coding_agent: agent,
                    agent_id: agent_id.as_str().to_string(),
                    display_name,
                    thread_title: registry
                        .review_thread_title(&agent_id)
                        .unwrap_or_else(|| format!("{} review", agent.display_name())),
                    model: rung.model,
                    effort: rung.effort,
                });
                ladders_by_agent.push((agent, ladder));
            }
            None => unavailable.push(UnavailableReviewFamily {
                coding_agent: agent,
                agent_id: agent_id.as_str().to_string(),
                display_name,
                reason: "no runnable rung on intelligence ladder".to_string(),
            }),
        }
    }

    let author_family = author_model_family(author, registry);

    if let Some(reviewers) = reviewers {
        available = select_review_families(
            available,
            Some(reviewers.get()),
            author.agent,
            author_family.as_deref(),
            preferred_family,
        );
    } else if !explicit_families {
        available = select_families_for_tier(
            available,
            tier,
            author.agent,
            author_family.as_deref(),
            preferred_family,
        );
    }

    let selected_ladders: Vec<IntelligenceLadder> = available
        .iter()
        .filter_map(|entry| {
            ladders_by_agent
                .iter()
                .find(|(agent, _)| *agent == entry.coding_agent)
                .map(|(_, ladder)| ladder.clone())
        })
        .collect();
    if selected_ladders.len() == available.len() {
        assign_panel_rungs(
            &mut available,
            &selected_ladders,
            tier,
            author_family.as_deref(),
            &is_unrunnable,
        );
    }

    ReviewRoster {
        available,
        unavailable,
    }
}

/// Resolve an explicit list of `(coding_agent, model, effort)` review slots.
///
/// Enforces `review_unavailable_reason` (keeping Codex prohibited), harness
/// usability, model/effort validation, and live workspace provider routes via
/// `ChatOffer::load`. For agent callers, it also enforces the owner's effective
/// intelligence ladder (ADR 0500). Qualifies thread titles whenever the same
/// harness appears more than once.
pub async fn resolve_explicit_review_slots(
    pool: &PgPool,
    registry: &dyn AgentLadderCatalog,
    routes: &ModelRoutes,
    slots: &[ReviewSlotRequest],
    enforce_ladder: bool,
) -> ReviewRoster {
    let needs_chat_offer = slots.iter().any(|slot| {
        registry
            .agent_id_for(slot.coding_agent)
            .is_some_and(|id| registry.uses_workspace_provider_routes(&id))
    });
    let chat_offer = if needs_chat_offer {
        Some(ChatOffer::load(pool, routes.clone()).await)
    } else {
        None
    };
    resolve_explicit_review_slots_with_offer(
        pool,
        registry,
        routes,
        chat_offer.as_ref(),
        slots,
        enforce_ladder,
    )
    .await
}

async fn resolve_explicit_review_slots_with_offer(
    pool: &PgPool,
    registry: &dyn AgentLadderCatalog,
    routes: &ModelRoutes,
    chat_offer: Option<&ChatOffer>,
    slots: &[ReviewSlotRequest],
    enforce_ladder: bool,
) -> ReviewRoster {
    let mut available = Vec::new();
    let mut unavailable = Vec::new();
    let mut ladders: HashMap<AgentId, IntelligenceLadder> = HashMap::new();
    let mut seen_resolved: HashSet<(CodingAgent, String, String)> = HashSet::new();

    for slot in slots {
        let model = slot.model.trim();
        let effort = slot.effort.trim();
        let Some(agent_id) = registry.agent_id_for(slot.coding_agent) else {
            unavailable.push(UnavailableReviewFamily {
                coding_agent: slot.coding_agent,
                agent_id: slot.coding_agent.as_str().to_string(),
                display_name: slot.coding_agent.display_name().to_string(),
                reason: "not registered".to_string(),
            });
            continue;
        };
        let display_name = registry
            .display_name(&agent_id)
            .unwrap_or_else(|| slot.coding_agent.display_name())
            .to_string();

        if let Some(reason) = registry.review_unavailable_reason(&agent_id) {
            unavailable.push(UnavailableReviewFamily {
                coding_agent: slot.coding_agent,
                agent_id: agent_id.as_str().to_string(),
                display_name,
                reason: reason.to_string(),
            });
            continue;
        }
        if !registry.installed_and_usable(&agent_id, pool, routes).await {
            unavailable.push(UnavailableReviewFamily {
                coding_agent: slot.coding_agent,
                agent_id: agent_id.as_str().to_string(),
                display_name,
                reason: "not installed or not servable".to_string(),
            });
            continue;
        }
        if registry.is_model_refused(&agent_id, model) {
            unavailable.push(UnavailableReviewFamily {
                coding_agent: slot.coding_agent,
                agent_id: agent_id.as_str().to_string(),
                display_name,
                reason: format!("model '{model}' is refused"),
            });
            continue;
        }
        if let Err(reason) = registry.validate_model_id(&agent_id, model) {
            unavailable.push(UnavailableReviewFamily {
                coding_agent: slot.coding_agent,
                agent_id: agent_id.as_str().to_string(),
                display_name,
                reason,
            });
            continue;
        }
        let normalized_effort = match registry.validate_effort(&agent_id, Some(model), Some(effort))
        {
            Ok(Some(normalized)) => normalized,
            Ok(None) => effort.to_string(),
            Err(reason) => {
                unavailable.push(UnavailableReviewFamily {
                    coding_agent: slot.coding_agent,
                    agent_id: agent_id.as_str().to_string(),
                    display_name,
                    reason,
                });
                continue;
            }
        };
        if registry.uses_workspace_provider_routes(&agent_id) {
            let Some(route) = chat_offer.and_then(|offer| offer.available_route(model)) else {
                unavailable.push(UnavailableReviewFamily {
                    coding_agent: slot.coding_agent,
                    agent_id: agent_id.as_str().to_string(),
                    display_name,
                    reason: format!("model '{model}' has no available provider route"),
                });
                continue;
            };
            if !supported_efforts(route.provider, &route.wire_id)
                .contains(&normalized_effort.as_str())
            {
                unavailable.push(UnavailableReviewFamily {
                    coding_agent: slot.coding_agent,
                    agent_id: agent_id.as_str().to_string(),
                    display_name,
                    reason: format!(
                        "effort '{normalized_effort}' is not supported for '{model}' on provider '{}'",
                        route.provider.as_str()
                    ),
                });
                continue;
            }
        }
        if enforce_ladder {
            if !ladders.contains_key(&agent_id) {
                let loaded = load_with_registry(
                    pool,
                    registry,
                    routes,
                    LadderSurface::from(agent_id.clone()),
                )
                .await;
                ladders.insert(agent_id.clone(), loaded);
            }
            let ladder = &ladders[&agent_id];
            if let Err(reason) = ladder.check_runnable_pick(
                &IntelligenceRung::new(model, &normalized_effort),
                |id, m| is_refused_with_registry(registry, id, m),
            ) {
                unavailable.push(UnavailableReviewFamily {
                    coding_agent: slot.coding_agent,
                    agent_id: agent_id.as_str().to_string(),
                    display_name,
                    reason: format!("{OFF_LADDER_REASON}: {reason}"),
                });
                continue;
            }
        }

        if !seen_resolved.insert((
            slot.coding_agent,
            model.to_string(),
            normalized_effort.to_ascii_lowercase(),
        )) {
            unavailable.push(UnavailableReviewFamily {
                coding_agent: slot.coding_agent,
                agent_id: agent_id.as_str().to_string(),
                display_name,
                reason: format!(
                    "duplicate slot '{}:{model}:{normalized_effort}'",
                    slot.coding_agent.as_str()
                ),
            });
            continue;
        }

        available.push(ReviewFamilyEntry {
            coding_agent: slot.coding_agent,
            agent_id: agent_id.as_str().to_string(),
            display_name,
            thread_title: registry
                .review_thread_title(&agent_id)
                .unwrap_or_else(|| format!("Review ({})", slot.coding_agent.display_name())),
            model: model.to_string(),
            effort: normalized_effort,
        });
    }

    let mut counts: HashMap<CodingAgent, usize> = HashMap::new();
    let mut family_counts: HashMap<(CodingAgent, String), usize> = HashMap::new();
    let mut model_counts: HashMap<(CodingAgent, String), usize> = HashMap::new();
    for entry in &available {
        *counts.entry(entry.coding_agent).or_insert(0) += 1;
        *family_counts
            .entry((entry.coding_agent, model_family(&entry.model)))
            .or_insert(0) += 1;
        *model_counts
            .entry((entry.coding_agent, entry.model.clone()))
            .or_insert(0) += 1;
    }
    for entry in &mut available {
        if counts.get(&entry.coding_agent).copied().unwrap_or(0) > 1 {
            let fam = model_family(&entry.model);
            let qualifier = if model_counts
                .get(&(entry.coding_agent, entry.model.clone()))
                .copied()
                .unwrap_or(0)
                > 1
            {
                format!("{} · {}", entry.model, entry.effort)
            } else if family_counts
                .get(&(entry.coding_agent, fam.clone()))
                .copied()
                .unwrap_or(0)
                > 1
            {
                entry.model.clone()
            } else {
                model_family_display_name(&fam)
            };
            entry.thread_title = qualify_thread_title(&entry.thread_title, &qualifier);
        }
    }

    ReviewRoster {
        available,
        unavailable,
    }
}

/// Resolve review harness capabilities, runnable models, efforts, provider
/// routes, and billing signals for `GET /api/v1/review/capabilities`.
pub async fn resolve_review_capabilities(
    pool: &PgPool,
    registry: &dyn AgentLadderCatalog,
    routes: &ModelRoutes,
    author: Option<ReviewAuthorCapabilities>,
    native_billing_by_agent: &HashMap<CodingAgent, Option<bool>>,
    enforce_ladder: bool,
) -> ReviewCapabilitiesResponse {
    let chat_offer = ChatOffer::load(pool, routes.clone()).await;
    resolve_review_capabilities_with_offer(
        pool,
        registry,
        routes,
        &chat_offer,
        author,
        native_billing_by_agent,
        enforce_ladder,
    )
    .await
}

async fn resolve_review_capabilities_with_offer(
    pool: &PgPool,
    registry: &dyn AgentLadderCatalog,
    routes: &ModelRoutes,
    chat_offer: &ChatOffer,
    author: Option<ReviewAuthorCapabilities>,
    native_billing_by_agent: &HashMap<CodingAgent, Option<bool>>,
    enforce_ladder: bool,
) -> ReviewCapabilitiesResponse {
    let mut harnesses = Vec::with_capacity(CodingAgent::ALL.len());

    for agent in CodingAgent::ALL {
        let Some(agent_id) = registry.agent_id_for(agent) else {
            harnesses.push(ReviewHarnessCapability {
                coding_agent: agent,
                installed_and_usable: false,
                review_unavailable_reason: Some("not registered".to_string()),
                native_billing_is_plan: None,
                models: Vec::new(),
            });
            continue;
        };

        let review_unavailable_reason = registry
            .review_unavailable_reason(&agent_id)
            .map(str::to_string);
        let installed_and_usable = registry.installed_and_usable(&agent_id, pool, routes).await;
        let uses_workspace_routes = registry.uses_workspace_provider_routes(&agent_id);
        let native_billing_is_plan = if uses_workspace_routes {
            None
        } else {
            native_billing_by_agent.get(&agent).copied().flatten()
        };

        let mut models = Vec::new();
        if installed_and_usable && review_unavailable_reason.is_none() {
            let mut candidate_models = Vec::new();
            let mut seen_models = HashSet::new();

            for row in registry.model_options(&agent_id).iter() {
                if row.value == "default" || row.moving_alias {
                    continue;
                }
                if seen_models.insert(row.value.clone()) {
                    candidate_models.push(row.value.clone());
                }
            }
            let ladder = if enforce_ladder || !uses_workspace_routes {
                Some(
                    load_with_registry(
                        pool,
                        registry,
                        routes,
                        LadderSurface::from(agent_id.clone()),
                    )
                    .await,
                )
            } else {
                None
            };
            if !uses_workspace_routes {
                if let Some(ladder) = ladder.as_ref() {
                    for rung in &ladder.intelligence_rungs {
                        if seen_models.insert(rung.model.clone()) {
                            candidate_models.push(rung.model.clone());
                        }
                    }
                }
            }
            let ladder_allows = |model: &str, effort: &str| {
                if !enforce_ladder {
                    return true;
                }
                ladder.as_ref().is_some_and(|l| {
                    l.check_runnable_pick(&IntelligenceRung::new(model, effort), |id, m| {
                        is_refused_with_registry(registry, id, m)
                    })
                    .is_ok()
                })
            };

            let vocab = registry.effort_vocabulary(&agent_id);
            for model in candidate_models {
                if registry.is_model_refused(&agent_id, &model)
                    || registry.validate_model_id(&agent_id, &model).is_err()
                {
                    continue;
                }
                if uses_workspace_routes {
                    let Some(route) = chat_offer.available_route(&model) else {
                        continue;
                    };
                    let route_efforts = supported_efforts(route.provider, &route.wire_id);
                    let efforts: Vec<String> = vocab
                        .iter()
                        .copied()
                        .filter(|effort| {
                            route_efforts.contains(effort)
                                && registry
                                    .validate_effort(&agent_id, Some(&model), Some(effort))
                                    .is_ok()
                                && ladder_allows(&model, effort)
                        })
                        .map(str::to_string)
                        .collect();
                    if efforts.is_empty() {
                        continue;
                    }
                    models.push(ReviewModelCapability {
                        model_family: model_family(&model),
                        model,
                        efforts,
                        route_provider: Some(route.provider.as_str().to_string()),
                        route_is_plan: Some(BillingProvider::from(route.provider).is_plan()),
                    });
                } else {
                    let efforts: Vec<String> = vocab
                        .iter()
                        .copied()
                        .filter(|effort| {
                            registry
                                .validate_effort(&agent_id, Some(&model), Some(effort))
                                .is_ok()
                                && ladder_allows(&model, effort)
                        })
                        .map(str::to_string)
                        .collect();
                    if efforts.is_empty() {
                        continue;
                    }
                    models.push(ReviewModelCapability {
                        model_family: model_family(&model),
                        model,
                        efforts,
                        route_provider: None,
                        route_is_plan: None,
                    });
                }
            }
        }

        harnesses.push(ReviewHarnessCapability {
            coding_agent: agent,
            installed_and_usable,
            review_unavailable_reason,
            native_billing_is_plan,
            models,
        });
    }

    ReviewCapabilitiesResponse { author, harnesses }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::runtime::intelligence_ladder::ServedIntelligenceRung;

    fn make_ladder(agent: CodingAgent, rungs: &[(&str, &str, bool, bool)]) -> IntelligenceLadder {
        let default = rungs
            .iter()
            .find(|(_, _, _, is_default)| *is_default)
            .map(|(m, e, _, _)| IntelligenceRung::new(m, e));
        IntelligenceLadder {
            surface: LadderSurface::from(agent.agent_id()),
            coding_agent: Some(agent.agent_id()),
            source: "test".to_string(),
            estimated: "2026-12-01".to_string(),
            customised: false,
            climbs: true,
            shipped_intelligence_rungs: Vec::new(),
            frontier_intelligence_rungs: Vec::new(),
            default_intelligence_rung: default,
            reference: None,
            long_prompt_share: None,
            intelligence_rungs: rungs
                .iter()
                .map(|(m, e, on, is_default)| ServedIntelligenceRung {
                    model: (*m).to_string(),
                    model_group: None,
                    effort: (*e).to_string(),
                    label: (*m).to_string(),
                    on: *on,
                    estimated: true,
                    cost: None,
                    intelligence: None,
                    time: None,
                    is_default: *is_default,
                })
                .collect(),
            model_options: Arc::from([]),
            display_name: agent.display_name().to_string(),
        }
    }

    #[test]
    fn pi_stays_on_medium_band_27_across_all_tiers_instead_of_band_30_high() {
        let pi = make_ladder(
            CodingAgent::Pi,
            &[
                ("gemini-4-neon", "low", true, false),
                ("gemini-4-neon", "medium", true, true),
                ("gemini-4-neon", "high", true, false),
                ("gemini-4-neon", "xhigh", false, false),
            ],
        );
        for tier in [ReviewTier::Light, ReviewTier::Standard, ReviewTier::Deep] {
            assert_eq!(
                review_rung_for_tier(&pi, tier, |_, _| false),
                Some(IntelligenceRung::new("gemini-4-neon", "medium")),
                "tier {tier:?} should keep Pi at band 27 medium"
            );
        }
    }

    #[test]
    fn claude_targets_band_24_25_26_and_skips_refused_models() {
        let claude = make_ladder(
            CodingAgent::ClaudeCode,
            &[
                ("claude-sonnet-5-5", "high", true, false),
                ("claude-opus-5-5", "medium", true, true),
                ("claude-fable-5-2", "low", true, false),
                ("claude-opus-5-5", "high", true, false),
                ("claude-opus-5-5", "xhigh", true, false),
            ],
        );
        assert_eq!(
            review_rung_for_tier(&claude, ReviewTier::Light, |_, _| false),
            Some(IntelligenceRung::new("claude-opus-5-5", "medium"))
        );
        // With fable refused, Standard advances to opus=high (band 26).
        assert_eq!(
            review_rung_for_tier(&claude, ReviewTier::Standard, |_, m| {
                m == "claude-fable-5-2"
            }),
            Some(IntelligenceRung::new("claude-opus-5-5", "high"))
        );
        // Deep targets band 26 directly (opus=high), even if fable=low (25) is servable.
        assert_eq!(
            review_rung_for_tier(&claude, ReviewTier::Deep, |_, _| false),
            Some(IntelligenceRung::new("claude-opus-5-5", "high"))
        );
    }

    #[test]
    fn codex_targets_band_24_25_26_across_tiers() {
        let codex = make_ladder(
            CodingAgent::Codex,
            &[
                ("gpt-6.2-sol", "low", true, false),
                ("gpt-6.2-sol", "medium", true, true),
                ("gpt-6.2-sol", "high", true, false),
                ("gpt-6.2-sol", "xhigh", true, false),
            ],
        );
        assert_eq!(
            review_rung_for_tier(&codex, ReviewTier::Light, |_, _| false),
            Some(IntelligenceRung::new("gpt-6.2-sol", "medium"))
        );
        assert_eq!(
            review_rung_for_tier(&codex, ReviewTier::Standard, |_, _| false),
            Some(IntelligenceRung::new("gpt-6.2-sol", "high"))
        );
        assert_eq!(
            review_rung_for_tier(&codex, ReviewTier::Deep, |_, _| false),
            Some(IntelligenceRung::new("gpt-6.2-sol", "xhigh"))
        );
    }

    #[test]
    fn falls_back_to_highest_runnable_band_when_no_rung_reaches_target() {
        let claude = make_ladder(
            CodingAgent::ClaudeCode,
            &[
                ("claude-sonnet-5-5", "high", true, false),
                ("claude-opus-5-5", "medium", true, true),
            ],
        );
        assert_eq!(
            review_rung_for_tier(&claude, ReviewTier::Standard, |_, m| {
                m == "claude-opus-5-5"
            }),
            Some(IntelligenceRung::new("claude-sonnet-5-5", "high"))
        );
        assert_eq!(
            review_rung_for_tier(&claude, ReviewTier::Deep, |_, _| false),
            Some(IntelligenceRung::new("claude-opus-5-5", "medium"))
        );
    }

    #[test]
    fn returns_none_when_all_rungs_are_off_or_refused() {
        let claude = make_ladder(
            CodingAgent::ClaudeCode,
            &[("claude-opus-5-5", "medium", true, true)],
        );
        assert_eq!(
            review_rung_for_tier(&claude, ReviewTier::Standard, |_, _| true),
            None
        );
    }

    #[test]
    fn candidate_families_preserves_canonical_order_and_deduplicates() {
        assert_eq!(
            candidate_families(Some(&[
                CodingAgent::Pi,
                CodingAgent::ClaudeCode,
                CodingAgent::Pi
            ])),
            vec![CodingAgent::ClaudeCode, CodingAgent::Pi]
        );
        assert_eq!(candidate_families(None), CodingAgent::ALL.to_vec());
    }

    #[test]
    fn explicit_review_panel_uses_exact_size_and_prefers_cross_family() {
        let available = [
            CodingAgent::ClaudeCode,
            CodingAgent::Pi,
            CodingAgent::Copilot,
        ]
        .map(|agent| ReviewFamilyEntry {
            coding_agent: agent,
            agent_id: agent.as_str().to_string(),
            display_name: agent.display_name().to_string(),
            thread_title: format!("Review ({})", agent.display_name()),
            model: "m".to_string(),
            effort: "medium".to_string(),
        });
        for n in 1..=3 {
            let panel = select_review_families(
                available.to_vec(),
                Some(n),
                Some(CodingAgent::Pi),
                None,
                None,
            );
            assert_eq!(panel.len(), n);
            assert_eq!(panel[0].coding_agent, CodingAgent::ClaudeCode);
        }
    }

    #[test]
    fn select_families_for_tier_sizes_panels_and_honors_preferred_family() {
        let entry = |agent: CodingAgent| ReviewFamilyEntry {
            coding_agent: agent,
            agent_id: agent.as_str().to_string(),
            display_name: agent.display_name().to_string(),
            thread_title: format!("Review ({})", agent.display_name()),
            model: "m".to_string(),
            effort: "medium".to_string(),
        };
        let all = vec![
            entry(CodingAgent::ClaudeCode),
            entry(CodingAgent::Codex),
            entry(CodingAgent::Pi),
        ];

        // Light picks 1 cross-family reviewer; preferred cross-family wins.
        let light = select_families_for_tier(
            all.clone(),
            ReviewTier::Light,
            Some(CodingAgent::ClaudeCode),
            None,
            None,
        );
        assert_eq!(
            light.iter().map(|e| e.coding_agent).collect::<Vec<_>>(),
            vec![CodingAgent::Codex]
        );
        let light_pref = select_families_for_tier(
            all.clone(),
            ReviewTier::Light,
            Some(CodingAgent::ClaudeCode),
            None,
            Some(CodingAgent::Pi),
        );
        assert_eq!(
            light_pref
                .iter()
                .map(|e| e.coding_agent)
                .collect::<Vec<_>>(),
            vec![CodingAgent::Pi]
        );

        // Standard on 3-family host picks 2 cross-family reviewers, excluding author.
        let standard = select_families_for_tier(
            all.clone(),
            ReviewTier::Standard,
            Some(CodingAgent::ClaudeCode),
            None,
            None,
        );
        assert_eq!(
            standard.iter().map(|e| e.coding_agent).collect::<Vec<_>>(),
            vec![CodingAgent::Codex, CodingAgent::Pi]
        );

        // Deep keeps all 3 families.
        let deep = select_families_for_tier(
            all.clone(),
            ReviewTier::Deep,
            Some(CodingAgent::ClaudeCode),
            None,
            None,
        );
        assert_eq!(deep.len(), 3);

        // 2-family host on Standard falls back to both available, cross-family first.
        let pair = vec![entry(CodingAgent::ClaudeCode), entry(CodingAgent::Codex)];
        let pair_standard = select_families_for_tier(
            pair,
            ReviewTier::Standard,
            Some(CodingAgent::ClaudeCode),
            None,
            None,
        );
        assert_eq!(
            pair_standard
                .iter()
                .map(|e| e.coding_agent)
                .collect::<Vec<_>>(),
            vec![CodingAgent::Codex, CodingAgent::ClaudeCode]
        );

        // Single-family host still returns its sole family.
        let solo = vec![entry(CodingAgent::ClaudeCode)];
        let solo_light = select_families_for_tier(
            solo,
            ReviewTier::Light,
            Some(CodingAgent::ClaudeCode),
            None,
            None,
        );
        assert_eq!(solo_light.len(), 1);

        // Light prefers a cross-model-family reviewer when Pi authored with Anthropic.
        let mut model_entries = vec![
            entry(CodingAgent::ClaudeCode),
            entry(CodingAgent::Codex),
            entry(CodingAgent::Pi),
        ];
        model_entries[0].model = "claude-opus-5-5".to_string();
        model_entries[1].model = "gpt-6.2-sol".to_string();
        model_entries[2].model = "gemini-4-neon".to_string();
        let light_pi_anthropic = select_families_for_tier(
            model_entries,
            ReviewTier::Light,
            Some(CodingAgent::Pi),
            Some("anthropic"),
            None,
        );
        assert_eq!(
            light_pi_anthropic
                .iter()
                .map(|e| e.coding_agent)
                .collect::<Vec<_>>(),
            vec![CodingAgent::Codex]
        );
    }

    #[test]
    fn review_tier_and_scope_serialize_kebab_case_and_order_upward() {
        assert_eq!(
            serde_json::to_string(&ReviewScope::Full).unwrap(),
            "\"full\""
        );
        assert_eq!(
            serde_json::to_string(&ReviewScope::Delta).unwrap(),
            "\"delta\""
        );
        assert_eq!(
            serde_json::to_string(&ReviewTier::Light).unwrap(),
            "\"light\""
        );
        assert_eq!(
            serde_json::to_string(&ReviewTier::Standard).unwrap(),
            "\"standard\""
        );
        assert_eq!(
            serde_json::to_string(&ReviewTier::Deep).unwrap(),
            "\"deep\""
        );
        assert!(ReviewTier::Light < ReviewTier::Standard);
        assert!(ReviewTier::Standard < ReviewTier::Deep);
        assert_eq!(ReviewTier::Deep.max(ReviewTier::Light), ReviewTier::Deep);
    }

    #[test]
    fn model_family_groups_vendor_models_and_strips_context_and_version_pins() {
        assert_eq!(model_family("claude-opus-5-5"), "anthropic");
        assert_eq!(model_family("claude-opus-5-5[1m]"), "anthropic");
        assert_eq!(model_family("claude-opus-4-5@20251101"), "anthropic");
        assert_eq!(model_family("opus"), "anthropic");
        assert_eq!(model_family("opus[1m]"), "anthropic");
        assert_eq!(model_family("sonnet"), "anthropic");
        assert_eq!(model_family("haiku"), "anthropic");
        assert_eq!(model_family("gpt-6.2-sol"), "openai");
        assert_eq!(model_family("gemini-4-neon"), "google");
        assert_eq!(model_family("grok-4.6"), "xai");
        assert_eq!(model_family("z-ai/glm-5.2"), "z-ai");
        assert_eq!(model_family("nemotron-3-ultra-free"), "nemotron");
    }

    #[test]
    fn multi_provider_pi_deduplicates_against_claude_and_codex_on_deep_panel() {
        let claude = make_ladder(
            CodingAgent::ClaudeCode,
            &[
                ("claude-opus-5-5", "medium", true, true),
                ("claude-opus-5-5", "high", true, false),
            ],
        );
        let codex = make_ladder(
            CodingAgent::Codex,
            &[
                ("gpt-6.2-sol", "medium", true, true),
                ("gpt-6.2-sol", "high", true, false),
                ("gpt-6.2-sol", "xhigh", true, false),
            ],
        );
        let pi = make_ladder(
            CodingAgent::Pi,
            &[
                ("claude-opus-5-5", "medium", true, false),
                ("gpt-6.2-sol", "medium", true, false),
                ("gpt-6.2-sol", "high", true, false),
                ("claude-opus-5-5", "high", true, false),
                ("gemini-4-neon", "medium", true, true),
                ("gemini-4-neon", "high", true, false),
            ],
        );
        let entry = |agent: CodingAgent| ReviewFamilyEntry {
            coding_agent: agent,
            agent_id: agent.as_str().to_string(),
            display_name: agent.display_name().to_string(),
            thread_title: format!("Review ({})", agent.display_name()),
            model: String::new(),
            effort: String::new(),
        };
        let mut entries = vec![
            entry(CodingAgent::ClaudeCode),
            entry(CodingAgent::Codex),
            entry(CodingAgent::Pi),
        ];
        assign_panel_rungs(
            &mut entries,
            &[claude, codex, pi],
            ReviewTier::Deep,
            Some("google"),
            &|_, _| false,
        );

        assert_eq!(entries[0].model, "claude-opus-5-5");
        assert_eq!(entries[0].effort, "high");
        assert_eq!(entries[1].model, "gpt-6.2-sol");
        assert_eq!(entries[1].effort, "xhigh");
        // Pi skips claude-opus-5-5=high (band 26) and gpt-6.2-sol=high (band 25)
        // because Anthropic and OpenAI are already claimed by Claude Code and Codex.
        assert_eq!(entries[2].model, "gemini-4-neon");
        assert_eq!(entries[2].effort, "medium");
    }

    #[test]
    fn multi_provider_pi_avoids_author_and_peer_families_even_when_preferred_first() {
        let codex = make_ladder(
            CodingAgent::Codex,
            &[
                ("gpt-6.2-sol", "medium", true, true),
                ("gpt-6.2-sol", "high", true, false),
            ],
        );
        let pi = make_ladder(
            CodingAgent::Pi,
            &[
                ("claude-opus-5-5", "medium", true, false),
                ("gpt-6.2-sol", "medium", true, false),
                ("gpt-6.2-sol", "high", true, false),
                ("claude-opus-5-5", "high", true, false),
                ("gemini-4-neon", "medium", true, true),
            ],
        );
        let entry = |agent: CodingAgent| ReviewFamilyEntry {
            coding_agent: agent,
            agent_id: agent.as_str().to_string(),
            display_name: agent.display_name().to_string(),
            thread_title: format!("Review ({})", agent.display_name()),
            model: String::new(),
            effort: String::new(),
        };
        // Pi sits first in panel order (e.g. preferred_family = Some(Pi)),
        // while the author was ClaudeCode.
        let mut entries = vec![entry(CodingAgent::Pi), entry(CodingAgent::Codex)];
        assign_panel_rungs(
            &mut entries,
            &[pi, codex],
            ReviewTier::Standard,
            Some("anthropic"),
            &|_, _| false,
        );

        assert_eq!(entries[0].coding_agent, CodingAgent::Pi);
        assert_eq!(entries[0].model, "gemini-4-neon");
        assert_eq!(entries[0].effort, "medium");
        assert_eq!(entries[1].coding_agent, CodingAgent::Codex);
        assert_eq!(entries[1].model, "gpt-6.2-sol");
        assert_eq!(entries[1].effort, "high");
    }

    #[test]
    fn light_tier_pi_avoids_author_model_family_when_other_family_exists() {
        let pi = make_ladder(
            CodingAgent::Pi,
            &[
                ("claude-opus-5-5", "medium", true, true),
                ("gpt-6.2-sol", "medium", true, false),
                ("gemini-4-neon", "medium", true, false),
            ],
        );
        let mut entries = vec![ReviewFamilyEntry {
            coding_agent: CodingAgent::Pi,
            agent_id: "pi".to_string(),
            display_name: "Pi".to_string(),
            thread_title: "Review (Pi)".to_string(),
            model: String::new(),
            effort: String::new(),
        }];
        assign_panel_rungs(
            &mut entries,
            &[pi],
            ReviewTier::Light,
            Some("anthropic"),
            &|_, _| false,
        );

        assert_eq!(entries[0].model, "gpt-6.2-sol");
        assert_eq!(entries[0].effort, "medium");
    }

    #[test]
    fn panel_falls_back_gracefully_when_ladders_only_share_one_family() {
        let claude = make_ladder(
            CodingAgent::ClaudeCode,
            &[("claude-opus-5-5", "high", true, true)],
        );
        let pi_same_family = make_ladder(
            CodingAgent::Pi,
            &[
                ("claude-sonnet-5-5", "xhigh", true, false),
                ("claude-opus-5-5", "high", true, true),
            ],
        );
        let entry = |agent: CodingAgent| ReviewFamilyEntry {
            coding_agent: agent,
            agent_id: agent.as_str().to_string(),
            display_name: agent.display_name().to_string(),
            thread_title: format!("Review ({})", agent.display_name()),
            model: String::new(),
            effort: String::new(),
        };
        let mut entries = vec![entry(CodingAgent::ClaudeCode), entry(CodingAgent::Pi)];
        assign_panel_rungs(
            &mut entries,
            &[claude, pi_same_family],
            ReviewTier::Deep,
            None,
            &|_, _| false,
        );

        assert_eq!(entries[0].model, "claude-opus-5-5");
        // No other vendor is available, so Pi falls back to avoiding the exact
        // duplicate model when a band-capable alternative exists.
        assert_eq!(entries[1].model, "claude-sonnet-5-5");
    }

    #[test]
    fn diversity_never_downgrades_below_tier_capability_floor() {
        let claude = make_ladder(
            CodingAgent::ClaudeCode,
            &[("claude-opus-5-5", "high", true, true)],
        );
        let codex = make_ladder(CodingAgent::Codex, &[("gpt-6.2-sol", "xhigh", true, true)]);
        let pi = make_ladder(
            CodingAgent::Pi,
            &[
                ("gemini-3.8-flash", "medium", true, false),
                ("claude-opus-5-5", "high", true, true),
            ],
        );
        let entry = |agent: CodingAgent| ReviewFamilyEntry {
            coding_agent: agent,
            agent_id: agent.as_str().to_string(),
            display_name: agent.display_name().to_string(),
            thread_title: format!("Review ({})", agent.display_name()),
            model: String::new(),
            effort: String::new(),
        };
        let mut entries = vec![
            entry(CodingAgent::ClaudeCode),
            entry(CodingAgent::Codex),
            entry(CodingAgent::Pi),
        ];
        assign_panel_rungs(
            &mut entries,
            &[claude, codex, pi],
            ReviewTier::Deep,
            Some("anthropic"),
            &|_, _| false,
        );

        assert_eq!(entries[2].model, "claude-opus-5-5");
        assert_eq!(entries[2].effort, "high");
    }

    struct StubReviewCatalog {
        registry: crate::llm::model_registry::ModelRegistry,
        installed: Vec<CodingAgent>,
    }

    #[async_trait::async_trait]
    impl AgentLadderCatalog for StubReviewCatalog {
        fn legacy_default_id(&self) -> &AgentId {
            static ID: std::sync::OnceLock<AgentId> = std::sync::OnceLock::new();
            ID.get_or_init(|| CodingAgent::ClaudeCode.agent_id())
        }
        fn agent_ids(&self) -> Vec<AgentId> {
            CodingAgent::ALL.iter().map(|a| a.agent_id()).collect()
        }
        fn has_agent(&self, id: &AgentId) -> bool {
            CodingAgent::from_agent_id(id).is_some()
        }
        fn agent_id_for(&self, agent: CodingAgent) -> Option<AgentId> {
            Some(agent.agent_id())
        }
        fn display_name(&self, id: &AgentId) -> Option<&str> {
            CodingAgent::from_agent_id(id).map(CodingAgent::display_name)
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
        fn model_options(
            &self,
            id: &AgentId,
        ) -> Arc<[crate::llm::coding_agent_models::CcMenuOption]> {
            use crate::llm::coding_agent_models::CcMenuOption;
            match id.as_str() {
                "pi" => Arc::from([
                    CcMenuOption::named("claude-opus-5-5", "Claude Opus 5.5"),
                    CcMenuOption::named("gpt-6.3-astra", "GPT-6.3 Astra"),
                    CcMenuOption::named("gpt-6.2-sol", "GPT-6.2 Sol"),
                    CcMenuOption::named("gemini-4-neon", "Gemini 4 Neon"),
                ]),
                "claude-code" => Arc::from([
                    CcMenuOption::named("default", "Default"),
                    CcMenuOption::named("claude-opus-5-5", "Claude Opus 5.5"),
                ]),
                "copilot" => {
                    let mut fusion = CcMenuOption::named("fusion", "Copilot Fusion");
                    fusion.reasoning_efforts = Some(vec!["medium".into(), "high".into()]);
                    Arc::from([fusion])
                }
                _ => Arc::from([]),
            }
        }
        fn effort_vocabulary(&self, id: &AgentId) -> &'static [&'static str] {
            match id.as_str() {
                "pi" => &["low", "medium", "high", "xhigh"],
                _ => &["low", "medium", "high", "max"],
            }
        }
        fn validate_model_id(&self, id: &AgentId, value: &str) -> Result<(), String> {
            if self.model_options(id).iter().any(|row| row.value == value) {
                Ok(())
            } else {
                Err(format!("{} does not offer model '{value}'", id.as_str()))
            }
        }
        fn validate_effort(
            &self,
            id: &AgentId,
            model: Option<&str>,
            effort: Option<&str>,
        ) -> Result<Option<String>, String> {
            let Some(effort) = effort else {
                return Ok(None);
            };
            let effort = if id.as_str() == "copilot"
                && model == Some("fusion")
                && effort.eq_ignore_ascii_case("standard")
            {
                "medium"
            } else {
                effort
            };
            if let Some(model) = model {
                if let Some(row) = self.model_options(id).iter().find(|row| row.value == model) {
                    if let Some(ref efforts) = row.reasoning_efforts {
                        if !efforts.iter().any(|e| e == effort) {
                            return Err(format!("effort '{effort}' not supported for '{model}'"));
                        }
                    }
                }
            }
            if self.effort_vocabulary(id).contains(&effort) {
                Ok(Some(effort.to_string()))
            } else {
                Err(format!("unsupported effort '{effort}'"))
            }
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
        fn default_model_pref_key(&self, _id: &AgentId) -> Option<&'static str> {
            None
        }
        fn default_effort_pref_key(&self, _id: &AgentId) -> Option<&'static str> {
            None
        }
        fn merged_pref_specs(&self) -> &[&'static crate::core::preference_catalog::PrefSpec] {
            &[]
        }
        fn default_model_family(&self, id: &AgentId) -> Option<&str> {
            match id.as_str() {
                "claude-code" => Some("anthropic"),
                _ => None,
            }
        }
        fn review_unavailable_reason(&self, id: &AgentId) -> Option<&str> {
            (id.as_str() == "codex").then_some(CODEX_REVIEW_UNAVAILABLE)
        }
        fn review_thread_title(&self, id: &AgentId) -> Option<String> {
            match id.as_str() {
                "claude-code" => Some("Review (Claude)".to_string()),
                "pi" => Some("Review (Pi)".to_string()),
                "copilot" => Some("Review (Copilot)".to_string()),
                "codex" => Some("Review (Codex)".to_string()),
                _ => None,
            }
        }
        async fn installed_coding_agent_ids(
            &self,
            _pool: &PgPool,
            _routes: &ModelRoutes,
        ) -> Vec<AgentId> {
            self.installed.iter().map(|a| a.agent_id()).collect()
        }
        async fn installed_and_usable(
            &self,
            id: &AgentId,
            _pool: &PgPool,
            _routes: &ModelRoutes,
        ) -> bool {
            let _ = &self.registry;
            CodingAgent::from_agent_id(id).is_some_and(|a| self.installed.contains(&a))
        }
    }

    #[test]
    fn qualify_thread_title_appends_model_family_inside_parens() {
        assert_eq!(
            qualify_thread_title("Review (Pi)", &model_family_display_name("openai")),
            "Review (Pi · OpenAI)"
        );
        assert_eq!(
            qualify_thread_title("Review (Pi)", &model_family_display_name("anthropic")),
            "Review (Pi · Anthropic)"
        );
        assert_eq!(
            qualify_thread_title("Review (Pi)", &model_family_display_name("google")),
            "Review (Pi · Google)"
        );
        assert_eq!(
            qualify_thread_title("Review (Pi)", &model_family_display_name("xai")),
            "Review (Pi · xAI)"
        );
        assert_eq!(
            qualify_thread_title("Custom review", &model_family_display_name("fusion")),
            "Custom review (Fusion)"
        );
    }

    #[tokio::test]
    async fn explicit_slots_qualify_repeated_harnesses_enforce_codex_ban_and_filter_unservable() {
        use crate::llm::model_registry::ProviderKind;

        let (pool, db) = crate::test_support::setup_test_db().await;
        let registry = crate::llm::model_registry_db::migrated_test_registry();
        let routes = ModelRoutes {
            registry: registry.clone(),
            configured: vec![
                ProviderKind::Anthropic,
                ProviderKind::ChatGptPlan,
                ProviderKind::Vertex,
            ],
            provider: None,
        };
        let mut unavailable_routes = HashSet::new();
        unavailable_routes.insert((ProviderKind::ChatGptPlan, "gpt-6.3-astra".to_string()));
        let offer = ChatOffer {
            routes: routes.clone(),
            labels: HashMap::new(),
            unavailable_routes,
        };
        let catalog = StubReviewCatalog {
            registry,
            installed: vec![
                CodingAgent::ClaudeCode,
                CodingAgent::Codex,
                CodingAgent::Pi,
                CodingAgent::Copilot,
            ],
        };

        let roster = resolve_explicit_review_slots_with_offer(
            &pool,
            &catalog,
            &routes,
            Some(&offer),
            &[
                ReviewSlotRequest {
                    coding_agent: CodingAgent::Pi,
                    model: "gpt-6.2-sol".to_string(),
                    effort: "high".to_string(),
                },
                ReviewSlotRequest {
                    coding_agent: CodingAgent::Pi,
                    model: "gemini-4-neon".to_string(),
                    effort: "medium".to_string(),
                },
                ReviewSlotRequest {
                    coding_agent: CodingAgent::ClaudeCode,
                    model: "claude-opus-5-5".to_string(),
                    effort: "high".to_string(),
                },
                ReviewSlotRequest {
                    coding_agent: CodingAgent::Pi,
                    model: "gpt-6.3-astra".to_string(),
                    effort: "high".to_string(),
                },
                ReviewSlotRequest {
                    coding_agent: CodingAgent::Codex,
                    model: "gpt-6.2-sol".to_string(),
                    effort: "high".to_string(),
                },
            ],
            false,
        )
        .await;

        assert_eq!(roster.available.len(), 3);
        assert_eq!(roster.available[0].thread_title, "Review (Pi · OpenAI)");
        assert_eq!(roster.available[1].thread_title, "Review (Pi · Google)");
        // Claude Code appears once so its title stays unqualified.
        assert_eq!(roster.available[2].thread_title, "Review (Claude)");

        assert_eq!(roster.unavailable.len(), 2);
        assert_eq!(roster.unavailable[0].coding_agent, CodingAgent::Pi);
        assert!(roster.unavailable[0].reason.contains("gpt-6.3-astra"));
        assert_eq!(roster.unavailable[1].coding_agent, CodingAgent::Codex);
        assert_eq!(roster.unavailable[1].reason, CODEX_REVIEW_UNAVAILABLE);

        crate::test_support::teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn review_capabilities_honors_chat_offer_availability_plan_flags_and_fusion() {
        use crate::llm::model_registry::ProviderKind;

        let (pool, db) = crate::test_support::setup_test_db().await;
        let registry = crate::llm::model_registry_db::migrated_test_registry();
        let routes = ModelRoutes {
            registry: registry.clone(),
            configured: vec![
                ProviderKind::Anthropic,
                ProviderKind::ChatGptPlan,
                ProviderKind::Vertex,
            ],
            provider: None,
        };
        let mut unavailable_routes = HashSet::new();
        unavailable_routes.insert((ProviderKind::ChatGptPlan, "gpt-6.3-astra".to_string()));
        let offer = ChatOffer {
            routes: routes.clone(),
            labels: HashMap::new(),
            unavailable_routes,
        };
        let catalog = StubReviewCatalog {
            registry,
            installed: vec![
                CodingAgent::ClaudeCode,
                CodingAgent::Codex,
                CodingAgent::Pi,
                CodingAgent::Copilot,
            ],
        };
        let mut billing = HashMap::new();
        billing.insert(CodingAgent::ClaudeCode, Some(true));
        billing.insert(CodingAgent::Copilot, Some(true));

        let caps = resolve_review_capabilities_with_offer(
            &pool,
            &catalog,
            &routes,
            &offer,
            Some(ReviewAuthorCapabilities {
                coding_agent: Some(CodingAgent::Pi),
                model: Some("gemini-4-neon".to_string()),
                model_family: Some("google".to_string()),
            }),
            &billing,
            false,
        )
        .await;

        let json = serde_json::to_value(&caps).unwrap();
        assert_eq!(json["author"]["coding_agent"], "pi");
        assert_eq!(json["author"]["model"], "gemini-4-neon");
        assert_eq!(json["author"]["model_family"], "google");

        let pi = caps
            .harnesses
            .iter()
            .find(|h| h.coding_agent == CodingAgent::Pi)
            .unwrap();
        assert!(pi.installed_and_usable);
        assert_eq!(pi.review_unavailable_reason, None);
        assert_eq!(pi.native_billing_is_plan, None);
        assert!(
            !pi.models.iter().any(|m| m.model == "gpt-6.3-astra"),
            "unservable Astra must be omitted from Pi capabilities"
        );
        let pi_opus = pi
            .models
            .iter()
            .find(|m| m.model == "claude-opus-5-5")
            .unwrap();
        assert_eq!(pi_opus.model_family, "anthropic");
        assert_eq!(pi_opus.route_provider.as_deref(), Some("vertex"));
        assert_eq!(pi_opus.route_is_plan, Some(false));
        let pi_sol = pi.models.iter().find(|m| m.model == "gpt-6.2-sol").unwrap();
        assert_eq!(pi_sol.model_family, "openai");
        assert_eq!(pi_sol.route_provider.as_deref(), Some("chatgpt-plan"));
        assert_eq!(pi_sol.route_is_plan, Some(true));

        let claude = caps
            .harnesses
            .iter()
            .find(|h| h.coding_agent == CodingAgent::ClaudeCode)
            .unwrap();
        assert_eq!(claude.native_billing_is_plan, Some(true));
        assert!(claude.models.iter().any(|m| m.model == "claude-opus-5-5"));

        let copilot = caps
            .harnesses
            .iter()
            .find(|h| h.coding_agent == CodingAgent::Copilot)
            .unwrap();
        let fusion = copilot
            .models
            .iter()
            .find(|m| m.model == "fusion")
            .expect("Copilot capabilities must include fusion");
        assert_eq!(fusion.model_family, "fusion");
        assert_eq!(fusion.efforts, vec!["medium", "high"]);

        let codex = caps
            .harnesses
            .iter()
            .find(|h| h.coding_agent == CodingAgent::Codex)
            .unwrap();
        assert_eq!(
            codex.review_unavailable_reason.as_deref(),
            Some(CODEX_REVIEW_UNAVAILABLE)
        );
        assert!(codex.models.is_empty());

        crate::test_support::teardown_test_db(&db).await;
    }

    #[test]
    fn author_model_family_ignores_default_sentinel() {
        let registry = crate::llm::model_registry_db::migrated_test_registry();
        let catalog = StubReviewCatalog {
            registry,
            installed: vec![CodingAgent::ClaudeCode],
        };
        assert_eq!(
            author_model_family(
                ReviewAuthor {
                    agent: Some(CodingAgent::ClaudeCode),
                    model: Some("default"),
                },
                &catalog,
            )
            .as_deref(),
            Some("anthropic")
        );
        assert_eq!(
            author_model_family(
                ReviewAuthor {
                    agent: Some(CodingAgent::ClaudeCode),
                    model: Some("DEFAULT"),
                },
                &catalog,
            )
            .as_deref(),
            Some("anthropic")
        );
    }

    #[tokio::test]
    async fn explicit_slots_and_capabilities_enforce_owner_intelligence_ladder_for_agents() {
        use crate::llm::model_registry::ProviderKind;

        let (pool, db) = crate::test_support::setup_test_db().await;
        let registry = crate::llm::model_registry_db::migrated_test_registry();
        let routes = ModelRoutes {
            registry: registry.clone(),
            configured: vec![
                ProviderKind::Anthropic,
                ProviderKind::ChatGptPlan,
                ProviderKind::Vertex,
            ],
            provider: None,
        };
        let offer = ChatOffer {
            routes: routes.clone(),
            labels: HashMap::new(),
            unavailable_routes: HashSet::new(),
        };
        let catalog = StubReviewCatalog {
            registry,
            installed: vec![CodingAgent::ClaudeCode, CodingAgent::Pi],
        };

        // Owner restricts Claude Code to Opus at medium only.
        crate::core::PreferenceStore::set_row_for_test(
            &pool,
            "intelligence_ladder_claude_code",
            "claude-opus-5-5=medium",
        )
        .await
        .unwrap();

        // Agent caller: Opus high is rejected off-ladder; Opus medium is accepted.
        let agent_roster = resolve_explicit_review_slots_with_offer(
            &pool,
            &catalog,
            &routes,
            Some(&offer),
            &[
                ReviewSlotRequest {
                    coding_agent: CodingAgent::ClaudeCode,
                    model: "claude-opus-5-5".to_string(),
                    effort: "high".to_string(),
                },
                ReviewSlotRequest {
                    coding_agent: CodingAgent::ClaudeCode,
                    model: "claude-opus-5-5".to_string(),
                    effort: "medium".to_string(),
                },
            ],
            true,
        )
        .await;
        assert_eq!(agent_roster.available.len(), 1);
        assert_eq!(agent_roster.available[0].effort, "medium");
        assert_eq!(agent_roster.unavailable.len(), 1);
        assert!(
            agent_roster.unavailable[0]
                .reason
                .starts_with(OFF_LADDER_REASON),
            "{}",
            agent_roster.unavailable[0].reason
        );

        // Agent capabilities omit off-ladder high effort on Claude Code.
        let agent_caps = resolve_review_capabilities_with_offer(
            &pool,
            &catalog,
            &routes,
            &offer,
            None,
            &HashMap::new(),
            true,
        )
        .await;
        let claude = agent_caps
            .harnesses
            .iter()
            .find(|h| h.coding_agent == CodingAgent::ClaudeCode)
            .unwrap();
        let opus = claude
            .models
            .iter()
            .find(|m| m.model == "claude-opus-5-5")
            .unwrap();
        assert_eq!(opus.efforts, vec!["medium"]);

        // Owner caller (enforce_ladder = false) may still pick Opus high.
        let owner_roster = resolve_explicit_review_slots_with_offer(
            &pool,
            &catalog,
            &routes,
            Some(&offer),
            &[ReviewSlotRequest {
                coding_agent: CodingAgent::ClaudeCode,
                model: "claude-opus-5-5".to_string(),
                effort: "high".to_string(),
            }],
            false,
        )
        .await;
        assert_eq!(owner_roster.available.len(), 1);
        assert_eq!(owner_roster.available[0].effort, "high");

        // Wholly off-ladder panel returns every slot individually in unavailable.
        let all_off_ladder = resolve_explicit_review_slots_with_offer(
            &pool,
            &catalog,
            &routes,
            Some(&offer),
            &[
                ReviewSlotRequest {
                    coding_agent: CodingAgent::ClaudeCode,
                    model: "claude-opus-5-5".to_string(),
                    effort: "high".to_string(),
                },
                ReviewSlotRequest {
                    coding_agent: CodingAgent::ClaudeCode,
                    model: "claude-opus-5-5".to_string(),
                    effort: "max".to_string(),
                },
            ],
            true,
        )
        .await;
        assert!(all_off_ladder.available.is_empty());
        assert_eq!(all_off_ladder.unavailable.len(), 2);
        assert!(all_off_ladder
            .unavailable
            .iter()
            .all(|u| u.reason.starts_with(OFF_LADDER_REASON)));

        // Same-harness, same-family slots qualify by model ID; same model at different
        // efforts qualifies by model ID and effort so titles stay unique.
        let same_family_roster = resolve_explicit_review_slots_with_offer(
            &pool,
            &catalog,
            &routes,
            Some(&offer),
            &[
                ReviewSlotRequest {
                    coding_agent: CodingAgent::Pi,
                    model: "gpt-6.2-sol".to_string(),
                    effort: "high".to_string(),
                },
                ReviewSlotRequest {
                    coding_agent: CodingAgent::Pi,
                    model: "gpt-6.3-astra".to_string(),
                    effort: "high".to_string(),
                },
                ReviewSlotRequest {
                    coding_agent: CodingAgent::Pi,
                    model: "gemini-4-neon".to_string(),
                    effort: "medium".to_string(),
                },
                ReviewSlotRequest {
                    coding_agent: CodingAgent::Pi,
                    model: "gemini-4-neon".to_string(),
                    effort: "high".to_string(),
                },
            ],
            false,
        )
        .await;
        assert_eq!(same_family_roster.available.len(), 4);
        assert_eq!(
            same_family_roster.available[0].thread_title,
            "Review (Pi · gpt-6.2-sol)"
        );
        assert_eq!(
            same_family_roster.available[1].thread_title,
            "Review (Pi · gpt-6.3-astra)"
        );
        assert_eq!(
            same_family_roster.available[2].thread_title,
            "Review (Pi · gemini-4-neon · medium)"
        );
        assert_eq!(
            same_family_roster.available[3].thread_title,
            "Review (Pi · gemini-4-neon · high)"
        );

        // Alias-normalized duplicate slots (e.g., Copilot Fusion standard == medium)
        // collapse to one available entry and report the duplicate in unavailable.
        let copilot_catalog = StubReviewCatalog {
            registry: crate::llm::model_registry_db::migrated_test_registry(),
            installed: vec![CodingAgent::Copilot],
        };
        let alias_dup_roster = resolve_explicit_review_slots_with_offer(
            &pool,
            &copilot_catalog,
            &routes,
            Some(&offer),
            &[
                ReviewSlotRequest {
                    coding_agent: CodingAgent::Copilot,
                    model: "fusion".to_string(),
                    effort: "standard".to_string(),
                },
                ReviewSlotRequest {
                    coding_agent: CodingAgent::Copilot,
                    model: "fusion".to_string(),
                    effort: "medium".to_string(),
                },
            ],
            false,
        )
        .await;
        assert_eq!(alias_dup_roster.available.len(), 1);
        assert_eq!(alias_dup_roster.available[0].effort, "medium");
        assert_eq!(alias_dup_roster.unavailable.len(), 1);
        assert!(alias_dup_roster.unavailable[0]
            .reason
            .contains("duplicate slot"));

        crate::test_support::teardown_test_db(&db).await;
    }
}

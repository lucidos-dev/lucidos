//! Band-targeted review roster resolution across installed coding-agent families.
//!
//! Each installed and servable coding-agent family selects the lowest runnable
//! rung whose estimated `coding_band` meets or exceeds the tier target,
//! skipping refused models. Uninstalled or unservable families are reported as
//! `unavailable` rather than failing the spawn.

use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use lucidos_core::llm::intelligence_rungs::rung_estimates;
use lucidos_core::runtime::AgentId;

use super::agent_registry::AgentRegistry;
use super::agent_runtime::CodingAgent;
use super::intelligence_ladder::{
    load_with_registry, IntelligenceLadder, IntelligenceRung, LadderSurface, ModelRoutes,
};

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
    if runnable.is_empty() {
        return None;
    }

    let estimates = rung_estimates();
    let target = tier.target_coding_band();
    let estimated: Vec<(
        usize,
        &super::intelligence_ladder::ServedIntelligenceRung,
        i32,
    )> = runnable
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

/// Select reviewer families for `tier`, preferring `preferred_family` (when
/// cross-family) and other cross-family reviewers relative to `parent_agent`.
///
/// On a 3-family host:
/// - `Light` picks 1 cross-family reviewer.
/// - `Standard` picks 2 cross-family reviewers, excluding `parent_agent`.
/// - `Deep` keeps all servable families.
///
/// On 1- or 2-family hosts, fills up to the tier's panel size with remaining
/// servable families so review stays available everywhere.
pub fn select_families_for_tier(
    mut available: Vec<ReviewFamilyEntry>,
    tier: ReviewTier,
    parent_agent: Option<CodingAgent>,
    preferred_family: Option<CodingAgent>,
) -> Vec<ReviewFamilyEntry> {
    let Some(limit) = tier.panel_size() else {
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

    // 2. Remaining cross-family reviewers in canonical order.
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

/// Resolve the available and unavailable review families from `registry`,
/// `routes`, and each family's intelligence ladder for `tier`.
pub async fn resolve_review_roster(
    pool: &PgPool,
    registry: &AgentRegistry,
    routes: &ModelRoutes,
    filter_families: Option<&[CodingAgent]>,
    tier: ReviewTier,
    parent_agent: Option<CodingAgent>,
    preferred_family: Option<CodingAgent>,
) -> ReviewRoster {
    let mut available = Vec::new();
    let mut unavailable = Vec::new();
    let explicit_families = filter_families.is_some_and(|f| !f.is_empty());

    for agent in candidate_families(filter_families) {
        let Some(driver) = registry.get_agent(agent) else {
            unavailable.push(UnavailableReviewFamily {
                coding_agent: agent,
                agent_id: agent.as_str().to_string(),
                display_name: agent.display_name().to_string(),
                reason: "not registered".to_string(),
            });
            continue;
        };

        if !driver.installed_and_usable(pool, routes).await {
            unavailable.push(UnavailableReviewFamily {
                coding_agent: agent,
                agent_id: driver.id().as_str().to_string(),
                display_name: driver.display_name().to_string(),
                reason: "not installed or not servable".to_string(),
            });
            continue;
        }

        let ladder = load_with_registry(
            pool,
            registry,
            routes,
            LadderSurface::from(driver.id().clone()),
        )
        .await;
        let rung = review_rung_for_tier(&ladder, tier, |id, model| {
            registry.is_model_refused(id, model)
        });
        match rung {
            Some(rung) => available.push(ReviewFamilyEntry {
                coding_agent: agent,
                agent_id: driver.id().as_str().to_string(),
                display_name: driver.display_name().to_string(),
                thread_title: driver.review_thread_title(),
                model: rung.model,
                effort: rung.effort,
            }),
            None => unavailable.push(UnavailableReviewFamily {
                coding_agent: agent,
                agent_id: driver.id().as_str().to_string(),
                display_name: driver.display_name().to_string(),
                reason: "no runnable rung on intelligence ladder".to_string(),
            }),
        }
    }

    if !explicit_families {
        available = select_families_for_tier(available, tier, parent_agent, preferred_family);
    }

    ReviewRoster {
        available,
        unavailable,
    }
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
            default_intelligence_rung: default,
            reference: None,
            long_prompt_share: None,
            intelligence_rungs: rungs
                .iter()
                .map(|(m, e, on, is_default)| ServedIntelligenceRung {
                    model: (*m).to_string(),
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
        );
        assert_eq!(
            light.iter().map(|e| e.coding_agent).collect::<Vec<_>>(),
            vec![CodingAgent::Codex]
        );
        let light_pref = select_families_for_tier(
            all.clone(),
            ReviewTier::Light,
            Some(CodingAgent::ClaudeCode),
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
        );
        assert_eq!(deep.len(), 3);

        // 2-family host on Standard falls back to both available, cross-family first.
        let pair = vec![entry(CodingAgent::ClaudeCode), entry(CodingAgent::Codex)];
        let pair_standard = select_families_for_tier(
            pair,
            ReviewTier::Standard,
            Some(CodingAgent::ClaudeCode),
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
        let solo_light =
            select_families_for_tier(solo, ReviewTier::Light, Some(CodingAgent::ClaudeCode), None);
        assert_eq!(solo_light.len(), 1);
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
}

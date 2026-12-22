use std::collections::HashSet;
use std::sync::Arc;

use serde::Serialize;

use super::AgentLadderCatalog;
use crate::llm::coding_agent_models::{offered_row, CcMenuOption};
use crate::llm::intelligence_rungs::{
    intelligence_rung_model_base, rung_estimates, EstimatedPair, IntelligenceRung, LadderSurface,
    SurfacePair, CHAT_EFFORTS, CONTEXT_VARIANT,
};
use crate::llm::model_preferences::parse_intelligence_ladder;
use crate::llm::model_prices::{self, ModelPrice};
use crate::llm::model_registry::{self, ModelRegistry};
use crate::llm::EFFORT_LADDER;
use lucidos_events::core::coding_agent::AgentId;

pub fn drops_context_variant(options: &[CcMenuOption], pick: &str, current: &str) -> bool {
    let runs_variant = |id: &str| model_run_by_options(options, id).ends_with(CONTEXT_VARIANT);
    runs_variant(current)
        && !runs_variant(pick)
        && canonical_model(options, pick) == canonical_model(options, current)
}

pub(crate) fn model_run_by_options(options: &[CcMenuOption], model: &str) -> String {
    offered_row(options, model)
        .map(|row| row.resolved_model.as_deref().unwrap_or(&row.value))
        .unwrap_or(model)
        .to_string()
}

pub fn model_run_by(registry: &dyn AgentLadderCatalog, agent_id: &AgentId, model: &str) -> String {
    let options = registry.model_options(agent_id);
    model_run_by_options(&options, model)
}

/// INVARIANT: Whether `a` and `b` run the same concrete model on `agent`, *context
/// variant* included: the variant is part of the prompt cache's key.
pub fn runs_same_model(
    registry: &dyn AgentLadderCatalog,
    agent_id: &AgentId,
    a: &str,
    b: &str,
) -> bool {
    let options = registry.model_options(agent_id);
    let run = |id: &str| {
        crate::llm::intelligence_rungs::strip_version_pin(&model_run_by_options(&options, id))
    };
    run(a) == run(b)
}

fn canonical_model(options: &[CcMenuOption], model: &str) -> String {
    if options.is_empty() {
        intelligence_rung_model_base(model)
    } else {
        intelligence_rung_model_base(&model_run_by_options(options, model))
    }
}

fn same_intelligence_rung(
    options: &[CcMenuOption],
    a: &IntelligenceRung,
    b: &IntelligenceRung,
) -> bool {
    a.effort == b.effort && canonical_model(options, &a.model) == canonical_model(options, &b.model)
}

pub fn is_offered(
    registry: &dyn AgentLadderCatalog,
    agent_id: &AgentId,
    model: &str,
    effort: &str,
) -> bool {
    registry.validate_model_id(agent_id, model).is_ok()
        && registry
            .validate_effort(agent_id, Some(model), Some(effort))
            .is_ok()
}

pub trait SurfaceOffer {
    fn offers(&self, model: &str, effort: &str) -> bool;
    fn label(&self, model: &str) -> String;
    fn available(&self, model: &str, effort: &str) -> bool {
        self.offers(model, effort)
    }
    fn is_free(&self, model: &str) -> bool;
    fn joining_intelligence_rungs(&self) -> Vec<IntelligenceRung> {
        Vec::new()
    }
    fn catalogue_intelligence_rungs(&self) -> Vec<IntelligenceRung> {
        Vec::new()
    }
    fn effort_vocabulary(&self) -> &'static [&'static str] {
        CHAT_EFFORTS
    }
    fn model_options(&self) -> Arc<[CcMenuOption]> {
        Arc::from([])
    }
    fn surface_display_name(&self) -> String {
        "Lucidos Agent".to_string()
    }
}

pub struct CodingAgentOffer<'a> {
    pub registry: &'a dyn AgentLadderCatalog,
    pub agent_id: AgentId,
}

impl SurfaceOffer for CodingAgentOffer<'_> {
    fn offers(&self, model: &str, effort: &str) -> bool {
        is_offered(self.registry, &self.agent_id, model, effort)
    }

    fn label(&self, model: &str) -> String {
        let options = self.registry.model_options(&self.agent_id);
        offered_row(&options, model)
            .map(|row| row.label.clone())
            .unwrap_or_else(|| model.to_string())
    }

    fn is_free(&self, _model: &str) -> bool {
        false
    }

    fn catalogue_intelligence_rungs(&self) -> Vec<IntelligenceRung> {
        let options = self.model_options();
        let mut rows: Vec<_> = options
            .iter()
            .filter(|row| {
                row.value != "default"
                    && (!row.moving_alias
                        || row
                            .resolved_model
                            .as_deref()
                            .is_some_and(|model| model != row.value))
            })
            .collect();
        rows.sort_by_key(|row| {
            row.resolved_model
                .as_deref()
                .is_some_and(|model| model != row.value)
        });
        let mut pairs = Vec::new();
        for row in rows {
            if self.registry.is_model_refused(&self.agent_id, &row.value) {
                continue;
            }
            for &effort in self.effort_vocabulary() {
                if self.offers(&row.value, effort) {
                    pairs.push(IntelligenceRung::new(&row.value, effort));
                }
            }
        }
        pairs
    }

    fn effort_vocabulary(&self) -> &'static [&'static str] {
        self.registry.effort_vocabulary(&self.agent_id)
    }

    fn model_options(&self) -> Arc<[CcMenuOption]> {
        self.registry.model_options(&self.agent_id)
    }

    fn surface_display_name(&self) -> String {
        self.registry
            .display_name(&self.agent_id)
            .map(str::to_string)
            .unwrap_or_else(|| self.agent_id.as_str().to_string())
    }
}

pub fn effective_ladder(
    surface: &LadderSurface,
    efforts: &'static [&'static str],
    override_value: Option<&str>,
    offered: impl Fn(&str, &str) -> bool,
) -> Vec<IntelligenceRung> {
    match parsed_override(efforts, override_value) {
        Some(pairs) => pairs
            .into_iter()
            .filter(|(model, effort)| offered(model, effort))
            .map(|(model, effort)| IntelligenceRung::new(model, effort))
            .collect(),
        None => shipped_on(surface, offered),
    }
}

fn parsed_override<'a>(
    efforts: &'static [&'static str],
    value: Option<&'a str>,
) -> Option<Vec<(&'a str, &'a str)>> {
    let raw = value?;
    parse_intelligence_ladder(raw, efforts).ok()
}

fn shipped_pair(pair: &SurfacePair) -> IntelligenceRung {
    IntelligenceRung::new(&pair.model, &pair.effort)
}

pub fn copied_from_chat(
    target: &LadderSurface,
    options: &[CcMenuOption],
    chat_on: &[IntelligenceRung],
    offered: impl Fn(&str, &str) -> bool,
) -> Vec<IntelligenceRung> {
    let mut kept: Vec<IntelligenceRung> = Vec::new();
    for pair in chat_on.iter().filter(|p| offered(&p.model, &p.effort)) {
        if !kept
            .iter()
            .any(|k| same_intelligence_rung(options, k, pair))
        {
            kept.push(pair.clone());
        }
    }
    let shipped_at = |pair: &IntelligenceRung| {
        target
            .shipped_pairs()
            .iter()
            .position(|p| same_intelligence_rung(options, &shipped_pair(p), pair))
    };
    kept.sort_by_key(|pair| {
        (
            intelligence_band(target, options, pair).unwrap_or(i32::MAX),
            shipped_at(pair).unwrap_or(usize::MAX),
        )
    });
    kept
}

pub(crate) fn shipped_on(
    surface: &LadderSurface,
    offered: impl Fn(&str, &str) -> bool,
) -> Vec<IntelligenceRung> {
    surface
        .shipped_pairs()
        .iter()
        .filter(|p| {
            offered(&p.model, &p.effort)
                && (p.pinned || !p.dominators.iter().any(|d| offered(&d.model, &d.effort)))
        })
        .map(shipped_pair)
        .collect()
}

fn with_off_pairs(
    surface: &LadderSurface,
    options: &[CcMenuOption],
    on: Vec<IntelligenceRung>,
    offered: impl Fn(&str, &str) -> bool,
) -> Vec<(IntelligenceRung, bool)> {
    let mut all: Vec<(IntelligenceRung, bool)> = on.into_iter().map(|p| (p, true)).collect();
    let mut cursor = 0;
    for shipped in surface.shipped_pairs() {
        let pair = shipped_pair(shipped);
        match all
            .iter()
            .position(|(p, _)| same_intelligence_rung(options, p, &pair))
        {
            Some(at) => cursor = at + 1,
            None if offered(&pair.model, &pair.effort) => {
                all.insert(cursor, (pair, false));
                cursor += 1;
            }
            None => {}
        }
    }
    all
}

pub(super) fn estimate_for(
    options: &[CcMenuOption],
    pair: &IntelligenceRung,
) -> Option<&'static EstimatedPair> {
    rung_estimates().pairs.iter().find(|e| {
        same_intelligence_rung(options, &IntelligenceRung::new(&e.model, &e.effort), pair)
    })
}

fn model_has_estimates(options: &[CcMenuOption], model: &str) -> bool {
    let model = canonical_model(options, model);
    rung_estimates()
        .pairs
        .iter()
        .any(|pair| canonical_model(options, &pair.model) == model)
}

fn intelligence_band(
    surface: &LadderSurface,
    options: &[CcMenuOption],
    pair: &IntelligenceRung,
) -> Option<i32> {
    estimate_for(options, pair).map(|e| surface.profile_band(e))
}

pub fn climbs(surface: &LadderSurface, options: &[CcMenuOption], on: &[IntelligenceRung]) -> bool {
    on.iter()
        .filter_map(|pair| intelligence_band(surface, options, pair))
        .is_sorted()
}

pub fn sorted_by_intelligence(
    surface: &LadderSurface,
    options: &[CcMenuOption],
    on: &[IntelligenceRung],
) -> Vec<IntelligenceRung> {
    let mut sorted = on.to_vec();
    sorted.sort_by_key(|pair| intelligence_band(surface, options, pair).unwrap_or(i32::MAX));
    sorted
}

pub(crate) fn is_estimated(options: &[CcMenuOption], pair: &IntelligenceRung) -> bool {
    estimate_for(options, pair).is_some()
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Band {
    pub multiple: f64,
    pub label: String,
}

pub(crate) const COST_STEPS_PER_DOUBLING: i32 = 6;

pub(crate) const TIME_STEPS_PER_DOUBLING: i32 = 3;

impl Band {
    fn from_multiple(multiple: f64, decimals: usize) -> Self {
        let decimals = if multiple >= 0.5 {
            decimals
        } else {
            let first_digit = (-multiple.log10()).ceil() as usize;
            first_digit.max(2)
        };
        let fixed = format!("{multiple:.decimals$}");
        let trimmed = fixed.trim_end_matches('0');
        let label = if trimmed.ends_with('.') {
            format!("{trimmed}0")
        } else {
            trimmed.to_string()
        };
        Self {
            multiple,
            label: format!("{label}×"),
        }
    }

    pub fn from_cost_steps(steps: i32) -> Self {
        Self::from_steps(steps, COST_STEPS_PER_DOUBLING)
    }

    pub fn from_time_steps(steps: i32) -> Self {
        Self::from_steps(steps, TIME_STEPS_PER_DOUBLING)
    }

    fn from_steps(steps: i32, per_doubling: i32) -> Self {
        Self::from_multiple(2f64.powf(f64::from(steps) / f64::from(per_doubling)), 1)
    }

    pub fn from_intelligence(band: i32, reference: i32) -> Option<Self> {
        (band > 0 && reference > 0)
            .then(|| Self::from_multiple(f64::from(band) / f64::from(reference), 2))
    }

    pub fn included() -> Self {
        Self {
            multiple: 0.0,
            label: "included".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefaultImplementer {
    pub model: String,
    pub effort: Option<String>,
}

impl From<IntelligenceRung> for DefaultImplementer {
    fn from(pair: IntelligenceRung) -> Self {
        Self {
            model: pair.model,
            effort: Some(pair.effort),
        }
    }
}

impl DefaultImplementer {
    pub(crate) fn intelligence_rung(&self) -> Option<IntelligenceRung> {
        self.effort
            .as_deref()
            .map(|e| IntelligenceRung::new(&self.model, e))
    }
}

pub fn model_default_effort(
    registry: &dyn AgentLadderCatalog,
    agent_id: &AgentId,
    model_registry: &ModelRegistry,
    model: &str,
) -> Option<String> {
    let options = registry.model_options(agent_id);
    if let Some(effort) = offered_row(&options, model).and_then(|row| row.default_effort.as_deref())
    {
        return Some(effort.to_string());
    }
    model_registry::default_effort(
        model_registry,
        &crate::llm::intelligence_rungs::strip_version_pin(&model_run_by_options(&options, model)),
    )
    .map(str::to_string)
}

/// INVARIANT: Fill what a pick left out, after the thread's own memory had its say.
///
/// No model takes the default implementer whole, or its model beside a
/// picked effort. A model with no effort runs at its *default effort*
/// (`model_default_effort`), unless the backend refuses that tier.
pub fn fill_pick(
    registry: &dyn AgentLadderCatalog,
    agent_id: &AgentId,
    model: Option<String>,
    effort: Option<String>,
    default: Option<&DefaultImplementer>,
    default_effort: impl Fn(&str) -> Option<String>,
) -> (Option<String>, Option<String>) {
    match (model, effort) {
        (None, None) => (
            default.map(|d| d.model.clone()),
            default.and_then(|d| d.effort.clone()),
        ),
        (None, Some(effort)) => (default.map(|d| d.model.clone()), Some(effort)),
        (Some(model), None) => {
            let effort = default_effort(&model).filter(|e| {
                registry
                    .validate_effort(agent_id, Some(&model), Some(e))
                    .is_ok()
            });
            (Some(model), effort)
        }
        picked => picked,
    }
}

pub fn fallback_effort(
    registry: &dyn AgentLadderCatalog,
    agent_id: &AgentId,
    served: &str,
    default: Option<&DefaultImplementer>,
    default_effort: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    match default.filter(|d| runs_same_model(registry, agent_id, &d.model, served)) {
        Some(default) => default.effort.clone(),
        None => {
            fill_pick(
                registry,
                agent_id,
                Some(served.to_string()),
                None,
                None,
                default_effort,
            )
            .1
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ServedIntelligenceRung {
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_group: Option<String>,
    pub effort: String,
    pub label: String,
    pub on: bool,
    pub estimated: bool,
    pub cost: Option<Band>,
    pub intelligence: Option<Band>,
    pub time: Option<Band>,
    pub is_default: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OnIntelligenceRung {
    pub model: String,
    pub effort: String,
    pub label: String,
    pub estimated: bool,
    pub intelligence: Option<Band>,
    pub cost: Option<Band>,
    pub time: Option<Band>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct IntelligenceLadder {
    pub surface: LadderSurface,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coding_agent: Option<AgentId>,
    pub source: String,
    pub estimated: String,
    pub customised: bool,
    pub climbs: bool,
    #[serde(rename = "shipped_rungs")]
    pub shipped_intelligence_rungs: Vec<IntelligenceRung>,
    #[serde(skip)]
    pub(crate) frontier_intelligence_rungs: Vec<IntelligenceRung>,
    #[serde(rename = "default_rung")]
    pub default_intelligence_rung: Option<IntelligenceRung>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub automatic_trigger_model: Option<String>,
    pub reference: Option<IntelligenceRung>,
    pub long_prompt_share: Option<LongPromptShare>,
    #[serde(rename = "rungs")]
    pub intelligence_rungs: Vec<ServedIntelligenceRung>,
    #[serde(skip)]
    pub(crate) model_options: Arc<[CcMenuOption]>,
    #[serde(skip)]
    pub(crate) display_name: String,
}

impl IntelligenceLadder {
    pub(super) fn model_has_estimates(&self, model: &str) -> bool {
        model_has_estimates(&self.model_options, model)
    }

    pub fn pairs(&self) -> Vec<IntelligenceRung> {
        self.intelligence_rungs
            .iter()
            .filter(|r| r.on)
            .map(|r| IntelligenceRung::new(&r.model, &r.effort))
            .collect()
    }

    pub fn on_intelligence_rungs(&self) -> Vec<OnIntelligenceRung> {
        self.intelligence_rungs
            .iter()
            .filter(|r| r.on)
            .map(|r| OnIntelligenceRung {
                model: r.model.clone(),
                effort: r.effort.clone(),
                label: r.label.clone(),
                estimated: r.estimated,
                intelligence: r.intelligence.clone(),
                cost: r.cost.clone(),
                time: r.time.clone(),
            })
            .collect()
    }

    pub fn position_of(&self, pick: &IntelligenceRung) -> Option<usize> {
        self.intelligence_rungs.iter().position(|r| {
            same_intelligence_rung(
                &self.model_options,
                &IntelligenceRung::new(&r.model, &r.effort),
                pick,
            )
        })
    }

    pub fn on_position_of(&self, pick: &IntelligenceRung) -> Option<usize> {
        let at = self
            .position_of(pick)
            .filter(|&at| self.intelligence_rungs[at].on)?;
        Some(
            self.intelligence_rungs[..at]
                .iter()
                .filter(|r| r.on)
                .count(),
        )
    }

    pub fn lists_model(&self, model: &str) -> bool {
        let model = canonical_model(&self.model_options, model);
        self.intelligence_rungs
            .iter()
            .any(|r| r.on && canonical_model(&self.model_options, &r.model) == model)
    }

    pub fn on_with(&self, pair: &IntelligenceRung) -> Option<Vec<IntelligenceRung>> {
        let at = self.position_of(pair)?;
        Some(
            self.intelligence_rungs
                .iter()
                .enumerate()
                .filter(|(i, r)| r.on || *i == at)
                .map(|(_, r)| IntelligenceRung::new(&r.model, &r.effort))
                .collect(),
        )
    }

    pub(super) fn frontier_with(&self, pick: &IntelligenceRung) -> Option<Vec<IntelligenceRung>> {
        let at = self.position_of(pick)?;
        Some(
            self.intelligence_rungs
                .iter()
                .enumerate()
                .filter_map(|(i, row)| {
                    let pair = IntelligenceRung::new(&row.model, &row.effort);
                    (i == at || self.frontier_intelligence_rungs.contains(&pair)).then_some(pair)
                })
                .collect(),
        )
    }

    pub fn on_without_model(&self, model: &str) -> Vec<IntelligenceRung> {
        let model = canonical_model(&self.model_options, model);
        self.pairs()
            .into_iter()
            .filter(|p| canonical_model(&self.model_options, &p.model) != model)
            .collect()
    }

    pub fn intelligence_rungs_set_to(
        &self,
        asked: &[IntelligenceRung],
        default_model: Option<&str>,
    ) -> Result<Vec<IntelligenceRung>, String> {
        self.validate_selection(
            asked,
            default_model,
            self.default_intelligence_rung.as_ref(),
        )
    }

    pub(super) fn validate_switch(
        &self,
        asked: &[IntelligenceRung],
        default_model: Option<&str>,
    ) -> Result<Vec<IntelligenceRung>, String> {
        let enabled = self
            .default_intelligence_rung
            .as_ref()
            .filter(|pair| self.on_position_of(pair).is_some());
        self.validate_selection(
            asked,
            default_model.filter(|_| self.default_intelligence_rung.is_none()),
            enabled,
        )
    }

    pub(super) fn update_saved_switch(
        &self,
        saved: &mut Vec<IntelligenceRung>,
        pick: &IntelligenceRung,
        on: bool,
    ) -> Result<(), String> {
        let at = self
            .position_of(pick)
            .ok_or_else(|| format!("{pick} is no longer offered."))?;
        saved.retain(|pair| self.position_of(pair) != Some(at));
        if on {
            let insert_at = saved
                .iter()
                .position(|pair| self.position_of(pair).is_some_and(|position| position > at))
                .unwrap_or(saved.len());
            let row = &self.intelligence_rungs[at];
            saved.insert(insert_at, IntelligenceRung::new(&row.model, &row.effort));
        }
        Ok(())
    }

    fn validate_selection(
        &self,
        asked: &[IntelligenceRung],
        default_model: Option<&str>,
        default: Option<&IntelligenceRung>,
    ) -> Result<Vec<IntelligenceRung>, String> {
        let ladder = self.ladder_name();
        if asked.is_empty() {
            return Err(format!("Name at least one rung for {ladder}."));
        }
        let mut positions = Vec::with_capacity(asked.len());
        for pair in asked {
            let at = self
                .position_of(pair)
                .ok_or_else(|| format!("{pair} is not offered on {ladder}."))?;
            if positions.contains(&at) {
                return Err(format!("{pair} is named twice."));
            }
            positions.push(at);
        }
        if let Some(default) = default {
            if self
                .position_of(default)
                .is_some_and(|at| !positions.contains(&at))
            {
                return Err(format!(
                    "{default} is the default rung of {ladder}, so it stays on. Pick another \
                     default first."
                ));
            }
        } else if let Some(model) = default_model {
            let model = canonical_model(&self.model_options, model);
            let runs_default = |&at: &usize| {
                canonical_model(&self.model_options, &self.intelligence_rungs[at].model) == model
            };
            if !positions.iter().any(runs_default) {
                return Err(format!(
                    "'{model}' is the default model of {ladder}, so a rung that runs it stays \
                     on. Pick another default first."
                ));
            }
        }
        Ok(positions
            .into_iter()
            .map(|at| {
                let intelligence_rung = &self.intelligence_rungs[at];
                IntelligenceRung::new(&intelligence_rung.model, &intelligence_rung.effort)
            })
            .collect())
    }

    pub fn intelligence_rungs_without(
        &self,
        model: &str,
        default_model: Option<&str>,
    ) -> Result<Vec<IntelligenceRung>, String> {
        let ladder = self.ladder_name();
        if !self.lists_model(model) {
            return Err(format!("No rung that is on runs '{model}' on {ladder}."));
        }
        self.refuse_the_default(model, default_model)?;
        let pairs = self.on_without_model(model);
        if pairs.is_empty() {
            return Err(format!(
                "'{model}' is the only model on {ladder}. Turn another model on first."
            ));
        }
        Ok(pairs)
    }

    pub fn refuse_the_default(
        &self,
        model: &str,
        default_model: Option<&str>,
    ) -> Result<(), String> {
        if default_model.is_some_and(|default| {
            canonical_model(&self.model_options, default)
                == canonical_model(&self.model_options, model)
        }) {
            return Err(format!(
                "'{model}' runs the default rung of {}. Pick another default first.",
                self.ladder_name()
            ));
        }
        Ok(())
    }

    fn ladder_name(&self) -> String {
        format!("the {} intelligence ladder", self.display_name)
    }

    pub fn swap_suggestions(
        &self,
        refused: &IntelligenceRung,
        also_refused: impl Fn(&str) -> bool,
    ) -> Vec<IntelligenceRung> {
        const PER_SIDE: usize = 2;
        let refused_model = canonical_model(&self.model_options, &refused.model);
        let runs_refused = |intelligence_rung: &ServedIntelligenceRung| {
            canonical_model(&self.model_options, &intelligence_rung.model) == refused_model
        };
        let at = self
            .position_of(refused)
            .or_else(|| self.intelligence_rungs.iter().position(runs_refused))
            .unwrap_or(self.intelligence_rungs.len());
        let others = |range: &mut dyn Iterator<Item = usize>| -> Vec<usize> {
            range
                .filter(|&i| {
                    let intelligence_rung = &self.intelligence_rungs[i];
                    intelligence_rung.on
                        && !runs_refused(intelligence_rung)
                        && !also_refused(&intelligence_rung.model)
                })
                .collect()
        };
        let above = others(&mut (at + 1..self.intelligence_rungs.len()));
        let below = others(&mut (0..at).rev());
        let take_above = above
            .len()
            .min((2 * PER_SIDE).saturating_sub(below.len().min(PER_SIDE)));
        let take_below = below.len().min(2 * PER_SIDE - take_above);
        let mut picked: Vec<usize> = above[..take_above]
            .iter()
            .chain(&below[..take_below])
            .copied()
            .collect();
        picked.sort_by_key(|&i| (i.abs_diff(at), i < at));
        picked
            .into_iter()
            .map(|i| {
                let intelligence_rung = &self.intelligence_rungs[i];
                IntelligenceRung::new(&intelligence_rung.model, &intelligence_rung.effort)
            })
            .collect()
    }

    /// INVARIANT: The one model a failed trigger run's card offers: the nearest rung on
    /// another model that `route` serves. A rung on the failing model's own provider
    /// wins, so the run's text stays where the owner sent it (ADR 0247).
    pub fn switch_suggestion(
        &self,
        failing: &IntelligenceRung,
        route: impl Fn(&str) -> Option<model_registry::ProviderKind>,
    ) -> Option<crate::engine::thread_events::permission::batch::TriggerModelPick> {
        let failing_provider = route(&failing.model);
        let served: Vec<_> = self
            .swap_suggestions(failing, |_| false)
            .into_iter()
            .filter_map(|intelligence_rung| {
                let provider = route(&intelligence_rung.model)?;
                Some(
                    crate::engine::thread_events::permission::batch::TriggerModelPick {
                        model: intelligence_rung.model,
                        provider,
                        reasoning_effort: Some(intelligence_rung.effort),
                    },
                )
            })
            .collect();
        served
            .iter()
            .find(|pick| Some(pick.provider) == failing_provider)
            .or_else(|| served.first())
            .cloned()
    }

    pub fn check_pick(&self, pick: &IntelligenceRung) -> Result<(), String> {
        if self
            .position_of(pick)
            .is_some_and(|at| self.intelligence_rungs[at].on)
        {
            return Ok(());
        }
        Err(format!(
            "{pick} is not a rung on the {} intelligence ladder. {}",
            self.display_name,
            self.intelligence_rung_list()
        ))
    }

    pub fn check_runnable_pick(
        &self,
        pick: &IntelligenceRung,
        refused: impl Fn(&AgentId, &str) -> bool,
    ) -> Result<(), String> {
        self.check_pick(pick)?;
        match &self.coding_agent {
            Some(agent) if refused(agent, &pick.model) => Err(format!(
                "{} swapped {} for another model on this account, so no agent picks it \
                 until it serves again or the owner takes it off the ladder. {}",
                self.display_name,
                pick.model,
                self.intelligence_rung_list_where(|p| !refused(agent, &p.model))
            )),
            _ => Ok(()),
        }
    }

    pub(super) fn intelligence_rung_list(&self) -> String {
        self.intelligence_rung_list_where(|_| true)
    }

    fn intelligence_rung_list_where(&self, keep: impl Fn(&IntelligenceRung) -> bool) -> String {
        let on = self
            .pairs()
            .iter()
            .filter(|p| keep(p))
            .map(IntelligenceRung::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "Pick one of: {on}. Run `lucidos intelligence-ladder --surface {}` to see each \
             rung's intelligence, cost and time.",
            self.surface.as_wire()
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct LongPromptShare {
    pub effective: f64,
    pub set: Option<f64>,
    pub measured: Option<f64>,
    pub line_tokens: i64,
}

/// INVARIANT: How much a model's average call costs at `share` over the long-prompt
/// line, as a multiple of its base-tier cost. Only a long tier that starts at
/// [`LONG_PROMPT_TOKENS`] counts, since `share` is measured against that line.
fn long_prompt_weight(price: &ModelPrice, share: f64) -> f64 {
    price
        .long
        .filter(|long| long.threshold_tokens == LONG_PROMPT_TOKENS.unsigned_abs())
        .map_or(1.0, |long| 1.0 - share + share * long.factor)
}

pub(super) fn steps_of(ratio: f64) -> f64 {
    f64::from(COST_STEPS_PER_DOUBLING) * ratio.log2()
}

fn list_cost_steps(estimate: &EstimatedPair, share: f64) -> Option<f64> {
    let price = model_prices::price_of(&estimate.model)?;
    Some(
        f64::from(estimate.token_band)
            + steps_of(price.output)
            + steps_of(long_prompt_weight(&price, share)),
    )
}

fn grid_steps(steps: f64) -> i32 {
    steps.round() as i32
}

struct ReferenceBands {
    pair: IntelligenceRung,
    intelligence: i32,
    cost_steps: Option<f64>,
    time: i32,
}

pub fn assemble(
    surface: LadderSurface,
    offer: &impl SurfaceOffer,
    override_value: Option<&str>,
    default: Option<DefaultImplementer>,
    reference: Option<IntelligenceRung>,
    long_prompt_share: Option<LongPromptShare>,
) -> IntelligenceLadder {
    let options = offer.model_options();
    let efforts = offer.effort_vocabulary();
    let share = long_prompt_share.map_or(0.0, |s| s.effective);
    let offered = |model: &str, effort: &str| offer.offers(model, effort);
    let reference = reference.and_then(|pair| {
        estimate_for(&options, &pair).map(|e| ReferenceBands {
            intelligence: surface.profile_band(e),
            cost_steps: list_cost_steps(e, share),
            time: e.time_band,
            pair: IntelligenceRung::new(&e.model, &e.effort),
        })
    });
    let available = |model: &str, effort: &str| offer.available(model, effort);
    let frontier = shipped_on(&surface, available);
    let mut defaults = frontier.clone();
    let default_intelligence_rung = default
        .as_ref()
        .and_then(DefaultImplementer::intelligence_rung);
    let available_default = default_intelligence_rung
        .as_ref()
        .filter(|p| available(&p.model, &p.effort));
    let mut unshipped_default_pairs = Vec::new();
    if let Some(default) = default.filter(|default| {
        surface.coding_agent_id().is_some() && !model_has_estimates(&options, &default.model)
    }) {
        for (rank, &effort) in EFFORT_LADDER.iter().enumerate() {
            if !efforts.contains(&effort) || !available(&default.model, effort) {
                continue;
            }
            let pair = IntelligenceRung::new(&default.model, effort);
            if !surface
                .shipped_pairs()
                .iter()
                .any(|shipped| same_intelligence_rung(&options, &shipped_pair(shipped), &pair))
            {
                unshipped_default_pairs.push((rank, pair));
            }
        }
    }
    let shipped_count = defaults.len();
    defaults.extend(unshipped_default_pairs.iter().map(|(_, pair)| pair.clone()));
    if let Some(pair) = available_default.filter(|pair| {
        !defaults
            .iter()
            .any(|p| same_intelligence_rung(&options, p, pair))
    }) {
        defaults.push(pair.clone());
    }
    if defaults.len() != shipped_count {
        defaults = sorted_by_intelligence(&surface, &options, &defaults);
    }
    let customised = parsed_override(efforts, override_value).is_some();
    let on = if customised {
        let mut on = effective_ladder(&surface, efforts, override_value, offered);
        if let Some(pair) = available_default
            .filter(|pair| !on.iter().any(|p| same_intelligence_rung(&options, p, pair)))
        {
            let at = intelligence_band(&surface, &options, pair)
                .and_then(|rank| {
                    on.iter().position(|p| {
                        intelligence_band(&surface, &options, p).is_some_and(|other| other > rank)
                    })
                })
                .unwrap_or(on.len());
            on.insert(at, pair.clone());
        }
        on
    } else {
        defaults.clone()
    };
    let climbs = climbs(&surface, &options, &on);
    let mut all = with_off_pairs(&surface, &options, on, offered);
    if customised {
        for (rank, pair) in unshipped_default_pairs {
            let model = canonical_model(&options, &pair.model);
            let siblings = || {
                all.iter().enumerate().filter_map(|(index, (pair, _))| {
                    if canonical_model(&options, &pair.model) != model {
                        return None;
                    }
                    let effort = EFFORT_LADDER
                        .iter()
                        .position(|&effort| effort == pair.effort)?;
                    Some((index, effort))
                })
            };
            if siblings().any(|(_, effort)| effort == rank) {
                continue;
            }
            let at = siblings()
                .find(|&(_, effort)| effort > rank)
                .map(|(index, _)| index)
                .or_else(|| siblings().next_back().map(|(index, _)| index + 1))
                .unwrap_or(all.len());
            all.insert(at, (pair, false));
        }
    }
    insert_catalogue_intelligence_rungs(&surface, &options, offer, &mut all);
    let intelligence_rungs = all
        .into_iter()
        .map(|(pair, on)| {
            let estimate = estimate_for(&options, &pair);
            let bands = estimate.zip(reference.as_ref());
            let cost = if offer.is_free(&pair.model) {
                Some(Band::included())
            } else {
                bands.and_then(|(e, base)| {
                    let steps = list_cost_steps(e, share)? - base.cost_steps?;
                    Some(Band::from_cost_steps(grid_steps(steps)))
                })
            };
            let group = canonical_model(&options, &pair.model);
            ServedIntelligenceRung {
                model_group: (group != pair.model).then_some(group),
                label: offer.label(&pair.model),
                on,
                estimated: estimate.is_some(),
                intelligence: bands.and_then(|(e, base)| {
                    Band::from_intelligence(surface.profile_band(e), base.intelligence)
                }),
                cost,
                time: bands.map(|(e, base)| Band::from_time_steps(e.time_band - base.time)),
                is_default: default_intelligence_rung
                    .as_ref()
                    .is_some_and(|d| same_intelligence_rung(&options, d, &pair)),
                model: pair.model,
                effort: pair.effort,
            }
        })
        .collect();
    let estimates = rung_estimates();
    let coding_agent = surface.coding_agent_id().cloned();
    IntelligenceLadder {
        surface,
        coding_agent,
        source: estimates.source.clone(),
        estimated: estimates.estimated.clone(),
        customised,
        climbs,
        shipped_intelligence_rungs: defaults,
        frontier_intelligence_rungs: frontier,
        default_intelligence_rung,
        automatic_trigger_model: None,
        reference: reference.map(|base| base.pair),
        long_prompt_share,
        intelligence_rungs,
        model_options: options,
        display_name: offer.surface_display_name(),
    }
}

fn insert_catalogue_intelligence_rungs(
    surface: &LadderSurface,
    options: &[CcMenuOption],
    offer: &impl SurfaceOffer,
    all: &mut Vec<(IntelligenceRung, bool)>,
) {
    let identity =
        |pair: &IntelligenceRung| (canonical_model(options, &pair.model), pair.effort.clone());
    let mut listed: HashSet<_> = all.iter().map(|(pair, _)| identity(pair)).collect();
    let catalogue = offer.catalogue_intelligence_rungs();
    let mut models: HashSet<_> = listed.iter().map(|(model, _)| model.clone()).collect();
    models.extend(
        catalogue
            .iter()
            .map(|pair| canonical_model(options, &pair.model)),
    );
    let joining = offer
        .joining_intelligence_rungs()
        .into_iter()
        .filter(|pair| !models.contains(&canonical_model(options, &pair.model)));
    let band = |pair: &IntelligenceRung| intelligence_band(surface, options, pair);
    let mut bands: Vec<_> = all.iter().map(|(pair, _)| band(pair)).collect();
    for pair in catalogue.into_iter().chain(joining) {
        if !listed.insert(identity(&pair)) {
            continue;
        }
        let rank = band(&pair);
        let at = rank.map_or(all.len(), |rank| {
            // INVARIANT: Enabled pairs bound the slot. An off pair only orders choices within it.
            let end = all
                .iter()
                .zip(&bands)
                .position(|((_, on), other)| *on && other.is_some_and(|other| other > rank))
                .unwrap_or(all.len());
            let start = all[..end]
                .iter()
                .rposition(|(_, on)| *on)
                .map_or(0, |i| i + 1);
            start
                + bands[start..end]
                    .iter()
                    .position(|other| other.is_none_or(|other| other > rank))
                    .unwrap_or(end - start)
        });
        all.insert(at, (pair, false));
        bands.insert(at, rank);
    }
}

pub(crate) const LONG_PROMPT_TOKENS: i64 = 100_000;

pub(crate) fn other_coding_agents(
    registry: &dyn AgentLadderCatalog,
    current: &AgentId,
    installed: impl Fn(&AgentId) -> bool,
) -> Vec<AgentId> {
    registry
        .agent_ids()
        .into_iter()
        .filter(|id| id != current && installed(id))
        .collect()
}

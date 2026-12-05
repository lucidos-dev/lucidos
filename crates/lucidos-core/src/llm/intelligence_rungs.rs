use std::collections::BTreeMap;
use std::sync::LazyLock;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::core::coding_agent::AgentId;
use crate::core::preference_catalog as prefs;

/// Efforts accepted on the Lucidos Agent (chat) intelligence ladder.
pub const CHAT_EFFORTS: &[&str] = prefs::REASONING_EFFORTS;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum LadderSurface {
    Chat,
    CodingAgent(AgentId),
}

impl Serialize for LadderSurface {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_wire())
    }
}

impl<'de> Deserialize<'de> for LadderSurface {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        if raw == "chat" {
            return Ok(Self::Chat);
        }
        AgentId::new(raw)
            .map(Self::CodingAgent)
            .map_err(serde::de::Error::custom)
    }
}

impl LadderSurface {
    pub fn coding_agent_id(&self) -> Option<&AgentId> {
        match self {
            Self::Chat => None,
            Self::CodingAgent(id) => Some(id),
        }
    }

    pub fn as_wire(&self) -> &str {
        match self {
            Self::Chat => "chat",
            Self::CodingAgent(id) => id.as_str(),
        }
    }

    pub fn chat_override_pref(&self) -> Option<&'static prefs::Pref<prefs::Optional>> {
        match self {
            Self::Chat => Some(&prefs::INTELLIGENCE_LADDER_CHAT),
            Self::CodingAgent(_) => None,
        }
    }

    pub fn shipped_pairs(&self) -> &'static [SurfacePair] {
        rung_estimates().surfaces.pairs_for(self.as_wire())
    }

    pub fn profile_band(&self, pair: &EstimatedPair) -> i32 {
        match self {
            Self::Chat => pair.general_band,
            Self::CodingAgent(_) => pair.coding_band,
        }
    }
}

impl From<AgentId> for LadderSurface {
    fn from(id: AgentId) -> Self {
        Self::CodingAgent(id)
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EstimatedPair {
    pub model: String,
    pub effort: String,
    pub general_band: i32,
    pub coding_band: i32,
    pub coding_estimated: bool,
    pub token_band: i32,
    pub time_band: i32,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SurfacePair {
    pub model: String,
    pub effort: String,
    pub on: bool,
    pub pinned: bool,
    pub dominators: Vec<IntelligenceRung>,
}

/// INVARIANT: Each *ladder surface*'s shipped pairs, least to most intelligent on its
/// profile. Keyed by surface wire name (kebab-case or snake_case in JSON).
#[derive(Debug, Deserialize)]
#[serde(transparent)]
pub struct SurfacePairs(pub BTreeMap<String, Vec<SurfacePair>>);

impl SurfacePairs {
    pub fn pairs_for(&self, surface_wire: &str) -> &[SurfacePair] {
        self.0
            .get(surface_wire)
            .or_else(|| self.0.get(&surface_wire.replace('-', "_")))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
}

#[derive(Debug, Deserialize)]
pub struct RungEstimates {
    pub source: String,
    pub estimated: String,
    pub pairs: Vec<EstimatedPair>,
    pub surfaces: SurfacePairs,
}

impl RungEstimates {
    /// Returns the estimated `coding_band` for `(model, effort)`, normalizing
    /// context suffixes and `@default` pins.
    pub fn coding_band(&self, model: &str, effort: &str) -> Option<i32> {
        let base = intelligence_rung_model_base(model);
        self.pairs
            .iter()
            .find(|p| p.model == base && p.effort == effort)
            .map(|p| p.coding_band)
    }
}

pub const RUNG_ESTIMATES_JSON: &str = include_str!("rung_estimates.json");

static RUNG_ESTIMATES: LazyLock<RungEstimates> = LazyLock::new(|| {
    serde_json::from_str(RUNG_ESTIMATES_JSON)
        .expect("llm/rung_estimates.json is malformed: rerun estimate_rungs.py")
});

pub fn rung_estimates() -> &'static RungEstimates {
    &RUNG_ESTIMATES
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntelligenceRung {
    pub model: String,
    pub effort: String,
}

impl IntelligenceRung {
    pub fn new(model: &str, effort: &str) -> Self {
        Self {
            model: model.to_string(),
            effort: effort.to_string(),
        }
    }
}

impl std::fmt::Display for IntelligenceRung {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}={}", self.model, self.effort)
    }
}

pub const CONTEXT_VARIANT: &str = "[1m]";

pub fn intelligence_rung_model_base(id: &str) -> String {
    strip_version_pin(id.strip_suffix(CONTEXT_VARIANT).unwrap_or(id))
}

pub fn strip_version_pin(id: &str) -> String {
    id.replace("@default", "")
}

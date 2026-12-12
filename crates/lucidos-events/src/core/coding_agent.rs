use std::borrow::Borrow;
use std::fmt;
use std::str::FromStr;

/// Opaque, validated kebab-case identifier for a registered coding agent.
///
/// Wire values (`"claude-code"`, `"codex"`, `"pi"`, or any future plugin id)
/// serialize as plain JSON strings. Engine crates dispatch through
/// `AgentRegistry` and `AgentCapabilities` instead of matching concrete names.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize)]
#[serde(transparent)]
pub struct AgentId(String);

impl AgentId {
    /// Validate and construct a kebab-case agent identifier.
    ///
    /// Accepts non-empty lowercase ASCII alphanumeric segments separated by
    /// single hyphens (for example `"claude-code"`, `"codex"`, `"pi"`,
    /// `"stub-agent"`). Rejects empty strings, uppercase letters, underscores,
    /// leading/trailing hyphens, consecutive hyphens, and non-ASCII bytes.
    pub fn new(raw: impl Into<String>) -> Result<Self, String> {
        let value = raw.into();
        if !is_valid_kebab_id(&value) {
            return Err(format!(
                "Invalid coding agent id {value:?}: expected non-empty kebab-case ASCII (a-z, 0-9, single '-')"
            ));
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_inner(self) -> String {
        self.0
    }
}

fn is_valid_kebab_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
        return false;
    }
    let mut prev_hyphen = false;
    for &b in bytes {
        match b {
            b'a'..=b'z' | b'0'..=b'9' => prev_hyphen = false,
            b'-' if !prev_hyphen => prev_hyphen = true,
            _ => return false,
        }
    }
    true
}

impl fmt::Display for AgentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for AgentId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl Borrow<str> for AgentId {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl FromStr for AgentId {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

impl<'de> serde::Deserialize<'de> for AgentId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::new(raw).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CodingAgent {
    ClaudeCode,
    Codex,
    Pi,
    Copilot,
}

/// INVARIANT: Temporary migration bridge tracked in `docs/temporary-measures.md`
/// ("CodingAgent enum-to-AgentRegistry migration bridge").
impl Default for CodingAgent {
    fn default() -> Self {
        Self::LEGACY_DEFAULT
    }
}

impl CodingAgent {
    pub const ALL: [Self; 4] = [Self::ClaudeCode, Self::Codex, Self::Pi, Self::Copilot];

    /// The wire value of each backend, in the order of [`Self::ALL`].
    pub const WIRE_VALUES: [&'static str; 4] = [
        Self::ClaudeCode.as_str(),
        Self::Codex.as_str(),
        Self::Pi.as_str(),
        Self::Copilot.as_str(),
    ];

    pub const LEGACY_DEFAULT: Self = Self::ClaudeCode;

    /// INVARIANT: Kebab-case backend name shared by serde, thread summaries and HTTP.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::Pi => "pi",
            Self::Copilot => "copilot",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
            Self::Pi => "Pi",
            Self::Copilot => "Copilot",
        }
    }

    /// Decode a persisted backend. Only an absent value can use the legacy default.
    pub fn parse_stored(value: Option<&str>) -> Result<Self, String> {
        match value {
            None => Ok(Self::LEGACY_DEFAULT),
            Some(value) => {
                Self::parse(value).ok_or_else(|| format!("Unknown coding agent: {value:?}"))
            }
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|agent| agent.as_str() == s)
    }

    /// INVARIANT: Temporary migration bridge tracked in `docs/temporary-measures.md`
    /// ("CodingAgent enum-to-AgentRegistry migration bridge").
    pub fn agent_id(self) -> AgentId {
        AgentId(self.as_str().to_string())
    }

    /// INVARIANT: Temporary migration bridge tracked in `docs/temporary-measures.md`
    /// ("CodingAgent enum-to-AgentRegistry migration bridge").
    pub fn from_agent_id(id: &AgentId) -> Option<Self> {
        Self::parse(id.as_str())
    }
}

/// INVARIANT: Temporary migration bridge tracked in `docs/temporary-measures.md`
/// ("CodingAgent enum-to-AgentRegistry migration bridge").
impl FromStr for CodingAgent {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_stored(Some(s))
    }
}

impl From<CodingAgent> for AgentId {
    fn from(agent: CodingAgent) -> Self {
        agent.agent_id()
    }
}

impl From<CodingAgent> for crate::llm::spend_cap::SpendCapFallback {
    fn from(agent: CodingAgent) -> Self {
        match agent {
            CodingAgent::ClaudeCode => Self::ClaudeCode,
            CodingAgent::Codex => Self::Codex,
            CodingAgent::Pi => Self::Pi,
            CodingAgent::Copilot => Self::Copilot,
        }
    }
}

impl TryFrom<&AgentId> for CodingAgent {
    type Error = String;

    fn try_from(id: &AgentId) -> Result<Self, Self::Error> {
        Self::from_agent_id(id).ok_or_else(|| format!("Unknown coding agent: {:?}", id.as_str()))
    }
}

impl TryFrom<AgentId> for CodingAgent {
    type Error = String;

    fn try_from(id: AgentId) -> Result<Self, Self::Error> {
        Self::try_from(&id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wire_values_name_every_backend_in_order() {
        assert_eq!(
            CodingAgent::WIRE_VALUES,
            CodingAgent::ALL.map(CodingAgent::as_str)
        );
    }

    #[test]
    fn parse_accepts_only_wire_values() {
        for agent in CodingAgent::ALL {
            assert_eq!(CodingAgent::parse(agent.as_str()), Some(agent));
        }
        assert_eq!(CodingAgent::parse("copilot"), Some(CodingAgent::Copilot));
        assert_eq!(CodingAgent::Copilot.display_name(), "Copilot");
        assert_eq!(
            crate::llm::spend_cap::SpendCapFallback::from(CodingAgent::Copilot),
            crate::llm::spend_cap::SpendCapFallback::Copilot
        );
        assert_eq!(CodingAgent::parse("Copilot"), None);
        assert_eq!(CodingAgent::parse("github-copilot"), None);
        assert_eq!(CodingAgent::parse("pi-next"), None);
        assert_eq!(CodingAgent::parse(""), None);
        assert_eq!(CodingAgent::parse_stored(None), Ok(CodingAgent::ClaudeCode));
        assert_eq!(
            CodingAgent::parse_stored(Some("copilot")),
            Ok(CodingAgent::Copilot)
        );
        assert!(CodingAgent::parse_stored(Some("")).is_err());
        assert!(CodingAgent::parse_stored(Some("pi-next")).is_err());
    }

    #[test]
    fn agent_id_accepts_valid_kebab_case_and_preserves_wire_format() {
        for valid in [
            "claude-code",
            "codex",
            "pi",
            "copilot",
            "stub-agent",
            "agent-2",
        ] {
            let id = AgentId::new(valid).expect("valid kebab-case id");
            assert_eq!(id.as_str(), valid);
            assert_eq!(id.to_string(), valid);
            let json = serde_json::to_string(&id).expect("serializes");
            assert_eq!(json, format!("\"{valid}\""));
            let back: AgentId = serde_json::from_str(&json).expect("deserializes");
            assert_eq!(back, id);
        }
    }

    #[test]
    fn agent_id_rejects_non_kebab_values_including_on_deserialize() {
        for invalid in [
            "",
            " ",
            "-pi",
            "pi-",
            "pi--2",
            "Claude-Code",
            "claude_code",
            "pi next",
            "../pi",
        ] {
            assert!(
                AgentId::new(invalid).is_err(),
                "{invalid:?} must be rejected"
            );
            let json = serde_json::to_string(invalid).unwrap();
            assert!(
                serde_json::from_str::<AgentId>(&json).is_err(),
                "serde must reject {invalid:?}"
            );
        }
    }

    #[test]
    fn coding_agent_and_agent_id_bridge_roundtrips_byte_identically() {
        for agent in CodingAgent::ALL {
            let id: AgentId = agent.into();
            assert_eq!(id.as_str(), agent.as_str());
            assert_eq!(
                serde_json::to_string(&id).unwrap(),
                serde_json::to_string(&agent).unwrap()
            );
            assert_eq!(CodingAgent::from_agent_id(&id), Some(agent));
            assert_eq!(CodingAgent::try_from(&id), Ok(agent));
            assert_eq!(CodingAgent::try_from(id), Ok(agent));
        }

        let unknown = AgentId::new("stub-agent").unwrap();
        assert_eq!(CodingAgent::from_agent_id(&unknown), None);
        assert!(CodingAgent::try_from(&unknown).is_err());
    }
}

use serde::{Deserialize, Serialize};

/// INVARIANT: Which address family an answer came back on.
///
/// The whole feature turns on this distinction. A dual-stack client prefers
/// IPv6, so one probe of a hostname passes while every IPv4 relay is dead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Family {
    Ipv4,
    Ipv6,
}

impl Family {
    pub const BOTH: [Family; 2] = [Family::Ipv4, Family::Ipv6];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Stage {
    Healthy,
    IngressUnreachable,
    BackendUnreachable,
    RouteMissing,
    UnexpectedResponder,
    LocalStackUnavailable,
    LocalEgressBlocked,
}

impl Stage {
    pub fn measured_the_ingress(self) -> bool {
        !matches!(
            self,
            Stage::LocalStackUnavailable | Stage::LocalEgressBlocked
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Verdict {
    Healthy,
    Degraded,
    NotProbed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddressProbe {
    pub address: String,
    pub family: Family,
    pub stage: Stage,
    pub status: Option<u16>,
    pub detail: Option<String>,
}

/// INVARIANT: One family's reading. Both families always appear, so a reader can tell
/// "healthy" from "never asked".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FamilyVerdict {
    pub family: Family,
    pub verdict: Verdict,
    pub healthy: usize,
    pub total: usize,
}

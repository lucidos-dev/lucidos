//! Registry of registered coding-agent drivers.
//!
//! Owned by `LucidosEngine` and assembled by the composition root
//! (`lucidos-engine-bin`). Engine crates look up drivers by opaque [`AgentId`],
//! iterate in registration order for settings/panels/codegen, and delegate
//! capability checks without naming concrete coding agents.

use std::collections::HashMap;
use std::sync::Arc;

use crate::core::preference_catalog::PrefSpec;
use lucidos_core::runtime::{AgentCapabilities, AgentCatalogEntry, AgentId};

use super::agent_backend::{AgentBackend, CodingAgentContext};
use super::agent_driver::{CodingAgentDriver, LegacyCodingAgentDriver};
use super::agent_runtime::CodingAgent;

/// Ordered registry of [`CodingAgentDriver`] implementations plus the legacy
/// default agent id used when an older persisted record omits `coding_agent`.
#[derive(Clone)]
pub struct AgentRegistry {
    drivers: Vec<Arc<dyn CodingAgentDriver>>,
    by_id: HashMap<AgentId, usize>,
    legacy_default: AgentId,
}

impl AgentRegistry {
    /// Construct a validated registry.
    ///
    /// Rejects empty driver lists, duplicate [`AgentId`] registrations, and a
    /// `legacy_default` that is not present in `drivers`.
    pub fn new(
        drivers: Vec<Arc<dyn CodingAgentDriver>>,
        legacy_default: AgentId,
    ) -> Result<Self, String> {
        if drivers.is_empty() {
            return Err("AgentRegistry requires at least one registered driver".to_string());
        }
        let mut by_id = HashMap::with_capacity(drivers.len());
        for (idx, driver) in drivers.iter().enumerate() {
            let id = driver.id().clone();
            if by_id.insert(id.clone(), idx).is_some() {
                return Err(format!(
                    "Duplicate coding agent id registered in AgentRegistry: {:?}",
                    id.as_str()
                ));
            }
        }
        if !by_id.contains_key(&legacy_default) {
            return Err(format!(
                "AgentRegistry legacy_default {:?} is not registered",
                legacy_default.as_str()
            ));
        }
        Ok(Self {
            drivers,
            by_id,
            legacy_default,
        })
    }

    /// INVARIANT: Temporary migration bridge tracked in `docs/temporary-measures.md`
    /// ("CodingAgent enum-to-AgentRegistry migration bridge").
    /// Populates the registry from an [`AgentBackend`] using the three legacy
    /// [`CodingAgent`] variants in canonical order.
    pub fn from_backend(backend: &Arc<dyn AgentBackend>, ctx: &CodingAgentContext) -> Self {
        let drivers: Vec<Arc<dyn CodingAgentDriver>> = CodingAgent::ALL
            .into_iter()
            .map(|agent| {
                let runtime = backend.coding_agent(agent, ctx);
                Arc::new(LegacyCodingAgentDriver::new(
                    agent,
                    Arc::clone(backend),
                    runtime,
                )) as Arc<dyn CodingAgentDriver>
            })
            .collect();
        Self::new(drivers, CodingAgent::LEGACY_DEFAULT.agent_id())
            .expect("CodingAgent::ALL is non-empty, unique, and contains LEGACY_DEFAULT")
    }

    pub fn get(&self, id: &AgentId) -> Option<&Arc<dyn CodingAgentDriver>> {
        self.by_id.get(id).map(|&idx| &self.drivers[idx])
    }

    pub fn get_by_str(&self, id: &str) -> Option<&Arc<dyn CodingAgentDriver>> {
        self.by_id.get(id).map(|&idx| &self.drivers[idx])
    }

    /// INVARIANT: Temporary migration bridge tracked in `docs/temporary-measures.md`
    /// ("CodingAgent enum-to-AgentRegistry migration bridge").
    pub fn get_legacy(&self, agent: CodingAgent) -> Option<&Arc<dyn CodingAgentDriver>> {
        self.get_by_str(agent.as_str())
    }

    pub fn contains(&self, id: &AgentId) -> bool {
        self.by_id.contains_key(id)
    }

    pub fn contains_str(&self, id: &str) -> bool {
        self.by_id.contains_key(id)
    }

    pub fn capabilities(&self, id: &AgentId) -> Option<AgentCapabilities> {
        self.get(id).map(|driver| driver.capabilities())
    }

    pub fn iter(&self) -> impl Iterator<Item = &Arc<dyn CodingAgentDriver>> {
        self.drivers.iter()
    }

    pub fn ids(&self) -> impl Iterator<Item = &AgentId> {
        self.drivers.iter().map(|driver| driver.id())
    }

    pub fn len(&self) -> usize {
        self.drivers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.drivers.is_empty()
    }

    pub fn legacy_default_id(&self) -> &AgentId {
        &self.legacy_default
    }

    /// Decode a persisted coding-agent identifier against this registry.
    ///
    /// Matches [`CodingAgent::parse_stored`]: only `None` falls back to
    /// [`Self::legacy_default_id`]; an unknown or malformed stored string is an
    /// error.
    pub fn parse_stored(&self, value: Option<&str>) -> Result<AgentId, String> {
        match value {
            None => Ok(self.legacy_default.clone()),
            Some(raw) => {
                if let Some(driver) = self.get_by_str(raw) {
                    Ok(driver.id().clone())
                } else {
                    Err(format!("Unknown coding agent: {raw:?}"))
                }
            }
        }
    }

    /// True if `branch` starts with any registered driver's legacy branch
    /// prefix (for example `"claude-code/"`).
    pub fn is_legacy_branch(&self, branch: &str) -> bool {
        self.drivers.iter().any(|driver| {
            driver
                .legacy_branch_prefixes()
                .iter()
                .any(|prefix| branch.starts_with(prefix))
        })
    }

    /// Collect all agent-contributed preference specs in registration order.
    pub fn pref_specs(&self) -> Vec<&'static PrefSpec> {
        self.drivers
            .iter()
            .flat_map(|driver| driver.pref_specs())
            .collect()
    }

    /// Merge all agent-contributed preference specs into the core preference
    /// catalog.
    pub fn merged_pref_specs(&self) -> Result<Vec<&'static PrefSpec>, String> {
        crate::core::preference_catalog::merge_catalog(&self.pref_specs())
    }

    /// Collect static catalog descriptors for every registered agent in
    /// registration order, for `agent-catalog.ts` codegen and settings panels.
    pub fn catalog_entries(&self) -> Vec<AgentCatalogEntry> {
        self.drivers
            .iter()
            .map(|driver| driver.catalog_entry())
            .collect()
    }

    /// Collect all loopback route prefixes exempt from the mutating-request
    /// gate across registered drivers.
    pub fn mutating_gate_exempt_prefixes(&self) -> Vec<&'static str> {
        self.drivers
            .iter()
            .flat_map(|driver| driver.mutating_gate_exempt_prefixes().iter().copied())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::agent_driver::StubAgentDriver;
    use lucidos_core::runtime::{McpSignInTrigger, PermissionModel, SignInKind};

    fn stub_driver(id: &str) -> Arc<dyn CodingAgentDriver> {
        Arc::new(StubAgentDriver::new(id))
    }

    #[test]
    fn new_rejects_empty_duplicate_and_missing_legacy_default() {
        let default_id = AgentId::new("stub-agent").unwrap();
        assert!(AgentRegistry::new(Vec::new(), default_id.clone()).is_err());

        let dup = AgentRegistry::new(
            vec![stub_driver("stub-agent"), stub_driver("stub-agent")],
            default_id.clone(),
        );
        assert!(dup.is_err());

        let missing_default = AgentRegistry::new(
            vec![stub_driver("stub-agent")],
            AgentId::new("other-agent").unwrap(),
        );
        assert!(missing_default.is_err());
    }

    #[test]
    fn registry_preserves_order_and_resolves_by_id_and_str() {
        let alpha = AgentId::new("alpha-agent").unwrap();
        let beta = AgentId::new("beta-agent").unwrap();
        let registry = AgentRegistry::new(
            vec![
                Arc::new(
                    StubAgentDriver::new("alpha-agent")
                        .with_legacy_branch_prefixes(&["alpha-legacy/"])
                        .with_mutating_gate_exempt_prefixes(&["/api/v1/alpha/"]),
                ),
                Arc::new(
                    StubAgentDriver::new("beta-agent").with_capabilities(AgentCapabilities {
                        sign_in_kind: SignInKind::McpOnly,
                        mcp_sign_in_trigger: McpSignInTrigger::OnToolCall,
                        supports_managed_install: true,
                        permission_model: PermissionModel::GateExtension,
                        ..AgentCapabilities::default()
                    }),
                ),
            ],
            alpha.clone(),
        )
        .expect("valid registry");

        assert_eq!(registry.len(), 2);
        assert!(!registry.is_empty());
        assert_eq!(registry.legacy_default_id(), &alpha);
        assert_eq!(
            registry.ids().map(AgentId::as_str).collect::<Vec<_>>(),
            vec!["alpha-agent", "beta-agent"]
        );
        assert!(registry.contains(&alpha));
        assert!(registry.contains_str("beta-agent"));
        assert!(!registry.contains_str("gamma-agent"));
        assert_eq!(
            registry
                .get(&beta)
                .map(|d| d.capabilities().supports_managed_install),
            Some(true)
        );
        assert_eq!(
            registry.capabilities(&beta).map(|c| c.sign_in_kind),
            Some(SignInKind::McpOnly)
        );

        assert_eq!(registry.parse_stored(None), Ok(alpha.clone()));
        assert_eq!(registry.parse_stored(Some("beta-agent")), Ok(beta));
        assert!(registry.parse_stored(Some("")).is_err());
        assert!(registry.parse_stored(Some("gamma-agent")).is_err());

        assert!(registry.is_legacy_branch("alpha-legacy/fix-1"));
        assert!(!registry.is_legacy_branch("beta-legacy/fix-1"));
        assert_eq!(
            registry.mutating_gate_exempt_prefixes(),
            vec!["/api/v1/alpha/"]
        );
    }

    #[test]
    fn legacy_capabilities_match_each_existing_agent_contract() {
        let cc = LegacyCodingAgentDriver::legacy_capabilities(CodingAgent::ClaudeCode);
        assert_eq!(cc.sign_in_kind, SignInKind::CliLogin);
        assert_eq!(cc.mcp_sign_in_trigger, McpSignInTrigger::OnToolCall);
        assert!(cc.supports_side_questions);
        assert!(cc.supports_session_copy);
        assert!(cc.supports_cache_keep_alive);
        assert!(cc.supports_plan_gate);
        assert!(cc.supports_account_pin);
        assert!(cc.supports_model_discovery);
        assert!(!cc.supports_managed_install);
        assert_eq!(cc.permission_model, PermissionModel::HookAndFlags);

        let codex = LegacyCodingAgentDriver::legacy_capabilities(CodingAgent::Codex);
        assert_eq!(codex.sign_in_kind, SignInKind::CliLogin);
        assert_eq!(codex.mcp_sign_in_trigger, McpSignInTrigger::OnStatusReport);
        assert!(codex.supports_side_questions);
        assert!(!codex.supports_session_copy);
        assert!(!codex.supports_cache_keep_alive);
        assert!(codex.supports_plan_gate);
        assert!(!codex.supports_account_pin);
        assert!(!codex.supports_model_discovery);
        assert!(!codex.supports_managed_install);
        assert_eq!(codex.permission_model, PermissionModel::SandboxApproval);

        let pi = LegacyCodingAgentDriver::legacy_capabilities(CodingAgent::Pi);
        assert_eq!(pi.sign_in_kind, SignInKind::None);
        assert_eq!(pi.mcp_sign_in_trigger, McpSignInTrigger::None);
        assert!(pi.supports_side_questions);
        assert!(!pi.supports_session_copy);
        assert!(!pi.supports_cache_keep_alive);
        assert!(pi.supports_plan_gate);
        assert!(!pi.supports_account_pin);
        assert!(!pi.supports_model_discovery);
        assert!(pi.supports_managed_install);
        assert_eq!(pi.permission_model, PermissionModel::GateExtension);
    }
}

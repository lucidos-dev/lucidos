use serde::{Deserialize, Serialize};

pub const VERSION: u32 = 6;
pub const MIN_SUPPORTED_VERSION: u32 = 5;
const GATEWAY: &[&str] = &["trusted-remote-client", "opaque-remote-content"];
/// What an engine must report before a client speaks to it. The generated
/// constants carry it, so the page can check an engine too.
pub const ENGINE: &[&str] = &["workspace-api-v1"];
/// The engine calls its gateway at the https loopback origin. An older engine
/// calls plain http, which the gateway answers with a 301
/// (docs/temporary-measures.md, "Respawn engines older than the https loopback").
/// Optional, so a peer gateway still serves an older engine.
pub const LOOPBACK_TLS: &str = "loopback-tls";
pub const CLAIM_BOUND_CONTRACT: &str = "claim-bound-contract";
pub const PEER_SERVED_CLIENT: &str = "peer-served-client";
pub const OWNER_APPROVAL_SIGNING: &str = "owner-approval-signing";
pub const OWNER_APPROVAL_ENFORCING: &str = "owner-approval-enforcing";
pub const ONGOING_THREADS: &str = "ongoing-threads";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientContract {
    pub min: u32,
    pub max: u32,
    pub capabilities: Vec<String>,
}

impl ClientContract {
    fn new(capabilities: &[&str]) -> Self {
        Self {
            min: MIN_SUPPORTED_VERSION,
            max: VERSION,
            capabilities: capabilities.iter().map(|s| (*s).into()).collect(),
        }
    }

    pub fn gateway() -> Self {
        let mut contract = Self::new(GATEWAY);
        contract.capabilities.push(CLAIM_BOUND_CONTRACT.into());
        contract.capabilities.push(PEER_SERVED_CLIENT.into());
        contract.capabilities.push(OWNER_APPROVAL_SIGNING.into());
        contract
    }
    pub fn engine() -> Self {
        Self::engine_with_owner_approval(true)
    }

    pub fn engine_with_owner_approval(enforcing: bool) -> Self {
        let mut contract = Self::new(ENGINE);
        contract.capabilities.push(LOOPBACK_TLS.into());
        contract.capabilities.push(ONGOING_THREADS.into());
        contract.capabilities.push(OWNER_APPROVAL_SIGNING.into());
        if enforcing {
            contract.capabilities.push(OWNER_APPROVAL_ENFORCING.into());
        }
        contract
    }

    pub fn has(&self, capability: &str) -> bool {
        self.capabilities.iter().any(|c| c == capability)
    }

    pub fn supports_owner_approval_signing(&self) -> bool {
        self.has(OWNER_APPROVAL_SIGNING)
    }

    pub fn enforces_owner_approval(&self) -> bool {
        self.has(OWNER_APPROVAL_ENFORCING)
    }

    pub fn requires_owner_approval_upgrade(&self, engine_enforces: bool) -> bool {
        engine_enforces && !self.supports_owner_approval_signing()
    }

    fn supports(&self, required: &[&str], min: u32, max: u32) -> bool {
        self.min.max(min) <= self.max.min(max) && required.iter().all(|r| self.has(r))
    }

    pub fn supports_gateway(&self) -> bool {
        self.supports(GATEWAY, MIN_SUPPORTED_VERSION, VERSION)
    }

    pub fn supports_engine(&self) -> bool {
        self.supports(ENGINE, MIN_SUPPORTED_VERSION, VERSION)
    }

    pub fn supports_engine_with_gateway(&self, gateway: &Self) -> bool {
        gateway.supports_gateway()
            && !gateway.requires_owner_approval_upgrade(self.enforces_owner_approval())
            && self.supports(
                ENGINE,
                MIN_SUPPORTED_VERSION.max(gateway.min),
                VERSION.min(gateway.max),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gateway_support_never_certifies_engine_support() {
        assert!(ClientContract::gateway().supports_gateway());
        assert!(!ClientContract::gateway().supports_engine());
        assert!(ClientContract::engine().supports_engine());
        assert!(!ClientContract::engine().supports_gateway());
    }

    #[test]
    fn an_engine_without_the_https_loopback_is_still_supported() {
        let mut older = ClientContract::engine();
        older.capabilities.retain(|c| c != LOOPBACK_TLS);
        assert!(older.supports_engine());
        assert!(ClientContract::engine().has(LOOPBACK_TLS));
    }

    #[test]
    fn ongoing_threads_is_an_optional_engine_capability() {
        let mut older = ClientContract::engine();
        assert!(older.has(ONGOING_THREADS));
        assert!(ClientContract::engine_with_owner_approval(false).has(ONGOING_THREADS));
        assert!(!ClientContract::gateway().has(ONGOING_THREADS));
        older.capabilities.retain(|c| c != ONGOING_THREADS);
        assert!(older.supports_engine_with_gateway(&ClientContract::gateway()));
    }

    #[test]
    fn a_gateway_without_the_peer_served_client_is_still_supported() {
        let mut older = ClientContract::gateway();
        older.capabilities.retain(|c| c != PEER_SERVED_CLIENT);
        assert!(older.supports_gateway());
        assert!(ClientContract::gateway().has(PEER_SERVED_CLIENT));
    }

    #[test]
    fn all_three_participants_need_a_common_version() {
        let current_gateway = ClientContract::gateway();
        let current_engine = ClientContract::engine();
        let old_gateway = ClientContract {
            min: MIN_SUPPORTED_VERSION - 1,
            max: MIN_SUPPORTED_VERSION - 1,
            ..ClientContract::gateway()
        };
        let old_engine = ClientContract {
            min: MIN_SUPPORTED_VERSION - 1,
            max: MIN_SUPPORTED_VERSION - 1,
            ..ClientContract::engine()
        };

        assert!(current_engine.supports_engine_with_gateway(&current_gateway));
        assert!(!current_engine.supports_engine_with_gateway(&old_gateway));
        assert!(!old_engine.supports_engine_with_gateway(&current_gateway));
    }

    #[test]
    fn engine_requires_range_and_capabilities() {
        let mut c = ClientContract::engine();
        c.min = 0;
        c.max = VERSION + 1;
        assert!(c.supports_engine());
        c.min = VERSION + 1;
        assert!(!c.supports_engine());
        c.min = MIN_SUPPORTED_VERSION;
        c.max = MIN_SUPPORTED_VERSION - 1;
        assert!(!c.supports_engine());
        c.max = VERSION;
        c.capabilities.clear();
        assert!(!c.supports_engine());
    }

    #[test]
    fn owner_approval_signing_negotiates_without_silent_downgrade() {
        let current_gateway = ClientContract::gateway();
        let current_engine = ClientContract::engine();
        assert!(current_gateway.supports_owner_approval_signing());
        assert!(current_engine.supports_owner_approval_signing());
        assert!(!current_gateway.requires_owner_approval_upgrade(true));

        let mut older_gateway = ClientContract::gateway();
        older_gateway
            .capabilities
            .retain(|c| c != OWNER_APPROVAL_SIGNING);
        assert!(older_gateway.supports_gateway());
        assert!(!older_gateway.supports_owner_approval_signing());
        assert!(!older_gateway.requires_owner_approval_upgrade(false));
        assert!(older_gateway.requires_owner_approval_upgrade(true));
        assert!(!current_engine.supports_engine_with_gateway(&older_gateway));
        let mut older_engine = ClientContract::engine();
        older_engine
            .capabilities
            .retain(|c| c != OWNER_APPROVAL_SIGNING && c != OWNER_APPROVAL_ENFORCING);
        assert!(older_engine.supports_engine_with_gateway(&older_gateway));
        assert!(current_engine.supports_engine_with_gateway(&current_gateway));

        let dual_support_engine = ClientContract::engine_with_owner_approval(false);
        assert!(dual_support_engine.supports_owner_approval_signing());
        assert!(!dual_support_engine.enforces_owner_approval());
        assert!(dual_support_engine.supports_engine_with_gateway(&older_gateway));
    }
}

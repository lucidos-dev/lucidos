use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

pub use lucidos_agent_runtime::engine::coding_agent_updates::{
    check, install, remove, skip, statuses, supported, verdicts, AgentUpdateStatus, AgentVersion,
    CodingAgentUpdateHost, ManagedAgentSpec,
};

use super::{types::SharedEngine, LucidosEngine};

#[async_trait::async_trait]
impl CodingAgentUpdateHost for LucidosEngine {
    fn pool(&self) -> &sqlx::PgPool {
        LucidosEngine::pool(self)
    }

    fn event_bus(&self) -> &dyn lucidos_events::engine::event_bus::EventEmitter {
        &self.event_bus
    }

    fn is_shutting_down(&self) -> bool {
        LucidosEngine::is_shutting_down(self)
    }

    fn managed_agents(&self) -> Vec<ManagedAgentSpec> {
        self.agent_registry()
            .drivers()
            .iter()
            .filter_map(|driver| {
                let upstream = driver.upstream_install_spec()?;
                Some(ManagedAgentSpec {
                    id: driver.id().to_string(),
                    display_name: driver.display_name().to_string(),
                    binary_path_pref_key: driver.binary_path_pref_key(),
                    protocol_revision: driver.protocol_revision(),
                    upstream,
                })
            })
            .collect()
    }

    async fn detect_coding_agent_binary(
        &self,
        agent_id: &str,
        override_path: Option<&str>,
    ) -> crate::runtime::agent_runtime::AgentBinaryStatus {
        let Some(driver) = self.agent_registry().get_by_str(agent_id) else {
            return crate::runtime::agent_runtime::AgentBinaryStatus {
                valid: false,
                path: None,
                source: "missing",
                version: None,
                error: Some(format!("unknown coding agent: {agent_id}")),
            };
        };
        LucidosEngine::detect_coding_agent_binary(self, driver.as_ref(), override_path, true).await
    }

    fn probe_managed_install_usable(
        &self,
        agent_id: &str,
        root: PathBuf,
    ) -> Pin<Box<dyn Future<Output = bool> + Send + 'static>> {
        let driver = self.agent_registry().get_by_str(agent_id).map(Arc::clone);
        let routes = self.model_routes();
        Box::pin(async move {
            match driver {
                Some(driver) => driver.managed_install_usable(&root, &routes).await,
                None => false,
            }
        })
    }
}

pub fn start(engine: &SharedEngine) {
    lucidos_agent_runtime::engine::coding_agent_updates::start(
        engine,
        cfg!(feature = "e2e-test-hooks"),
    );
}

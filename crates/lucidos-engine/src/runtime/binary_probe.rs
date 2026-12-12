pub use lucidos_agent_runtime::runtime::binary_probe::*;

impl crate::engine::LucidosEngine {
    pub async fn probe_coding_agent_version(
        &self,
        label: &str,
        path: &std::path::Path,
    ) -> Option<String> {
        let sandbox = match super::agent_sandbox::Sandbox::resolve_for_probe(
            self.pool(),
            self.workspace_path(),
        )
        .await
        {
            Ok(sandbox) => sandbox,
            Err(error) => {
                crate::log_legacy!("[AgentBinary] {label}: cannot probe the version: {error}");
                return None;
            }
        };
        probe_agent_version_in(label, path, VERSION_PROBE_TIMEOUT, &sandbox).await
    }

    pub async fn detect_coding_agent_binary(
        &self,
        driver: &dyn super::agent_driver::CodingAgentDriver,
        override_path: Option<&str>,
        probe_override: bool,
    ) -> super::AgentBinaryStatus {
        let mut status = driver.detect_binary(override_path).await;
        if status.valid && status.version.is_none() && (probe_override || override_path.is_none()) {
            if let Some(path) = &status.path {
                status.version = self
                    .probe_coding_agent_version(driver.display_name(), std::path::Path::new(path))
                    .await;
            }
        }
        status
    }
}

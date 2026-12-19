use serde::Deserialize;
use std::path::Path;

/// INVARIANT: Wire shape the bash supervisor writes. Plain JSON object so the
/// supervisor (bash + `printf`) doesn't need a JSON encoder, just
/// formatted string interpolation. New fields MUST be optional so an
/// older supervisor + newer engine still parses.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RespawnInfo {
    pub old_pid: u32,
    pub exit_code: i32,
    pub died_at: chrono::DateTime<chrono::Utc>,
    pub supervisor_pid: u32,
}

#[doc(hidden)]
pub fn parse_sidecar(json: &str) -> Result<RespawnInfo, serde_json::Error> {
    serde_json::from_str(json)
}

#[doc(hidden)]
pub const SIDECAR_FILENAME: &str = "engine.last-death.json";

fn sidecar_path(workspace: &Path) -> std::path::PathBuf {
    workspace.join(".lucidos").join(SIDECAR_FILENAME)
}

#[doc(hidden)]
pub fn take_sidecar(workspace: &Path) -> Option<RespawnInfo> {
    let path = sidecar_path(workspace);
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            crate::log_legacy!(
                "[SupervisorRespawn] failed to read {}: {}",
                path.display(),
                e,
            );
            return None;
        }
    };
    if let Err(e) = std::fs::remove_file(&path) {
        crate::log_legacy!(
            "[SupervisorRespawn] failed to remove {}: {}",
            path.display(),
            e,
        );
    }
    match parse_sidecar(&String::from_utf8_lossy(&bytes)) {
        Ok(info) => Some(info),
        Err(e) => {
            crate::log_legacy!(
                "[SupervisorRespawn] failed to parse sidecar: {} (content: {:?})",
                e,
                String::from_utf8_lossy(&bytes),
            );
            None
        }
    }
}

pub async fn emit_if_present(workspace: &Path, bus: &crate::engine::event_bus::EventBus) {
    let Some(info) = take_sidecar(workspace) else {
        return;
    };
    crate::log_legacy!(
        "[SupervisorRespawn] previous engine pid {} died with exit {} at {} (supervisor pid {}) — emitting EngineSupervisorRespawned",
        info.old_pid,
        info.exit_code,
        info.died_at.to_rfc3339(),
        info.supervisor_pid,
    );
    if lucidos_diagnostic_log::fault::is_internal_engine_exit(info.exit_code) {
        crate::internal_faults::record_pending(crate::internal_faults::FaultKind::EngineCrash);
    }
    bus.emit_or_log(
        crate::engine::event_bus::BusEvent::System(
            crate::engine::event_bus::SystemEvent::EngineSupervisorRespawned {
                old_pid: info.old_pid,
                exit_code: info.exit_code,
                died_at: info.died_at,
                supervisor_pid: info.supervisor_pid,
            },
        ),
        "[SupervisorRespawn] EngineSupervisorRespawned",
    )
    .await;
}

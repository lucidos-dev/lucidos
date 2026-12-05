use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use crate::engine::{
    event_bus::{BusEvent, EventBus, SystemEvent},
    managed_binary::{
        ArtifactFormat, Binary, BinaryLayout, InstallError, InstallEvent, InstallSpec,
        InstalledBinary, ReleaseArchive,
    },
    thread_events::MessageOrigin,
};
use crate::install_pin as pin;
use crate::runtime::intelligence_ladder::ModelRoutes;

pub const PROFILES_DIR: &str = lucidos_home::MANAGED_PI_PROFILES_DIR;

pub fn spec() -> &'static InstallSpec {
    static SPEC: LazyLock<InstallSpec> = LazyLock::new(|| InstallSpec {
        display_name: "Pi",
        layout: BinaryLayout {
            format: ArtifactFormat::PackageTree,
            archive_root: pin::BINARY_NAME,
            executable: pin::BINARY_NAME,
        },
        version: pin::VERSION,
        archive: pin::for_target().map(|pin| ReleaseArchive {
            version: crate::install_pin::VERSION,
            file_name: pin.file_name,
            sha256: pin.sha256,
            size_bytes: pin.size_bytes,
        }),
        download_base_url: pin::download_base_url,
        root_path: lucidos_home::managed_pi_dir_in,
        fixture_subpath: ".lucidos/e2e-pi-install",
        remove_subdirectory: Some(PROFILES_DIR),
        path_pref_key: crate::prefs::CODING_AGENT_PI_PATH.key(),
        install_first: "Install Pi in Settings → Coding agents before starting a Pi thread",
    });
    &SPEC
}

pub fn root() -> Result<PathBuf, InstallError> {
    spec().root()
}

pub async fn settings_provider_available(root: &Path, routes: &ModelRoutes) -> bool {
    if let Some(available) = spec().fixture_provider_available(root) {
        return available;
    }
    provider_available(routes).await
}

pub async fn install(
    root: &Path,
    base: &str,
    updating: bool,
    bus: &EventBus,
    actor: Option<MessageOrigin>,
) -> Result<InstalledBinary, InstallError> {
    spec()
        .install(root, base, updating, |event| {
            emit(bus, actor.clone(), event)
        })
        .await
}

pub async fn ensure_pinned_before_turn(
    root: &Path,
    override_path: Option<&str>,
    bus: &EventBus,
) -> Result<Binary, InstallError> {
    spec()
        .ensure_pinned_before_turn(root, override_path, |event| emit(bus, None, event))
        .await
}

async fn emit(bus: &EventBus, actor: Option<MessageOrigin>, event: InstallEvent) {
    bus.emit_or_log(
        BusEvent::System(pinned_install_event(&event, actor)),
        "[Pi] managed binary installer",
    )
    .await;
}

pub(crate) fn pinned_install_event(
    event: &InstallEvent,
    actor: Option<MessageOrigin>,
) -> SystemEvent {
    match event {
        InstallEvent::Started { updating } => SystemEvent::PiInstallStarted {
            version: pin::VERSION.into(),
            updating: *updating,
            actor,
        },
        InstallEvent::Progress(progress) => SystemEvent::PiDownloadProgressed {
            downloaded_bytes: progress.downloaded_bytes,
            total_bytes: progress.total_bytes,
        },
        InstallEvent::Finished(Ok(version)) => SystemEvent::PiInstalled {
            version: version.clone(),
            actor,
        },
        InstallEvent::Finished(Err(error)) => SystemEvent::PiInstallFailed {
            error: error.clone(),
            actor,
        },
    }
}

/// True when any configured Lucidos provider serves at least one model on Pi's menu
/// (ADR 0836).
pub async fn provider_available(routes: &ModelRoutes) -> bool {
    if routes.configured.is_empty() {
        return false;
    }
    let menu = crate::models::pi_model_options();
    let candidates: Vec<_> = match routes.registry.read() {
        Ok(registry) => registry
            .iter()
            .filter(|(model, row)| {
                row.successor.is_none() && menu.iter().any(|opt| opt.value == **model)
            })
            .flat_map(|(model, row)| {
                row.routes
                    .iter()
                    .filter(|r| routes.configured.contains(&r.provider))
                    .map(|r| (r.provider, model.clone(), r.wire_id.clone()))
            })
            .collect(),
        Err(_) => return false,
    };
    for (provider_kind, model, wire) in candidates {
        match &routes.provider {
            Some(provider)
                if !provider
                    .route_available(provider_kind, &model, &wire)
                    .await
                    .unwrap_or(false) => {}
            _ => return true,
        }
    }
    false
}

#[cfg(test)]
/// A managed pi older than the pin counts: its next turn fetches the pin.
pub async fn usable(root: &Path, override_path: Option<&str>, routes: &ModelRoutes) -> bool {
    spec()
        .resolve_installed(root, override_path)
        .is_ok_and(|binary| binary.is_some())
        && settings_provider_available(root, routes).await
}

#[cfg(test)]
#[path = "managed_tests.rs"]
mod tests;

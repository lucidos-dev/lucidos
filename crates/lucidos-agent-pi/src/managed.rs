use std::path::{Path, PathBuf};

use crate::engine::managed_binary::{
    github_archive_platform, ArtifactFormat, Binary, BinaryLayout, GithubChecksumRelease,
    InstallError, UpstreamSpec, GITHUB_ARCHIVE_PLATFORMS, GITHUB_HOST,
};
use crate::runtime::intelligence_ladder::ModelRoutes;

pub const PROFILES_DIR: &str = lucidos_home::MANAGED_PI_PROFILES_DIR;

pub const BINARY_NAME: &str = "pi";
pub const PROTOCOL_REVISION: u32 = 1;

static RELEASES: GithubChecksumRelease = GithubChecksumRelease {
    repo: "earendil-works/pi",
    archive_prefix: BINARY_NAME,
    checksum_file: "SHA256SUMS",
};

pub static UPSTREAM: UpstreamSpec = UpstreamSpec {
    layout: BinaryLayout {
        format: ArtifactFormat::PackageTree,
        archive_root: BINARY_NAME,
        executable: BINARY_NAME,
    },
    root_path: lucidos_home::managed_pi_dir_in,
    source_host: GITHUB_HOST,
    remove_subdirectory: Some(PROFILES_DIR),
    fixture_subpath: Some(".lucidos/e2e-pi-install"),
    platform: github_archive_platform(),
    supported_platforms: GITHUB_ARCHIVE_PLATFORMS,
    latest: || Box::pin(RELEASES.host_release(None)),
    latest_hint: || Box::pin(RELEASES.latest_hint()),
    artifact_url: |version, platform| RELEASES.artifact_url(version, platform),
    release: |version| Box::pin(RELEASES.host_release(Some(version))),
    release_artifacts: |version| Box::pin(RELEASES.artifacts(version)),
};

pub fn root() -> Result<PathBuf, InstallError> {
    UPSTREAM.root()
}

pub async fn settings_provider_available(root: &Path, routes: &ModelRoutes) -> bool {
    if let Some(available) = UPSTREAM.fixture_provider_available(root) {
        return available;
    }
    provider_available(routes).await
}

pub fn resolve_for_turn(root: &Path, override_path: Option<&str>) -> Result<Binary, InstallError> {
    UPSTREAM
        .resolve_binary(
            root,
            override_path,
            std::env::var_os("PATH").as_deref(),
            "Pi",
            crate::prefs::CODING_AGENT_PI_PATH.key(),
        )?
        .ok_or_else(|| {
            InstallError::InvalidInstall(
                "Install Pi in Settings → Coding Agents before starting a Pi thread".into(),
            )
        })
}

/// True when any configured Lucidos provider serves at least one model on Pi's menu
/// (ADR 0836).
pub async fn provider_available(routes: &ModelRoutes) -> bool {
    if routes.configured.is_empty() {
        return false;
    }
    use crate::llm::coding_agent_models::current_builtin;
    use crate::models::matches_model;
    let candidates: Vec<_> = match routes.registry.read() {
        Ok(registry) => registry
            .iter()
            .filter(|(_, row)| current_builtin(row))
            .filter_map(|(model, row)| {
                let route =
                    crate::llm::model_registry::resolve_registered_route(row, None, |provider| {
                        routes.configured.contains(&provider)
                    })
                    .ok()?;
                matches_model(row, model, route.provider, &route.wire_id)
                    .then(|| (route.provider, model.clone(), route.wire_id))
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
#[path = "managed_tests.rs"]
mod tests;

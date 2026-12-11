use std::path::{Path, PathBuf};

use crate::engine::managed_binary::{
    github_archive_platform, ArtifactFormat, Binary, BinaryLayout, GithubChecksumRelease,
    InstallError, UpstreamSpec, GITHUB_ARCHIVE_PLATFORMS, GITHUB_HOST,
};
use crate::llm::ProviderKind;
use crate::runtime::intelligence_ladder::ModelRoutes;

pub const PROFILES_DIR: &str = lucidos_home::MANAGED_COPILOT_PROFILES_DIR;

pub const BINARY_NAME: &str = "copilot";
pub const PROTOCOL_REVISION: u32 = 1;

static RELEASES: GithubChecksumRelease = GithubChecksumRelease {
    repo: "github/copilot-cli",
    archive_prefix: BINARY_NAME,
    checksum_file: "SHA256SUMS.txt",
};

pub static UPSTREAM: UpstreamSpec = UpstreamSpec {
    layout: BinaryLayout {
        format: ArtifactFormat::FlatBinary,
        archive_root: BINARY_NAME,
        executable: BINARY_NAME,
    },
    root_path: lucidos_home::managed_copilot_dir_in,
    source_host: GITHUB_HOST,
    remove_subdirectory: Some(PROFILES_DIR),
    fixture_subpath: Some(".lucidos/e2e-copilot-install"),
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
    provider_available(routes)
}

pub fn provider_available(routes: &ModelRoutes) -> bool {
    routes.configured.contains(&ProviderKind::GitHubCopilot)
}

pub fn resolve_for_turn(root: &Path, override_path: Option<&str>) -> Result<Binary, InstallError> {
    UPSTREAM
        .resolve_binary(
            root,
            override_path,
            std::env::var_os("PATH").as_deref(),
            "Copilot",
            crate::prefs::CODING_AGENT_COPILOT_PATH.key(),
        )?
        .ok_or_else(|| {
            InstallError::InvalidInstall(
                "Install Copilot in Settings → Coding agents before starting a Copilot thread"
                    .into(),
            )
        })
}

#[cfg(test)]
#[path = "managed_tests.rs"]
mod tests;

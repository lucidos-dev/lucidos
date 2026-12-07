//! Release metadata and disk resolution shared by upstream-managed drivers.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::future::BoxFuture;
use semver::Version;

use super::{release_client, BinaryLayout, InstallError, InstalledBinary, ResolvedRelease};
use crate::runtime::agent_runtime::AgentBinaryStatus;

pub type ReleaseArtifactsFuture =
    BoxFuture<'static, Result<BTreeMap<String, ResolvedRelease>, InstallError>>;

pub struct UpstreamSpec {
    pub layout: BinaryLayout,
    /// Takes the Lucidos home directory, not the OS user home.
    pub root_path: fn(&Path) -> PathBuf,
    /// The official metadata origin shown in Settings.
    pub source_host: &'static str,
    pub platform: Option<&'static str>,
    pub supported_platforms: &'static [&'static str],
    pub latest: fn() -> BoxFuture<'static, Result<ResolvedRelease, InstallError>>,
    pub release: fn(Version) -> BoxFuture<'static, Result<ResolvedRelease, InstallError>>,
    pub release_artifacts: fn(Version) -> ReleaseArtifactsFuture,
}

impl UpstreamSpec {
    pub fn supported(&self) -> bool {
        self.platform.is_some()
    }

    pub fn root(&self) -> Result<PathBuf, InstallError> {
        lucidos_home::path()
            .map(|home| (self.root_path)(&home))
            .ok_or_else(|| InstallError::InvalidInstall("HOME is not set".into()))
    }

    pub fn installed_in(
        &self,
        user_home: Option<&Path>,
    ) -> Result<Option<InstalledBinary>, InstallError> {
        match user_home {
            Some(home) if !home.as_os_str().is_empty() => self
                .layout
                .installed(&(self.root_path)(&lucidos_home::path_in(home))),
            _ => Ok(None),
        }
    }

    /// A receipt supplies the version without spawning the binary.
    pub fn detect_installed(&self, user_home: Option<&Path>) -> Option<AgentBinaryStatus> {
        match self.installed_in(user_home) {
            Ok(None) => None,
            Ok(Some(binary)) => Some(AgentBinaryStatus {
                path: Some(binary.binary.display().to_string()),
                source: "managed",
                valid: true,
                error: None,
                version: Some(binary.version),
            }),
            Err(error) => Some(AgentBinaryStatus {
                path: None,
                source: "managed",
                valid: false,
                error: Some(error.to_string()),
                version: None,
            }),
        }
    }
}

/// Bound release documents in both time and memory before parsing them.
pub async fn fetch_release_metadata(url: &str, max_bytes: u64) -> Result<Vec<u8>, InstallError> {
    let mut response = release_client(true)?
        .get(url)
        .timeout(Duration::from_secs(20))
        .send()
        .await?
        .error_for_status()?;
    if response
        .content_length()
        .is_some_and(|size| size > max_bytes)
    {
        return Err(InstallError::TooLarge { limit: max_bytes });
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if (body.len() + chunk.len()) as u64 > max_bytes {
            return Err(InstallError::TooLarge { limit: max_bytes });
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

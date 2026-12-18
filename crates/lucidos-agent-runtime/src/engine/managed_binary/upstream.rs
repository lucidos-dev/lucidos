//! Release metadata and disk resolution shared by upstream-managed drivers.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::future::BoxFuture;
use reqwest::{header, Method, Response, StatusCode, Url};
use semver::Version;

use super::{
    allowed_url, release_client, with_causes, Binary, BinaryLayout, InstallError, InstalledBinary,
    ResolvedRelease, MAX_DOWNLOAD_BYTES,
};
use crate::runtime::agent_runtime::AgentBinaryStatus;

pub type ReleaseArtifactsFuture =
    BoxFuture<'static, Result<BTreeMap<String, ResolvedRelease>, InstallError>>;

pub const GITHUB_API_HOST: &str = "api.github.com";

#[derive(Debug)]
pub struct LatestReleaseHint {
    pub version: Version,
    pub size_bytes: u64,
}

impl From<ResolvedRelease> for LatestReleaseHint {
    fn from(release: ResolvedRelease) -> Self {
        Self {
            version: release.version,
            size_bytes: release.size_bytes,
        }
    }
}

pub struct UpstreamSpec {
    pub layout: BinaryLayout,
    /// Takes the Lucidos home directory, not the OS user home.
    pub root_path: fn(&Path) -> PathBuf,
    /// The official metadata origin shown in Settings.
    pub source_host: &'static str,
    pub remove_subdirectory: Option<&'static str>,
    pub fixture_subpath: Option<&'static str>,
    pub platform: Option<&'static str>,
    pub supported_platforms: &'static [&'static str],
    pub latest: fn() -> BoxFuture<'static, Result<ResolvedRelease, InstallError>>,
    pub latest_hint: fn() -> BoxFuture<'static, Result<LatestReleaseHint, InstallError>>,
    pub artifact_url: fn(&Version, &str) -> String,
    pub release: fn(Version) -> BoxFuture<'static, Result<ResolvedRelease, InstallError>>,
    pub release_artifacts: fn(Version) -> ReleaseArtifactsFuture,
}

impl UpstreamSpec {
    pub fn supported(&self) -> bool {
        self.platform.is_some()
    }

    pub fn root(&self) -> Result<PathBuf, InstallError> {
        #[cfg(feature = "e2e-test-hooks")]
        if let Some(path) = self.fixture_root() {
            return Ok(path);
        }

        lucidos_home::path()
            .map(|home| (self.root_path)(&home))
            .ok_or_else(|| InstallError::InvalidInstall("HOME is not set".into()))
    }

    #[cfg(feature = "e2e-test-hooks")]
    fn fixture_root(&self) -> Option<PathBuf> {
        let subpath = self.fixture_subpath?;
        std::env::var_os("LUCIDOS_WORKSPACE")
            .map(|workspace| PathBuf::from(workspace).join(subpath))
    }

    pub(crate) fn uses_fixture_source(&self, _root: &Path) -> bool {
        #[cfg(feature = "e2e-test-hooks")]
        {
            self.fixture_root().as_deref() == Some(_root)
        }
        #[cfg(not(feature = "e2e-test-hooks"))]
        {
            false
        }
    }

    pub fn fixture_provider_available(&self, root: &Path) -> Option<bool> {
        self.uses_fixture_source(root)
            .then(|| root.join("fixture-provider-ready").is_file())
    }

    pub(crate) async fn check_latest(
        &self,
        root: &Path,
    ) -> Result<LatestReleaseHint, InstallError> {
        if self.uses_fixture_source(root) {
            return self.resolve_release(root, None).await.map(Into::into);
        }
        (self.latest_hint)().await
    }

    pub(crate) fn resolve_from_verdict(
        &self,
        version: Version,
        sha256: &str,
        size_bytes: u64,
    ) -> Result<ResolvedRelease, InstallError> {
        let platform = self.platform.ok_or(InstallError::UnavailablePlatform)?;
        let url = (self.artifact_url)(&version, platform);
        ResolvedRelease::new(version, &url, sha256, size_bytes)
    }

    pub(crate) async fn resolve_release(
        &self,
        _root: &Path,
        version: Option<&Version>,
    ) -> Result<ResolvedRelease, InstallError> {
        #[cfg(feature = "e2e-test-hooks")]
        if self.uses_fixture_source(_root) {
            #[derive(serde::Deserialize)]
            struct FixtureSource {
                version: Version,
                url: String,
                sha256: String,
                size_bytes: u64,
            }
            let file = std::fs::read(_root.join("fixture-source"))?;
            let source: FixtureSource = serde_json::from_slice(&file)
                .map_err(|error| InstallError::InvalidInstall(error.to_string()))?;
            return ResolvedRelease::new(
                source.version,
                &source.url,
                &source.sha256,
                source.size_bytes,
            );
        }

        match version {
            Some(version) => (self.release)(version.clone()).await,
            None => (self.latest)().await,
        }
    }

    /// Resolve on disk. The engine adds version probes for external binaries in its sandbox.
    pub fn detect_binary(
        &self,
        override_path: Option<&str>,
        name: &str,
        pref_key: &str,
    ) -> AgentBinaryStatus {
        let path = std::env::var_os("PATH");
        let result = self.root().and_then(|root| {
            self.resolve_binary(&root, override_path, path.as_deref(), name, pref_key)
        });
        let source = match (override_path, &result) {
            (Some(_), _) => "override",
            (_, Ok(Some(binary))) if binary.version.is_none() => "path",
            (_, Ok(None)) => "not-found",
            _ => "managed",
        };
        match result {
            Ok(Some(binary)) => AgentBinaryStatus {
                source,
                valid: true,
                path: Some(binary.path.display().to_string()),
                version: binary.version,
                error: None,
            },
            Ok(None) => AgentBinaryStatus {
                source,
                valid: false,
                path: None,
                version: None,
                error: None,
            },
            Err(error) => AgentBinaryStatus {
                source,
                valid: false,
                path: override_path.map(str::to_owned),
                version: None,
                error: Some(error.describe(name)),
            },
        }
    }

    pub fn resolve_binary(
        &self,
        root: &Path,
        override_path: Option<&str>,
        path: Option<&std::ffi::OsStr>,
        display_name: &str,
        pref_key: &str,
    ) -> Result<Option<Binary>, InstallError> {
        use crate::runtime::spawn_env::resolve_binary_override;

        if let Some(raw) = override_path {
            let path = resolve_binary_override(raw, display_name, pref_key)
                .map_err(|error| InstallError::InvalidInstall(error.to_string()))?;
            return Ok(Some(Binary {
                path,
                version: None,
            }));
        }
        if let Some(installed) = self.layout.installed(root)? {
            return Ok(Some(installed.into()));
        }
        Ok(path.and_then(|path| {
            use std::os::unix::fs::PermissionsExt;

            std::env::split_paths(path)
                .filter_map(|dir| std::path::absolute(dir.join(self.layout.executable)).ok())
                .find(|path| {
                    path.metadata().is_ok_and(|metadata| {
                        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
                    })
                })
                .map(|path| Binary {
                    path,
                    version: None,
                })
        }))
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

fn metadata_transport(error: reqwest::Error) -> InstallError {
    InstallError::Metadata(with_causes(&error))
}

async fn metadata_request(
    method: Method,
    url: &str,
    follow_redirects: bool,
) -> Result<Response, InstallError> {
    let url = Url::parse(url)
        .ok()
        .filter(allowed_url)
        .ok_or_else(|| InstallError::Metadata("release lookups require HTTPS".into()))?;
    let response = release_client(url.scheme() == "https", follow_redirects)
        .map_err(metadata_transport)?
        .request(method, url)
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(metadata_transport)?;
    let host = response.url().host_str().unwrap_or("the release server");
    let headers = response.headers();
    let rate_limited = response.status() == StatusCode::TOO_MANY_REQUESTS
        || (response.status() == StatusCode::FORBIDDEN
            && (host == GITHUB_API_HOST
                || headers.contains_key(header::RETRY_AFTER)
                || headers
                    .get("x-ratelimit-remaining")
                    .is_some_and(|value| value == "0")));
    if rate_limited {
        return Err(InstallError::RateLimited {
            host: host.to_owned(),
        });
    }
    Ok(response)
}

fn unexpected_status(response: &Response) -> InstallError {
    InstallError::Metadata(format!(
        "HTTP {} from {}",
        response.status(),
        response.url()
    ))
}

pub async fn fetch_release_metadata(url: &str, max_bytes: u64) -> Result<Vec<u8>, InstallError> {
    fetch_bounded_metadata(url, max_bytes, true).await
}

pub(crate) async fn fetch_bounded_metadata(
    url: &str,
    max_bytes: u64,
    follow_redirects: bool,
) -> Result<Vec<u8>, InstallError> {
    let mut response = metadata_request(Method::GET, url, follow_redirects).await?;
    if !response.status().is_success() {
        return Err(unexpected_status(&response));
    }
    let too_large = || InstallError::Metadata(format!("{url} exceeds the {max_bytes} byte limit"));
    if response
        .content_length()
        .is_some_and(|size| size > max_bytes)
    {
        return Err(too_large());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(metadata_transport)? {
        if (body.len() + chunk.len()) as u64 > max_bytes {
            return Err(too_large());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

pub(super) async fn resolve_redirect_location(url: &str) -> Result<Url, InstallError> {
    let response = metadata_request(Method::HEAD, url, false).await?;
    if response.status() != StatusCode::FOUND {
        return Err(unexpected_status(&response));
    }
    let origin = response.url();
    response
        .headers()
        .get(header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|location| origin.join(location).ok())
        .filter(|location| {
            location.origin() == origin.origin()
                && location.username().is_empty()
                && location.password().is_none()
                && location.query().is_none()
                && location.fragment().is_none()
        })
        .ok_or_else(|| InstallError::Metadata(format!("unexpected release redirect from {url}")))
}

pub async fn head_content_length(url: &str) -> Result<u64, InstallError> {
    let response = metadata_request(Method::HEAD, url, true).await?;
    if response.status() == StatusCode::NOT_FOUND {
        return Err(InstallError::UnavailablePlatform);
    }
    if !response.status().is_success() {
        return Err(unexpected_status(&response));
    }
    response
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok()?.parse::<u64>().ok())
        .filter(|size| (1..=MAX_DOWNLOAD_BYTES).contains(size))
        .ok_or_else(|| {
            InstallError::Metadata(format!("missing or invalid archive size from {url}"))
        })
}

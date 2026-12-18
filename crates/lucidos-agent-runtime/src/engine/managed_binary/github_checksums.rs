use std::collections::BTreeMap;

use semver::Version;

use super::upstream::resolve_redirect_location;
use super::{
    fetch_release_metadata, head_content_length, valid_sha256, InstallError, LatestReleaseHint,
    ResolvedRelease,
};

pub const GITHUB_HOST: &str = "github.com";
pub const DARWIN_ARM64: &str = "darwin-arm64";
pub const GITHUB_ARCHIVE_PLATFORMS: &[&str] =
    &[DARWIN_ARM64, "darwin-x64", "linux-arm64", "linux-x64"];

pub const fn github_archive_platform() -> Option<&'static str> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some(DARWIN_ARM64)
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        Some("darwin-x64")
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Some("linux-arm64")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("linux-x64")
    } else {
        None
    }
}

pub async fn github_latest_version(
    releases: &str,
    tag_prefix: &str,
) -> Result<Version, InstallError> {
    let base =
        reqwest::Url::parse(releases).map_err(|error| InstallError::Metadata(error.to_string()))?;
    let location = resolve_redirect_location(&format!("{releases}/latest")).await?;
    let prefix = format!("{}/tag/{tag_prefix}", base.path());
    location
        .path()
        .strip_prefix(&prefix)
        .and_then(|tag| Version::parse(tag).ok())
        .ok_or_else(|| InstallError::Metadata(format!("unexpected release tag from {releases}")))
}

pub struct GithubChecksumRelease {
    pub repo: &'static str,
    pub archive_prefix: &'static str,
    pub checksum_file: &'static str,
}

impl GithubChecksumRelease {
    pub async fn latest_hint(&self) -> Result<LatestReleaseHint, InstallError> {
        let platform = github_archive_platform().ok_or(InstallError::UnavailablePlatform)?;
        self.check(&self.releases_url(), platform).await
    }

    pub async fn host_release(
        &self,
        expected: Option<Version>,
    ) -> Result<ResolvedRelease, InstallError> {
        let platform = github_archive_platform().ok_or(InstallError::UnavailablePlatform)?;
        self.release_at(&self.releases_url(), expected, platform)
            .await
    }

    pub async fn artifacts(
        &self,
        version: Version,
    ) -> Result<BTreeMap<String, ResolvedRelease>, InstallError> {
        let releases = self.releases_url();
        let sums = self.checksums(&releases, &version).await?;
        let mut artifacts = BTreeMap::new();
        for &platform in GITHUB_ARCHIVE_PLATFORMS {
            if let Some(asset) = self.resolve(&releases, &version, &sums, platform).await? {
                artifacts.insert(platform.to_owned(), asset);
            }
        }
        if artifacts.is_empty() {
            return Err(InstallError::UnavailablePlatform);
        }
        Ok(artifacts)
    }

    pub fn artifact_url(&self, version: &Version, platform: &str) -> String {
        self.asset_url(&self.releases_url(), version, &self.archive_name(platform))
    }

    fn releases_url(&self) -> String {
        format!("https://{GITHUB_HOST}/{}/releases", self.repo)
    }

    fn archive_name(&self, platform: &str) -> String {
        format!("{}-{platform}.tar.gz", self.archive_prefix)
    }

    fn asset_url(&self, releases: &str, version: &Version, name: &str) -> String {
        format!("{releases}/download/v{version}/{name}")
    }

    async fn check(
        &self,
        releases: &str,
        platform: &str,
    ) -> Result<LatestReleaseHint, InstallError> {
        let release = self.release_at(releases, None, platform).await?;
        Ok(LatestReleaseHint {
            version: release.version().clone(),
            size_bytes: release.size_bytes(),
        })
    }

    async fn release_at(
        &self,
        releases: &str,
        expected: Option<Version>,
        platform: &str,
    ) -> Result<ResolvedRelease, InstallError> {
        let version = match expected {
            Some(version) => version,
            None => github_latest_version(releases, "v").await?,
        };
        let sums = self.checksums(releases, &version).await?;
        self.resolve(releases, &version, &sums, platform)
            .await?
            .ok_or(InstallError::UnavailablePlatform)
    }

    async fn checksums(&self, releases: &str, version: &Version) -> Result<String, InstallError> {
        let url = self.asset_url(releases, version, self.checksum_file);
        let sums = fetch_release_metadata(&url, 64 * 1024).await?;
        String::from_utf8(sums).map_err(|error| InstallError::Metadata(error.to_string()))
    }

    async fn resolve(
        &self,
        releases: &str,
        version: &Version,
        sums: &str,
        platform: &str,
    ) -> Result<Option<ResolvedRelease>, InstallError> {
        let name = self.archive_name(platform);
        let Some(sha256) = checksum(sums, &name)? else {
            return Ok(None);
        };
        let url = self.asset_url(releases, version, &name);
        let size_bytes = head_content_length(&url).await?;
        ResolvedRelease::new(version.clone(), &url, sha256, size_bytes).map(Some)
    }
}

fn checksum<'a>(sums: &'a str, name: &str) -> Result<Option<&'a str>, InstallError> {
    let mut matches = sums.lines().filter_map(|line| {
        let (hash, file) = line.split_once(char::is_whitespace)?;
        (file.trim_start().trim_start_matches('*') == name).then_some(hash)
    });
    let hash = matches.next();
    if hash.is_some_and(|hash| !valid_sha256(hash)) || matches.next().is_some() {
        return Err(InstallError::Metadata(format!(
            "invalid or duplicate checksum for {name}"
        )));
    }
    Ok(hash)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::{
        body::Body,
        http::{Method, Request, Response},
        Router,
    };

    use super::*;
    use crate::engine::managed_binary::tests::serve_router;

    const SOURCE: GithubChecksumRelease = GithubChecksumRelease {
        repo: "example-org/example-repo",
        archive_prefix: "agent",
        checksum_file: "SHA256SUMS.txt",
    };

    #[tokio::test]
    async fn checks_and_installs_use_only_the_expected_web_routes() {
        let version = Version::new(1, 2, 3);
        let releases = format!("/{}/releases", SOURCE.repo);
        let latest = format!("{releases}/latest");
        let archive = SOURCE.asset_url(&releases, &version, &SOURCE.archive_name(DARWIN_ARM64));
        let checksum = SOURCE.asset_url(&releases, &version, SOURCE.checksum_file);
        let hash = "a".repeat(64);
        let sums = format!("{hash} *{}\n", SOURCE.archive_name(DARWIN_ARM64));
        let location = format!("{releases}/tag/v{version}");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let router = Router::new().fallback({
            let requests = Arc::clone(&requests);
            let (latest, checksum, archive) = (latest.clone(), checksum.clone(), archive.clone());
            move |request: Request<Body>| async move {
                let method = request.method();
                let path = request.uri().path();
                requests
                    .lock()
                    .unwrap()
                    .push((method.clone(), path.to_owned()));
                let response = Response::builder();
                match (method, path) {
                    (&Method::HEAD, path) if path == latest => response
                        .status(302)
                        .header("location", location)
                        .body(Body::empty()),
                    (&Method::GET, path) if path == checksum => response.body(Body::from(sums)),
                    (&Method::HEAD, path) if path == archive => {
                        response.header("content-length", 4096).body(Body::empty())
                    }
                    _ => response.status(404).body(Body::empty()),
                }
                .unwrap()
            }
        });
        let server = serve_router(router, 0).await;
        let base = format!("{}{releases}", server.base);
        let hint = SOURCE.check(&base, DARWIN_ARM64).await.unwrap();
        assert_eq!(hint.version, version);
        assert_eq!(hint.size_bytes, 4096);
        assert_eq!(
            *requests.lock().unwrap(),
            [
                (Method::HEAD, latest.clone()),
                (Method::GET, checksum.clone()),
                (Method::HEAD, archive.clone())
            ]
        );
        requests.lock().unwrap().clear();
        let release = SOURCE.release_at(&base, None, DARWIN_ARM64).await.unwrap();
        assert_eq!(release.version(), &version);
        assert_eq!(release.sha256(), hash);
        assert_eq!(release.size_bytes(), hint.size_bytes);
        assert_eq!(
            *requests.lock().unwrap(),
            [
                (Method::HEAD, latest),
                (Method::GET, checksum),
                (Method::HEAD, archive)
            ]
        );
    }

    #[tokio::test]
    async fn refuses_redirects_outside_the_exact_repo_tag_route() {
        use axum::routing::head;
        for location in [
            "https://example.org/example-org/example-repo/releases/tag/rust-v1.2.3",
            "/other/example-repo/releases/tag/rust-v1.2.3",
            "/example-org/example-repo/releases/tag/rust-v1.2.3/extra",
            "/example-org/example-repo/releases/tag/rust-v1.2.3?extra=1",
            "/example-org/example-repo/releases/tag/v1.2.3",
            "/example-org/example-repo/releases/tag/rust-v1.2.3",
        ] {
            let releases = format!("/{}/releases", SOURCE.repo);
            let server = serve_router(
                Router::new().route(
                    &format!("{releases}/latest"),
                    head(move || async move {
                        (axum::http::StatusCode::FOUND, [("location", location)])
                    }),
                ),
                0,
            )
            .await;
            let version =
                github_latest_version(&format!("{}{releases}", server.base), "rust-v").await;
            if location == "/example-org/example-repo/releases/tag/rust-v1.2.3" {
                assert_eq!(version.unwrap(), Version::new(1, 2, 3));
            } else {
                assert!(
                    matches!(version, Err(InstallError::Metadata(_))),
                    "{location}: {version:?}"
                );
            }
        }
    }

    #[test]
    fn checksums_require_one_valid_digest_for_the_exact_name() {
        let hash = "a".repeat(64);
        let sums = format!("{hash} *agent.tar.gz\n");
        assert_eq!(
            checksum(&sums, "agent.tar.gz").unwrap(),
            Some(hash.as_str())
        );
        assert_eq!(checksum(&sums, "other.tar.gz").unwrap(), None);
        assert!(checksum(&sums.repeat(2), "agent.tar.gz").is_err());
        assert!(checksum("bad agent.tar.gz", "agent.tar.gz").is_err());
    }

    #[tokio::test]
    async fn check_requires_usable_checksum_and_maps_missing_archive_to_unavailable() {
        let version = Version::new(1, 2, 3);
        let releases = format!("/{}/releases", SOURCE.repo);
        let latest = format!("{releases}/latest");
        let checksum_path = SOURCE.asset_url(&releases, &version, SOURCE.checksum_file);
        let archive = SOURCE.asset_url(&releases, &version, &SOURCE.archive_name(DARWIN_ARM64));
        let location = format!("{releases}/tag/v{version}");
        let hash = "a".repeat(64);
        let valid_sums = format!("{hash} *{}\n", SOURCE.archive_name(DARWIN_ARM64));

        for (sums_status, sums_body, archive_status, expect_unavailable) in [
            (404, "", 200, false),
            (200, "not-a-hash *agent-darwin-arm64.tar.gz\n", 200, false),
            (200, "", 200, true),
            (200, valid_sums.as_str(), 404, true),
        ] {
            let latest = latest.clone();
            let checksum_path = checksum_path.clone();
            let archive = archive.clone();
            let location = location.clone();
            let sums_body = sums_body.to_owned();
            let router = Router::new().fallback(move |request: Request<Body>| {
                let latest = latest.clone();
                let checksum_path = checksum_path.clone();
                let archive = archive.clone();
                let location = location.clone();
                let sums_body = sums_body.clone();
                async move {
                    let response = Response::builder();
                    match (request.method(), request.uri().path()) {
                        (&Method::HEAD, path) if path == latest => response
                            .status(302)
                            .header("location", location)
                            .body(Body::empty()),
                        (&Method::GET, path) if path == checksum_path => {
                            response.status(sums_status).body(Body::from(sums_body))
                        }
                        (&Method::HEAD, path) if path == archive => response
                            .status(archive_status)
                            .header("content-length", 4096)
                            .body(Body::empty()),
                        _ => response.status(404).body(Body::empty()),
                    }
                    .unwrap()
                }
            });
            let server = serve_router(router, 0).await;
            let base = format!("{}{releases}", server.base);
            let error = SOURCE.check(&base, DARWIN_ARM64).await.unwrap_err();
            if expect_unavailable {
                assert!(
                    matches!(error, InstallError::UnavailablePlatform),
                    "expected UnavailablePlatform, got {error:?}"
                );
            } else {
                assert!(
                    matches!(error, InstallError::Metadata(_)),
                    "expected Metadata, got {error:?}"
                );
            }
        }
    }
}

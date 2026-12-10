use std::collections::BTreeMap;

use semver::Version;
use serde::Deserialize;

use super::{fetch_release_metadata, InstallError, ResolvedRelease};

pub const GITHUB_API_HOST: &str = "api.github.com";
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

pub struct GithubChecksumRelease {
    pub repo: &'static str,
    pub archive_prefix: &'static str,
    pub checksum_file: &'static str,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    size: u64,
    digest: Option<String>,
}

impl GithubChecksumRelease {
    pub async fn host_release(
        &self,
        expected: Option<Version>,
    ) -> Result<ResolvedRelease, InstallError> {
        let platform = github_archive_platform().ok_or(InstallError::UnavailablePlatform)?;
        let (release, version, sums) = self.fetch(expected.as_ref()).await?;
        self.resolve(&release, &version, &sums, platform)?
            .ok_or(InstallError::UnavailablePlatform)
    }

    pub async fn artifacts(
        &self,
        expected: Version,
    ) -> Result<BTreeMap<String, ResolvedRelease>, InstallError> {
        let (release, version, sums) = self.fetch(Some(&expected)).await?;
        let mut artifacts = BTreeMap::new();
        for &platform in GITHUB_ARCHIVE_PLATFORMS {
            if let Some(asset) = self.resolve(&release, &version, &sums, platform)? {
                artifacts.insert(platform.to_owned(), asset);
            }
        }
        if artifacts.is_empty() {
            return Err(InstallError::UnavailablePlatform);
        }
        Ok(artifacts)
    }

    async fn fetch(
        &self,
        expected: Option<&Version>,
    ) -> Result<(Release, Version, String), InstallError> {
        let route = expected.map_or_else(|| "latest".to_owned(), |v| format!("tags/v{v}"));
        let metadata = fetch_release_metadata(
            &format!(
                "https://{GITHUB_API_HOST}/repos/{}/releases/{route}",
                self.repo
            ),
            2 * 1024 * 1024,
        )
        .await?;
        let (release, version) = self.parse_release(&metadata, expected)?;
        let checksum = release
            .assets
            .iter()
            .find(|asset| asset.name == self.checksum_file)
            .ok_or_else(|| self.invalid("missing checksum file"))?;
        let url = self.asset_url(&release, checksum)?;
        let sums = fetch_release_metadata(&url, 64 * 1024).await?;
        let sums = String::from_utf8(sums).map_err(|error| self.invalid(error))?;
        Ok((release, version, sums))
    }

    fn parse_release(
        &self,
        metadata: &[u8],
        expected: Option<&Version>,
    ) -> Result<(Release, Version), InstallError> {
        let release: Release =
            serde_json::from_slice(metadata).map_err(|error| self.invalid(error))?;
        let version = release
            .tag_name
            .strip_prefix('v')
            .and_then(|tag| Version::parse(tag).ok())
            .ok_or_else(|| self.invalid("unexpected release tag"))?;
        if expected.is_some_and(|expected| *expected != version) {
            return Err(self.invalid("release tag differs from requested version"));
        }
        Ok((release, version))
    }

    fn resolve(
        &self,
        release: &Release,
        version: &Version,
        sums: &str,
        platform: &str,
    ) -> Result<Option<ResolvedRelease>, InstallError> {
        let name = format!("{}-{platform}.tar.gz", self.archive_prefix);
        let Some(asset) = release.assets.iter().find(|asset| asset.name == name) else {
            return Ok(None);
        };
        let url = self.asset_url(release, asset)?;
        let mut matches = sums.lines().filter_map(|line| {
            let (hash, file) = line.split_once(char::is_whitespace)?;
            (file.trim_start().trim_start_matches('*') == name).then_some(hash)
        });
        let sha256 = matches
            .next()
            .filter(|_| matches.next().is_none())
            .ok_or_else(|| self.invalid(format!("expected one checksum for {name}")))?;
        if let Some(digest) = &asset.digest {
            if !digest
                .strip_prefix("sha256:")
                .is_some_and(|digest| digest.eq_ignore_ascii_case(sha256))
            {
                return Err(
                    self.invalid(format!("checksum disagrees with asset digest for {name}"))
                );
            }
        }
        ResolvedRelease::new(version.clone(), &url, sha256, asset.size).map(Some)
    }

    fn asset_url(&self, release: &Release, asset: &Asset) -> Result<String, InstallError> {
        let url = format!(
            "https://github.com/{}/releases/download/{}/{}",
            self.repo, release.tag_name, asset.name
        );
        if asset.browser_download_url != url {
            return Err(self.invalid(format!("unexpected URL for {}", asset.name)));
        }
        Ok(url)
    }

    fn invalid(&self, error: impl std::fmt::Display) -> InstallError {
        InstallError::InvalidInstall(format!("{} release metadata: {error}", self.repo))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_platforms_require_exact_tag_url_size_and_checksum() {
        let source = GithubChecksumRelease {
            repo: "example-org/example-repo",
            archive_prefix: "agent",
            checksum_file: "SHA256SUMS",
        };
        let version = Version::new(1, 2, 3);
        let names: Vec<_> = GITHUB_ARCHIVE_PLATFORMS
            .iter()
            .map(|platform| format!("agent-{platform}.tar.gz"))
            .collect();
        let assets: Vec<_> = names
            .iter()
            .map(|name| serde_json::json!({
                "name": name,
                "size": 4096,
                "browser_download_url": format!("https://github.com/{}/releases/download/v{version}/{name}", source.repo)
            }))
            .collect();
        let metadata = serde_json::json!({"tag_name": format!("v{version}"), "assets": assets});
        let bytes = serde_json::to_vec(&metadata).unwrap();
        assert!(source
            .parse_release(&bytes, Some(&Version::new(1, 2, 4)))
            .is_err());
        let (mut release, parsed) = source.parse_release(&bytes, Some(&version)).unwrap();
        let digest = "a".repeat(64);
        let sums = names
            .iter()
            .map(|name| format!("{digest} *{name}\n"))
            .collect::<String>();
        for platform in GITHUB_ARCHIVE_PLATFORMS {
            let artifact = source
                .resolve(&release, &parsed, &sums, platform)
                .unwrap()
                .unwrap();
            assert_eq!(artifact.version(), &version);
            assert_eq!(artifact.size_bytes(), 4096);
            assert_eq!(artifact.sha256(), digest);
        }
        let resolve =
            |release: &Release, sums: &str| source.resolve(release, &parsed, sums, DARWIN_ARM64);
        assert!(resolve(&release, "").is_err());
        assert!(resolve(&release, &sums.repeat(2)).is_err());
        assert!(resolve(&release, &sums.replace(&digest, "bad")).is_err());
        release.assets[0].size = 0;
        assert!(resolve(&release, &sums).is_err());
        release.assets[0].size = 4096;
        release.assets[0].digest = Some(format!("sha256:{}", "b".repeat(64)));
        assert!(resolve(&release, &sums).is_err());
        release.assets[0].digest = Some(format!("sha256:{}", digest.to_uppercase()));
        assert!(resolve(&release, &sums).is_ok());
        release.assets[0].browser_download_url = "https://example.org/agent.tar.gz".into();
        assert!(resolve(&release, &sums).is_err());
    }
}

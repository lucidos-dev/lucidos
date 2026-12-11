//! OpenAI's standalone Codex release packages.

use std::collections::BTreeMap;

use lucidos_engine::engine::managed_binary::{
    fetch_release_metadata, github_latest_version, head_content_length, ArtifactFormat,
    BinaryLayout, InstallError, LatestReleaseHint, ResolvedRelease, UpstreamSpec, GITHUB_API_HOST,
    GITHUB_HOST,
};
use semver::Version;
use serde::Deserialize;

const REPO: &str = "openai/codex";
const TAG_PREFIX: &str = "rust-v";

pub const SUPPORTED_PLATFORMS: &[&str] = &[
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
    "aarch64-unknown-linux-musl",
    "x86_64-unknown-linux-musl",
];

pub static SPEC: UpstreamSpec = UpstreamSpec {
    layout: BinaryLayout {
        format: ArtifactFormat::FlatPackage {
            manifest: "codex-package.json",
            required_executables: &["bin/codex-code-mode-host", "bin/codex-exec-server"],
        },
        archive_root: "codex",
        executable: "bin/codex",
    },
    root_path: lucidos_home::managed_codex_dir_in,
    source_host: GITHUB_HOST,
    remove_subdirectory: None,
    fixture_subpath: None,
    platform: target(),
    supported_platforms: SUPPORTED_PLATFORMS,
    latest: || Box::pin(fetch_release(None)),
    latest_hint: || Box::pin(latest_hint()),
    artifact_url,
    release: |version| Box::pin(release(version)),
    release_artifacts: |version| Box::pin(release_artifacts(version)),
};

const fn target() -> Option<&'static str> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("aarch64-apple-darwin")
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        Some("x86_64-apple-darwin")
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Some("aarch64-unknown-linux-musl")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("x86_64-unknown-linux-musl")
    } else {
        None
    }
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    digest: Option<String>,
    size: u64,
    browser_download_url: String,
}

fn releases_url() -> String {
    format!("https://{GITHUB_HOST}/{REPO}/releases")
}

fn archive_name(target: &str) -> String {
    format!("codex-package-{target}.tar.gz")
}

fn artifact_url(version: &Version, target: &str) -> String {
    format!(
        "{}/download/{TAG_PREFIX}{version}/{}",
        releases_url(),
        archive_name(target)
    )
}

async fn latest_hint() -> Result<LatestReleaseHint, InstallError> {
    let target = target().ok_or(InstallError::UnavailablePlatform)?;
    let version = github_latest_version(&releases_url(), TAG_PREFIX).await?;
    let size_bytes = head_content_length(&artifact_url(&version, target)).await?;
    Ok(LatestReleaseHint {
        version,
        size_bytes,
    })
}

async fn release(version: Version) -> Result<ResolvedRelease, InstallError> {
    fetch_release(Some(&version)).await
}

async fn release_artifacts(
    version: Version,
) -> Result<BTreeMap<String, ResolvedRelease>, InstallError> {
    let metadata = fetch_metadata(Some(&version)).await?;
    resolve_all(&version, &metadata)
}

async fn fetch_release(expected: Option<&Version>) -> Result<ResolvedRelease, InstallError> {
    let target = target().ok_or(InstallError::UnavailablePlatform)?;
    let metadata = fetch_metadata(expected).await?;
    resolve(target, expected, &metadata)
}

async fn fetch_metadata(expected: Option<&Version>) -> Result<Vec<u8>, InstallError> {
    let route = match expected {
        Some(version) => format!("tags/{TAG_PREFIX}{version}"),
        None => "latest".into(),
    };
    fetch_release_metadata(
        &format!("https://{GITHUB_API_HOST}/repos/{REPO}/releases/{route}"),
        2 * 1024 * 1024,
    )
    .await
}

fn resolve(
    target: &str,
    expected: Option<&Version>,
    metadata: &[u8],
) -> Result<ResolvedRelease, InstallError> {
    let (release, version) = parse_release(expected, metadata)?;
    resolve_target(&release, &version, target)?.ok_or(InstallError::UnavailablePlatform)
}

fn resolve_all(
    expected: &Version,
    metadata: &[u8],
) -> Result<BTreeMap<String, ResolvedRelease>, InstallError> {
    let (release, version) = parse_release(Some(expected), metadata)?;
    let mut resolved = BTreeMap::new();
    for &target in SUPPORTED_PLATFORMS {
        if let Some(asset) = resolve_target(&release, &version, target)? {
            resolved.insert(target.to_owned(), asset);
        }
    }
    if resolved.is_empty() {
        return Err(InstallError::UnavailablePlatform);
    }
    Ok(resolved)
}

fn parse_release(
    expected: Option<&Version>,
    metadata: &[u8],
) -> Result<(Release, Version), InstallError> {
    let release: Release = serde_json::from_slice(metadata).map_err(invalid)?;
    let version = Version::parse(
        release
            .tag_name
            .strip_prefix(TAG_PREFIX)
            .ok_or_else(|| invalid("unexpected release tag"))?,
    )
    .map_err(invalid)?;
    if expected.is_some_and(|expected| expected != &version) {
        return Err(invalid("release tag differs from requested version"));
    }
    Ok((release, version))
}

fn resolve_target(
    release: &Release,
    version: &Version,
    target: &str,
) -> Result<Option<ResolvedRelease>, InstallError> {
    let name = archive_name(target);
    let Some(asset) = release.assets.iter().find(|asset| asset.name == name) else {
        return Ok(None);
    };
    let url = artifact_url(version, target);
    if asset.browser_download_url != url {
        return Err(invalid("unexpected package URL"));
    }
    let sha256 = asset
        .digest
        .as_deref()
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .ok_or_else(|| invalid("missing package SHA-256"))?;
    ResolvedRelease::from_metadata(version.clone(), &url, sha256, asset.size).map(Some)
}

fn invalid(error: impl std::fmt::Display) -> InstallError {
    InstallError::Metadata(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const RELEASES: &str = "github.com/openai/codex/releases/download";

    #[test]
    fn exact_resolution_refuses_metadata_for_another_tag() {
        let target = "aarch64-apple-darwin";
        let name = format!("codex-package-{target}.tar.gz");
        let version = Version::new(0, 174, 0);
        let metadata = serde_json::to_vec(&serde_json::json!({
            "tag_name": format!("rust-v{version}"),
            "assets": [{
                "name": name,
                "size": 4096,
                "digest": format!("sha256:{}", "a".repeat(64)),
                "browser_download_url": format!("https://{RELEASES}/rust-v{version}/{name}"),
            }],
        }))
        .unwrap();
        assert_eq!(
            resolve(target, Some(&version), &metadata)
                .unwrap()
                .version(),
            &version
        );
        assert!(matches!(
            resolve(target, Some(&Version::new(0, 173, 0)), &metadata),
            Err(InstallError::Metadata(_))
        ));
    }

    #[test]
    fn override_then_managed_then_external_selects_versioned_paths() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let home = tempfile::tempdir().unwrap();
        let external = home.path().join(".local/bin/codex");
        std::fs::create_dir_all(external.parent().unwrap()).unwrap();
        std::fs::write(&external, "external").unwrap();

        let root = (SPEC.root_path)(&lucidos_home::path_in(home.path()));
        let release = root.join("releases/fixture");
        let tree = release.join(SPEC.layout.archive_root);
        let binary = tree.join(SPEC.layout.executable);
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        std::fs::write(&binary, "managed").unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        for name in ["codex-code-mode-host", "codex-exec-server"] {
            let helper = binary.with_file_name(name);
            std::fs::write(&helper, "helper").unwrap();
            std::fs::set_permissions(helper, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::write(tree.join("codex-package.json"), r#"{"version":"1.0.0"}"#).unwrap();
        std::fs::write(
            release.join("receipt.json"),
            serde_json::json!({
                "version": "1.0.0",
                "sha256": "a".repeat(64),
            })
            .to_string(),
        )
        .unwrap();
        symlink(tree.strip_prefix(&root).unwrap(), root.join("current")).unwrap();

        let resolve =
            |provided| crate::models::resolve_codex_binary(Some(home.path()), provided).unwrap();
        let custom = home.path().join("custom");
        assert_eq!(resolve(Some(custom.as_path())), custom.as_os_str());
        assert_eq!(resolve(None), binary.as_os_str());
        assert_eq!(
            SPEC.detect_installed(Some(home.path()))
                .unwrap()
                .version
                .as_deref(),
            Some("1.0.0")
        );
        SPEC.layout.remove(&root).unwrap();
        assert_eq!(resolve(None), external.as_os_str());
        assert_eq!(std::fs::read_to_string(external).unwrap(), "external");
    }

    #[test]
    fn selects_the_complete_package_and_requires_the_official_url_and_digest() {
        let target = "x86_64-unknown-linux-musl";
        let mut metadata = serde_json::json!({
            "tag_name": "rust-v0.174.0",
            "assets": [
                {"name": format!("codex-{target}.tar.gz"), "size": 9, "browser_download_url": ""},
                {"name": format!("codex-package-{target}.tar.gz"), "size": 4096,
                 "digest": format!("sha256:{}", "a".repeat(64)),
                 "browser_download_url": format!("https://{RELEASES}/rust-v0.174.0/codex-package-{target}.tar.gz")}
            ],
        });
        let parse =
            |value: &serde_json::Value| resolve(target, None, &serde_json::to_vec(value).unwrap());
        assert_eq!(parse(&metadata).unwrap().size_bytes(), 4096);
        let mut redirected = metadata.clone();
        redirected["assets"][1]["browser_download_url"] =
            "https://example.com/package.tar.gz".into();
        assert!(parse(&redirected).is_err());
        metadata["assets"][1]["digest"] = serde_json::Value::Null;
        assert!(parse(&metadata).is_err());
    }

    #[test]
    fn resolve_all_collects_supported_targets_and_ignores_unrelated_assets() {
        let version = Version::new(0, 174, 0);
        let darwin = "aarch64-apple-darwin";
        let linux = "x86_64-unknown-linux-musl";
        let metadata = serde_json::to_vec(&serde_json::json!({
            "tag_name": format!("rust-v{version}"),
            "assets": [
                {
                    "name": format!("codex-package-{darwin}.tar.gz"),
                    "size": 4096,
                    "digest": format!("sha256:{}", "a".repeat(64)),
                    "browser_download_url": format!("https://{RELEASES}/rust-v{version}/codex-package-{darwin}.tar.gz"),
                },
                {
                    "name": format!("codex-package-{linux}.tar.gz"),
                    "size": 8192,
                    "digest": format!("sha256:{}", "b".repeat(64)),
                    "browser_download_url": format!("https://{RELEASES}/rust-v{version}/codex-package-{linux}.tar.gz"),
                },
                {
                    "name": "codex-package-x86_64-pc-windows-msvc.zip",
                    "size": 9999,
                    "digest": format!("sha256:{}", "c".repeat(64)),
                    "browser_download_url": format!("https://{RELEASES}/rust-v{version}/codex-package-x86_64-pc-windows-msvc.zip"),
                },
            ],
        }))
        .unwrap();
        let all = resolve_all(&version, &metadata).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[darwin].sha256(), "a".repeat(64));
        assert_eq!(all[linux].sha256(), "b".repeat(64));
    }
}

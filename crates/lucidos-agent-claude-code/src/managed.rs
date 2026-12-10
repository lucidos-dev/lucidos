//! Claude Code's official native release feed.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use lucidos_engine::engine::managed_binary::{
    fetch_release_metadata, ArtifactFormat, BinaryLayout, InstallError, ResolvedRelease,
    UpstreamSpec,
};
use semver::Version;
use serde::Deserialize;

const HOST: &str = "storage.googleapis.com";
const FEED: &str = "claude-code-dist-86c565f3-f756-42ad-8dfa-d59b1c096819/claude-code-releases";
const BINARY: &str = "claude";
pub(crate) const DISABLE_UPDATES_ENV: &str = "DISABLE_UPDATES";

pub const SUPPORTED_PLATFORMS: &[&str] = &[
    "darwin-arm64",
    "darwin-x64",
    "linux-arm64",
    "linux-arm64-musl",
    "linux-x64",
    "linux-x64-musl",
];

pub static SPEC: UpstreamSpec = UpstreamSpec {
    layout: BinaryLayout {
        format: ArtifactFormat::RawBinary,
        archive_root: BINARY,
        executable: BINARY,
    },
    root_path: lucidos_home::managed_claude_code_dir_in,
    source_host: HOST,
    remove_subdirectory: None,
    fixture_subpath: None,
    platform: platform(),
    supported_platforms: SUPPORTED_PLATFORMS,
    latest: || Box::pin(latest()),
    release: |version| Box::pin(release(version)),
    release_artifacts: |version| Box::pin(release_artifacts(version)),
};

pub(crate) fn is_managed(home: Option<&Path>, binary: &Path) -> bool {
    home.is_some_and(|home| {
        binary.starts_with(lucidos_home::managed_claude_code_dir_in(
            &lucidos_home::path_in(home),
        ))
    })
}

const fn platform() -> Option<&'static str> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("darwin-arm64")
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        Some("darwin-x64")
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Some(if cfg!(target_env = "musl") {
            "linux-arm64-musl"
        } else {
            "linux-arm64"
        })
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some(if cfg!(target_env = "musl") {
            "linux-x64-musl"
        } else {
            "linux-x64"
        })
    } else {
        None
    }
}

#[derive(Deserialize)]
struct Manifest {
    version: String,
    platforms: HashMap<String, Artifact>,
}

#[derive(Deserialize)]
struct Artifact {
    binary: String,
    checksum: String,
    size: u64,
}

async fn latest() -> Result<ResolvedRelease, InstallError> {
    platform().ok_or(InstallError::UnavailablePlatform)?;
    let base = format!("https://{HOST}/{FEED}");
    let latest = fetch_release_metadata(&format!("{base}/latest"), 256).await?;
    let version =
        Version::parse(std::str::from_utf8(&latest).map_err(invalid)?.trim()).map_err(invalid)?;
    release(version).await
}

async fn release(version: Version) -> Result<ResolvedRelease, InstallError> {
    let platform = platform().ok_or(InstallError::UnavailablePlatform)?;
    let release_base = format!("https://{HOST}/{FEED}/{version}");
    let manifest =
        fetch_release_metadata(&format!("{release_base}/manifest.json"), 64 * 1024).await?;
    resolve(version, &release_base, platform, &manifest)
}

async fn release_artifacts(
    version: Version,
) -> Result<BTreeMap<String, ResolvedRelease>, InstallError> {
    let release_base = format!("https://{HOST}/{FEED}/{version}");
    let manifest =
        fetch_release_metadata(&format!("{release_base}/manifest.json"), 64 * 1024).await?;
    resolve_all(version, &release_base, &manifest)
}

fn resolve(
    version: Version,
    release_base: &str,
    platform: &str,
    manifest: &[u8],
) -> Result<ResolvedRelease, InstallError> {
    let manifest = parse_manifest(&version, manifest)?;
    let artifact = manifest
        .platforms
        .get(platform)
        .ok_or(InstallError::UnavailablePlatform)?;
    resolve_artifact(&version, release_base, platform, artifact)
}

fn resolve_all(
    version: Version,
    release_base: &str,
    manifest: &[u8],
) -> Result<BTreeMap<String, ResolvedRelease>, InstallError> {
    let manifest = parse_manifest(&version, manifest)?;
    let mut resolved = BTreeMap::new();
    for &target in SUPPORTED_PLATFORMS {
        if let Some(artifact) = manifest.platforms.get(target) {
            resolved.insert(
                target.to_owned(),
                resolve_artifact(&version, release_base, target, artifact)?,
            );
        }
    }
    if resolved.is_empty() {
        return Err(InstallError::UnavailablePlatform);
    }
    Ok(resolved)
}

fn parse_manifest(version: &Version, manifest: &[u8]) -> Result<Manifest, InstallError> {
    let manifest: Manifest = serde_json::from_slice(manifest).map_err(invalid)?;
    if manifest.version != version.to_string() {
        return Err(invalid("manifest version differs from requested version"));
    }
    Ok(manifest)
}

fn resolve_artifact(
    version: &Version,
    release_base: &str,
    platform: &str,
    artifact: &Artifact,
) -> Result<ResolvedRelease, InstallError> {
    if artifact.binary != BINARY {
        return Err(invalid("unexpected native binary name"));
    }
    ResolvedRelease::new(
        version.clone(),
        &format!("{release_base}/{platform}/{BINARY}"),
        &artifact.checksum,
        artifact.size,
    )
}

fn invalid(error: impl std::fmt::Display) -> InstallError {
    InstallError::InvalidInstall(format!("Claude Code release metadata: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn override_then_managed_then_external_selects_versioned_paths() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let home = tempfile::tempdir().unwrap();
        let external = home.path().join(".local/bin/claude");
        std::fs::create_dir_all(external.parent().unwrap()).unwrap();
        std::fs::write(&external, "external").unwrap();

        let root = (SPEC.root_path)(&lucidos_home::path_in(home.path()));
        let release = root.join("releases/fixture");
        let tree = release.join(SPEC.layout.archive_root);
        let binary = tree.join(SPEC.layout.executable);
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        std::fs::write(&binary, "managed").unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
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
            |provided| crate::models::resolve_claude_binary(Some(home.path()), provided).unwrap();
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
    fn the_manifest_must_describe_the_requested_build_and_include_its_digest() {
        let base = "https://example.com/1.2.3";
        let mut manifest = serde_json::json!({
            "version": "1.2.3",
            "platforms": {"linux-arm64-musl": {"binary": "claude", "size": 4096, "checksum": "a".repeat(64)}}
        });
        let parse = |value: &serde_json::Value, major| {
            resolve(
                Version::new(major, 2, 3),
                base,
                "linux-arm64-musl",
                &serde_json::to_vec(value).unwrap(),
            )
        };
        assert_eq!(parse(&manifest, 1).unwrap().size_bytes(), 4096);
        assert!(parse(&manifest, 2).is_err());
        manifest["platforms"]["linux-arm64-musl"]["checksum"] = "".into();
        assert!(parse(&manifest, 1).is_err());
    }

    #[test]
    fn resolve_all_collects_supported_targets_and_ignores_unsupported_ones() {
        let base = "https://example.com/1.2.3";
        let manifest = serde_json::json!({
            "version": "1.2.3",
            "platforms": {
                "darwin-arm64": {"binary": "claude", "size": 4096, "checksum": "a".repeat(64)},
                "linux-x64": {"binary": "claude", "size": 8192, "checksum": "b".repeat(64)},
                "win32-x64": {"binary": "claude.exe", "size": 9999, "checksum": "c".repeat(64)}
            }
        });
        let all = resolve_all(
            Version::new(1, 2, 3),
            base,
            &serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all["darwin-arm64"].sha256(), "a".repeat(64));
        assert_eq!(all["linux-x64"].sha256(), "b".repeat(64));
        assert!(!all.contains_key("win32-x64"));
    }
}

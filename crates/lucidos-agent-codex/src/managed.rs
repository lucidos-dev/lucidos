//! OpenAI's standalone Codex release packages.

use lucidos_engine::engine::managed_binary::{
    fetch_release_metadata, ArtifactFormat, BinaryLayout, InstallError, ResolvedRelease,
    UpstreamSpec,
};
use semver::Version;
use serde::Deserialize;

const HOST: &str = "api.github.com";
const RELEASES: &str = "github.com/openai/codex/releases/download";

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
    source_host: HOST,
    supported: target().is_some(),
    latest: || Box::pin(latest()),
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

async fn latest() -> Result<ResolvedRelease, InstallError> {
    let target = target().ok_or(InstallError::UnavailablePlatform)?;
    let metadata = fetch_release_metadata(
        &format!("https://{HOST}/repos/openai/codex/releases/latest"),
        2 * 1024 * 1024,
    )
    .await?;
    resolve(target, &metadata)
}

fn resolve(target: &str, metadata: &[u8]) -> Result<ResolvedRelease, InstallError> {
    let release: Release = serde_json::from_slice(metadata).map_err(invalid)?;
    let version = Version::parse(
        release
            .tag_name
            .strip_prefix("rust-v")
            .ok_or_else(|| invalid("unexpected release tag"))?,
    )
    .map_err(invalid)?;
    let name = format!("codex-package-{target}.tar.gz");
    let asset = release
        .assets
        .iter()
        .find(|asset| asset.name == name)
        .ok_or(InstallError::UnavailablePlatform)?;
    let url = format!("https://{RELEASES}/{}/{name}", release.tag_name);
    if asset.browser_download_url != url {
        return Err(invalid("unexpected package URL"));
    }
    let sha256 = asset
        .digest
        .as_deref()
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .ok_or_else(|| invalid("missing package SHA-256"))?;
    ResolvedRelease::new(version, &url, sha256, asset.size)
}

fn invalid(error: impl std::fmt::Display) -> InstallError {
    InstallError::InvalidInstall(format!("Codex release metadata: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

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
            |value: &serde_json::Value| resolve(target, &serde_json::to_vec(value).unwrap());
        assert_eq!(parse(&metadata).unwrap().size_bytes(), 4096);
        let mut redirected = metadata.clone();
        redirected["assets"][1]["browser_download_url"] =
            "https://example.com/package.tar.gz".into();
        assert!(parse(&redirected).is_err());
        metadata["assets"][1]["digest"] = serde_json::Value::Null;
        assert!(parse(&metadata).is_err());
    }
}

//! The pi pin. Only scripts/bump-pi.sh writes release values here.

#[derive(Clone, Copy, Debug)]
pub struct ArchivePin {
    pub target_os: &'static str,
    pub target_arch: &'static str,
    pub file_name: &'static str,
    pub sha256: &'static str,
    pub size_bytes: u64,
}

pub const BINARY_NAME: &str = "pi";
pub const VERSION: &str = "1.7.0";
pub const URL_TEMPLATE: &str =
    "https://github.com/earendil-works/pi/releases/download/v{version}/{archive}";

pub const ARCHIVES: &[ArchivePin] = &[
    ArchivePin {
        target_os: "macos",
        target_arch: "aarch64",
        file_name: "pi-darwin-arm64.tar.gz",
        sha256: "ff95a9ae160a55bb0417b35031a86c3fa52b39216999fba540b53568f2efc6eb",
        size_bytes: 48159938,
    },
    ArchivePin {
        target_os: "macos",
        target_arch: "x86_64",
        file_name: "pi-darwin-x64.tar.gz",
        sha256: "427d03ed20d14ddeddbe610f56cc7a493f5880f5800e0ecae174284a0a9c4691",
        size_bytes: 50667023,
    },
    ArchivePin {
        target_os: "linux",
        target_arch: "x86_64",
        file_name: "pi-linux-x64.tar.gz",
        sha256: "42f7ed67e83f727fe51dd2746d50dc45c7d1784159a9518296a282402ac68f4a",
        size_bytes: 59006255,
    },
    ArchivePin {
        target_os: "linux",
        target_arch: "aarch64",
        file_name: "pi-linux-arm64.tar.gz",
        sha256: "cd209cfc90fb94fb4b00ccd785a8d64a4a154f924e52f88febeb6cf36d5c9a24",
        size_bytes: 58873239,
    },
];

pub fn for_platform(os: &str, arch: &str) -> Option<&'static ArchivePin> {
    ARCHIVES
        .iter()
        .find(|pin| pin.target_os == os && pin.target_arch == arch)
}

pub fn for_target() -> Option<&'static ArchivePin> {
    for_platform(std::env::consts::OS, std::env::consts::ARCH)
}

/// The release directory, including the tag. Pass this to `install` in production.
pub fn download_base_url() -> String {
    URL_TEMPLATE
        .replace("{version}", VERSION)
        .replace("/{archive}", "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_shape() {
        assert_eq!(
            semver::Version::parse(VERSION).unwrap().to_string(),
            VERSION
        );
        assert_eq!(ARCHIVES.len(), 4);
        let mut targets = std::collections::HashSet::new();
        let mut files = std::collections::HashSet::new();
        for pin in ARCHIVES {
            assert!(targets.insert((pin.target_os, pin.target_arch)));
            assert!(files.insert(pin.file_name));
            assert_eq!(pin.sha256.len(), 64);
            assert!(pin
                .sha256
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
            assert!(pin.size_bytes > 0);
            assert!(pin.file_name.ends_with(".tar.gz"));
            assert_eq!(std::path::Path::new(pin.file_name).components().count(), 1);
        }
        for os in ["macos", "linux"] {
            for arch in ["aarch64", "x86_64"] {
                assert!(for_platform(os, arch).is_some());
            }
        }
        assert!(for_platform("windows", "x86_64").is_none());
        assert!(for_platform("linux", "riscv64").is_none());
        assert_eq!(URL_TEMPLATE.matches("{version}").count(), 1);
        assert_eq!(URL_TEMPLATE.matches("{archive}").count(), 1);
        let base = reqwest::Url::parse(&download_base_url()).unwrap();
        assert_eq!(base.scheme(), "https");
        assert!(base.host_str().is_some());
        let _ = for_target();
    }
}

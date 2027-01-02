//! Every Rust source file of the gateway, for architecture scans.
//!
//! The roots are the gateway crate and each `lucidos-gateway-*` path
//! dependency its manifest names, so a crate split off the gateway stays
//! scanned. The build script reads the same manifest for the build ID.

use std::path::{Path, PathBuf};

pub struct SourceFile {
    pub crate_name: String,
    /// The path below the crate's `src`, such as `slowness/mod.rs`.
    pub relative: String,
    pub text: String,
}

impl SourceFile {
    pub fn file_name(&self) -> &str {
        self.relative.rsplit('/').next().unwrap_or(&self.relative)
    }

    /// A whole file of tests, such as `foo_tests.rs` or a `tests.rs` module.
    pub fn is_test_file(&self) -> bool {
        let name = self.file_name();
        name == "tests.rs" || name.ends_with("_tests.rs")
    }

    /// The text before the first `#[cfg(test)]` item. It keeps any
    /// `test-support` item, so a scan never stops short of shipped code that
    /// follows one.
    pub fn shipped(&self) -> &str {
        let cut = self.text.find("#[cfg(test)]").unwrap_or(self.text.len());
        &self.text[..cut]
    }
}

fn crates_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("a gateway crate sits in crates/")
        .to_path_buf()
}

/// The gateway crate first, then its `lucidos-gateway-*` path dependencies.
pub fn crate_names() -> Vec<String> {
    let manifest_path = crates_dir().join("lucidos-gateway/Cargo.toml");
    let manifest: toml::Table = std::fs::read_to_string(&manifest_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", manifest_path.display()))
        .parse()
        .expect("the gateway manifest is TOML");
    let mut names = vec!["lucidos-gateway".to_string()];
    let deps = manifest["dependencies"]
        .as_table()
        .expect("the gateway manifest has dependencies");
    names.extend(
        deps.iter()
            .filter(|(name, spec)| {
                name.starts_with("lucidos-gateway-") && spec.get("path").is_some()
            })
            .map(|(name, _)| name.clone()),
    );
    names
}

/// Reads every `.rs` file under each root, and panics if a root yields none.
pub fn every_source() -> Vec<SourceFile> {
    let mut out = Vec::new();
    for crate_name in crate_names() {
        let src = crates_dir().join(&crate_name).join("src");
        let before = out.len();
        let mut dirs = vec![src.clone()];
        while let Some(dir) = dirs.pop() {
            let entries =
                std::fs::read_dir(&dir).unwrap_or_else(|e| panic!("read {}: {e}", dir.display()));
            for entry in entries {
                let path = entry.expect("a readable directory entry").path();
                if path.is_dir() {
                    dirs.push(path);
                    continue;
                }
                if path.extension().is_none_or(|ext| ext != "rs") {
                    continue;
                }
                let relative = path
                    .strip_prefix(&src)
                    .expect("under src")
                    .to_string_lossy()
                    .into_owned();
                let text = std::fs::read_to_string(&path)
                    .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
                out.push(SourceFile {
                    crate_name: crate_name.clone(),
                    relative,
                    text,
                });
            }
        }
        assert!(
            out.len() > before,
            "the scan read no source under {}",
            src.display()
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_roots_cover_the_gateway_and_this_crate() {
        let names = crate_names();
        assert_eq!(names[0], "lucidos-gateway");
        assert!(
            names.iter().any(|n| n == env!("CARGO_PKG_NAME")),
            "{names:?}"
        );
        let files = every_source();
        for name in &names {
            assert!(files.iter().any(|f| &f.crate_name == name), "{name} unread");
        }
    }

    #[test]
    fn shipped_text_stops_at_the_test_module_and_keeps_test_support() {
        let file = SourceFile {
            crate_name: "x".into(),
            relative: "a/b.rs".into(),
            text: "#[cfg(any(test, feature = \"test-support\"))]\nfn t() {}\npub fn a() {}\n#[cfg(test)]\nmod tests {}\n".into(),
        };
        assert_eq!(
            file.shipped(),
            "#[cfg(any(test, feature = \"test-support\"))]\nfn t() {}\npub fn a() {}\n"
        );
        assert_eq!(file.file_name(), "b.rs");
        assert!(!file.is_test_file());
    }
}

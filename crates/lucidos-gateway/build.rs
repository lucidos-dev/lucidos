use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;

fn manifest_dir() -> PathBuf {
    PathBuf::from(
        std::env::var("CARGO_MANIFEST_DIR")
            .expect("CARGO_MANIFEST_DIR is set by cargo when it runs a build script"),
    )
}

const EMBEDDED_SOURCES: &[&str] = &["crates/lucidos-app/index.html"];

/// The gateway crate and every `lucidos-gateway-*` path dependency its
/// manifest names, each relative to the project root. An edit in any of them
/// must change the build ID.
fn gateway_crate_dirs(manifest_dir: &Path, project_root: &Path) -> Vec<PathBuf> {
    let manifest_path = manifest_dir.join("Cargo.toml");
    let manifest: toml::Table = std::fs::read_to_string(&manifest_path)
        .expect("the gateway manifest is readable")
        .parse()
        .expect("the gateway manifest is TOML");
    let deps = manifest["dependencies"]
        .as_table()
        .expect("the gateway manifest has dependencies");
    let mut dirs = vec![manifest_dir.to_path_buf()];
    for (name, spec) in deps {
        if !name.starts_with("lucidos-gateway-") {
            continue;
        }
        if let Some(path) = spec.get("path").and_then(|p| p.as_str()) {
            dirs.push(
                manifest_dir
                    .join(path)
                    .canonicalize()
                    .expect("a gateway path dependency exists"),
            );
        }
    }
    let root = project_root
        .canonicalize()
        .expect("the project root exists");
    dirs.into_iter()
        .map(|dir| {
            let dir = dir
                .canonicalize()
                .expect("a gateway crate directory exists");
            dir.strip_prefix(&root)
                .expect("a gateway crate sits under the project root")
                .to_path_buf()
        })
        .collect()
}

fn main() {
    let manifest_dir = manifest_dir();
    let manifest_dir = manifest_dir.as_path();
    let project_root = manifest_dir.parent().unwrap().parent().unwrap();
    let crate_dirs = gateway_crate_dirs(manifest_dir, project_root);

    for dir in &crate_dirs {
        println!("cargo:rerun-if-changed=../../{}/src", dir.display());
        println!("cargo:rerun-if-changed=../../{}/Cargo.toml", dir.display());
    }
    println!("cargo:rerun-if-changed=../../Cargo.lock");
    for path in head_trigger_paths(project_root) {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    for rel in EMBEDDED_SOURCES {
        println!("cargo:rerun-if-changed=../../{rel}");
    }

    let build_id = compute_build_id(project_root, &crate_dirs);
    println!("cargo:rustc-env=GATEWAY_BUILD_ID={build_id}");
}

fn compute_build_id(project_root: &Path, crate_dirs: &[PathBuf]) -> String {
    match git_short_head(project_root) {
        Some(sha) => match gateway_diff(project_root, crate_dirs) {
            Some(diff) if !diff.trim_ascii().is_empty() => {
                format!("{sha}-{:016x}", hash_bytes(&diff))
            }
            _ => sha,
        },
        None => format!("src-{:016x}", hash_build_inputs(project_root, crate_dirs)),
    }
}

fn git_short_head(project_root: &Path) -> Option<String> {
    let out = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .current_dir(project_root)
        .output()
        .ok()?;
    if out.status.success() {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (!s.is_empty()).then_some(s)
    } else {
        None
    }
}

fn head_trigger_paths(project_root: &Path) -> Vec<PathBuf> {
    let git = |args: &[&str]| -> Option<String> {
        let out = Command::new("git")
            .args(args)
            .current_dir(project_root)
            .output()
            .ok()?;
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (out.status.success() && !s.is_empty()).then_some(s)
    };
    let git_path =
        |name: &str| git(&["rev-parse", "--git-path", name]).map(|p| Path::new("../..").join(p));

    let mut paths: Vec<PathBuf> = git_path("HEAD").into_iter().collect();
    if let Some(branch_ref) = git(&["symbolic-ref", "-q", "HEAD"]) {
        paths.extend(git_path(&branch_ref));
    }
    paths.extend(git_path("packed-refs").filter(|p| p.exists()));
    paths
}

/// The tracked changes against HEAD, then each untracked file's path and
/// content. A new module that is not yet staged still changes the ID.
fn gateway_diff(project_root: &Path, crate_dirs: &[PathBuf]) -> Option<Vec<u8>> {
    let git = |args: &[&str]| -> Option<Vec<u8>> {
        let out = Command::new("git")
            .arg("--no-optional-locks")
            .args(args)
            .arg("--")
            .arg("Cargo.lock")
            .args(crate_dirs)
            .args(EMBEDDED_SOURCES)
            .current_dir(project_root)
            .output()
            .ok()?;
        out.status.success().then_some(out.stdout)
    };
    let mut diff = git(&["diff", "HEAD"])?;
    // `-z` prints each path raw, where the default would quote a non-ASCII name.
    let untracked = git(&["ls-files", "-z", "--others", "--exclude-standard"])?;
    for rel in untracked.split(|&b| b == 0).filter(|rel| !rel.is_empty()) {
        diff.extend_from_slice(rel);
        diff.push(b'\n');
        if let Ok(bytes) = std::fs::read(project_root.join(path_from_git(rel))) {
            diff.extend_from_slice(&bytes);
        }
    }
    Some(diff)
}

#[cfg(unix)]
fn path_from_git(raw: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    PathBuf::from(std::ffi::OsStr::from_bytes(raw))
}

#[cfg(not(unix))]
fn path_from_git(raw: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(raw).into_owned())
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

fn hash_build_inputs(project_root: &Path, crate_dirs: &[PathBuf]) -> u64 {
    let mut entries: Vec<_> = crate_dirs
        .iter()
        .flat_map(|dir| walk(&project_root.join(dir).join("src")))
        .collect();
    entries.extend(
        crate_dirs
            .iter()
            .map(|dir| project_root.join(dir).join("Cargo.toml")),
    );
    entries.sort();
    entries.push(project_root.join("Cargo.lock"));
    entries.extend(EMBEDDED_SOURCES.iter().map(|rel| project_root.join(rel)));
    let mut h = DefaultHasher::new();
    for path in entries {
        if let Ok(bytes) = std::fs::read(&path) {
            path.as_os_str().hash(&mut h);
            bytes.hash(&mut h);
        }
    }
    h.finish()
}

fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for entry in rd.flatten() {
            let path = entry.path();
            if path.is_dir() {
                out.extend(walk(&path));
            } else {
                out.push(path);
            }
        }
    }
    out
}

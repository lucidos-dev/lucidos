use std::path::{Path, PathBuf};
use std::sync::OnceLock;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

const REPO_MARKER: &str = "scripts/web-dev.sh";

pub use lucidos_home::WORKTREES_SUBPATH;

pub(crate) const ENGINE_EXE_NAME: &str = "lucidos-engine";

/// Linux can append ` (deleted)` after an atomic publish. Use the published path.
pub fn published_engine_exe() -> Option<PathBuf> {
    Some(published_engine_path(
        std::env::current_exe().ok()?,
        cfg!(target_os = "linux"),
    ))
}

fn published_engine_path(exe: PathBuf, linux: bool) -> PathBuf {
    if linux && exe.file_name() == Some(std::ffi::OsStr::new("lucidos-engine (deleted)")) {
        return exe.with_file_name(ENGINE_EXE_NAME);
    }
    exe
}

/// A source build and a standalone Switch must target the same published layout.
pub fn published_launch_dir(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    (dir.parent()?.parent()?.file_name()? == lucidos_home::source_builds::LAUNCH_DIR)
        .then(|| dir.to_path_buf())
}

#[cfg(test)]
#[test]
fn published_path_recovers_only_linux_deleted_engine_name() {
    let path = PathBuf::from("/checkout/.launch/release/plain/lucidos-engine (deleted)");
    assert_eq!(
        published_engine_path(path.clone(), true),
        path.with_file_name(ENGINE_EXE_NAME)
    );
    assert_eq!(published_engine_path(path.clone(), false), path);
    let other = path.with_file_name("other (deleted)");
    assert_eq!(published_engine_path(other.clone(), true), other);
}

/// Where a thread's pi sessions and scratch files live, inside the workspace.
pub const PI_SESSIONS_SUBPATH: &str = ".lucidos/pi-sessions";

/// Where a thread's Copilot sessions and scratch files live, inside the workspace.
pub const COPILOT_SESSIONS_SUBPATH: &str = ".lucidos/copilot-sessions";

/// Where the *history copy* lives. No agent process can write there.
pub const HISTORY_SUBPATH: &str = ".lucidos/history";

/// INVARIANT: Does `path` lie inside a coding-agent worktree — one of the
/// `<workspace>/.lucidos/worktrees/<thread>/` copies the engine creates per
/// coding-agent thread?
///
/// A worktree is a throwaway checkout pinned to one commit, so anything
/// long-lived resolving into one is frozen at that commit. Used to explain a
/// stranded frontend Apply: when the served `dist/` sits in a worktree, the
/// build-watch is republishing a DIFFERENT directory and the served client can
/// never advance (the 2026-07-26 incident — see
/// `docs/plans/2026-07-26-worktree-pinned-stack-guard.md`).
///
/// Mirrors the gateway's `stack::path_is_in_cc_worktree` and the bash
/// `path_is_in_cc_worktree` in `scripts/lib/workspace.sh` — keep the three in
/// step. A pure path test on purpose: it must stay correct for an orphaned
/// worktree whose directory is already gone. Matches the ADJACENT `.lucidos` +
/// `worktrees` component pair, so `~/worktrees/lucidos` and
/// `.lucidos/served-frontend` are not caught.
pub fn path_is_in_cc_worktree(path: &Path) -> bool {
    let marker: Vec<_> = Path::new(WORKTREES_SUBPATH).components().collect();
    let comps: Vec<_> = path.components().collect();
    comps.windows(marker.len()).any(|w| w == marker.as_slice())
}

pub fn user_cache_root_from(xdg_cache_home: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
    let base = match xdg_cache_home.filter(|d| !d.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => Path::new(home.filter(|h| !h.is_empty())?).join(".cache"),
    };
    Some(base.join("lucidos"))
}

pub fn user_cache_root() -> Option<PathBuf> {
    let root = user_cache_root_from(
        std::env::var("XDG_CACHE_HOME").ok().as_deref(),
        std::env::var("HOME").ok().as_deref(),
    )?;
    match lucidos_home::ensure_storage_root(&root) {
        Ok(()) => Some(root),
        Err(e) => {
            crate::log_legacy!("[Paths] No shared user cache: {e}");
            None
        }
    }
}

pub fn gateway_data_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<_> = lucidos_installs::scan_this_machine(None)
        .installs
        .into_iter()
        .filter_map(|install| install.data_dir)
        .collect();
    if let Some(dir) = lucidos_home::gateway_data_dir().filter(|dir| !dirs.contains(dir)) {
        dirs.push(dir);
    }
    match lucidos_installs::records::read() {
        Ok(records) => {
            for record in records {
                if can_guard(&record.data_dir) {
                    lucidos_agent_sandbox::push_unique(&mut dirs, record.data_dir);
                }
            }
        }
        Err(e) => crate::log_legacy!("[Paths] Cannot read the install records: {e}"),
    }
    dirs
}

/// The folders on this machine that hold installed Lucidos programs.
pub fn installed_program_dirs() -> std::io::Result<Vec<PathBuf>> {
    let records = lucidos_installs::records::read()?;
    let prefixes = lucidos_installs::ScanRoots::for_machine()
        .map(|roots| roots.installer_prefixes)
        .unwrap_or_default();
    let exe = std::env::current_exe()
        .ok()
        .map(|exe| exe.canonicalize().unwrap_or(exe));
    let mut dirs = program_dirs_from(&records, &prefixes, exe.as_deref());
    dirs.retain(|dir| can_guard(dir));
    Ok(dirs)
}

pub(crate) fn program_dirs_from(
    records: &[lucidos_installs::records::InstallRecord],
    prefixes: &[PathBuf],
    exe: Option<&Path>,
) -> Vec<PathBuf> {
    use lucidos_installs::records::{program_dir, runtime_dir};
    let mut dirs = Vec::new();
    let prefixes = records.iter().map(|record| &record.prefix).chain(prefixes);
    for dir in prefixes
        .map(|prefix| runtime_dir(prefix))
        .chain(exe.and_then(program_dir))
    {
        lucidos_agent_sandbox::push_unique(&mut dirs, dir);
    }
    dirs
}

/// INVARIANT: Landlock refuses a new entry in every folder above a guarded path.
/// So a folder that is gone, or one inside a temp root, is never guarded.
pub(crate) fn can_guard(dir: &Path) -> bool {
    dir.is_dir()
        && !lucidos_agent_sandbox::temp_dirs::roots()
            .iter()
            .any(|root| dir.starts_with(root))
}

/// A workspace as a gateway on this machine registered it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisteredWorkspace {
    pub id: String,
    pub name: String,
    pub dir: PathBuf,
}

#[cfg(any(test, feature = "test-support"))]
static REGISTERED_FOR_TEST: std::sync::Mutex<Vec<RegisteredWorkspace>> =
    std::sync::Mutex::new(Vec::new());

#[cfg(any(test, feature = "test-support"))]
impl RegisteredWorkspace {
    /// A workspace with a name of its own that [`registered_workspaces`] lists
    /// from now on in this process. Its folder does not exist.
    pub fn registered_for_test() -> Self {
        let mut registered = REGISTERED_FOR_TEST.lock().unwrap();
        let id = format!("guard-test-{}", registered.len());
        let workspace = Self {
            name: format!("Guard test {}", registered.len()),
            dir: Path::new("/lucidos-test-workspaces").join(&id),
            id,
        };
        registered.push(workspace.clone());
        workspace
    }
}

pub fn registered_workspaces(data_dirs: &[PathBuf]) -> Vec<RegisteredWorkspace> {
    let workspace = |data: &Path, entry: serde_json::Value| {
        let id = entry["id"].as_str()?;
        Some(RegisteredWorkspace {
            id: id.to_owned(),
            name: entry["name"].as_str().unwrap_or(id).to_owned(),
            dir: data.join(entry["dir"].as_str()?),
        })
    };
    let listed = data_dirs.iter().flat_map(|data| {
        let entries = registry_entries(&registry_path(data));
        entries
            .into_iter()
            .filter_map(|entry| workspace(data, entry))
    });
    #[cfg(any(test, feature = "test-support"))]
    let listed = listed.chain(REGISTERED_FOR_TEST.lock().unwrap().clone());
    listed.collect()
}

fn registry_path(data: &Path) -> PathBuf {
    data.join("config").join("workspaces.json")
}

/// Empty when the registry is missing or cannot be read.
fn registry_entries(registry: &Path) -> Vec<serde_json::Value> {
    std::fs::read(registry)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|mut registry| match registry["workspaces"].take() {
            serde_json::Value::Array(entries) => Some(entries),
            _ => None,
        })
        .unwrap_or_default()
}

pub fn registered_workspace_dirs(data_dirs: &[PathBuf]) -> Vec<PathBuf> {
    workspace_roots(data_dirs, None).0
}

pub(crate) fn workspace_roots(
    data_dirs: &[PathBuf],
    active: Option<&Path>,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut roots = active
        .map(Path::to_path_buf)
        .into_iter()
        .collect::<Vec<_>>();
    let mut legacy = Vec::new();
    let active = active.and_then(|path| path.canonicalize().ok());
    for data in data_dirs {
        let config = data.join("config");
        let path = registry_path(data);
        for entry in &registry_entries(&path) {
            let Some(dir) = entry["dir"].as_str() else {
                continue;
            };
            let root = data.join(dir);
            if active.as_deref().is_some_and(|active| {
                verified_legacy_root(data, &config, &path, entry, dir, &root, active)
            }) {
                lucidos_agent_sandbox::push_unique(&mut legacy, root.clone());
            }
            roots.push(root);
        }
    }
    (roots, legacy)
}

fn verified_legacy_root(
    data: &Path,
    config: &Path,
    registry: &Path,
    entry: &serde_json::Value,
    dir: &str,
    root: &Path,
    active: &Path,
) -> bool {
    use std::os::unix::fs::MetadataExt;

    // INVARIANT: A private parent stays hidden. A relative managed registration
    // plus physical directory identity is proof for the active workspace only.
    let Some(id) = entry["id"].as_str().filter(|id| {
        lucidos_gateway_constants::is_valid_workspace_id(id) && entry["provisioning"].is_null()
    }) else {
        return false;
    };
    let workspaces = Path::new(lucidos_home::WORKSPACES_DIR_NAME);
    if Path::new(dir) != workspaces.join(id) || !active.ends_with(workspaces.join(id)) {
        return false;
    }
    let Ok(data_real) = data.canonicalize() else {
        return false;
    };
    if data_real.join(dir) != active || root.canonicalize().as_deref().ok() != Some(active) {
        return false;
    }
    let owner = unsafe { libc::geteuid() };
    let owned = |path: &Path, dir| {
        std::fs::symlink_metadata(path).is_ok_and(|m| {
            m.uid() == owner && m.mode() & 0o022 == 0 && if dir { m.is_dir() } else { m.is_file() }
        })
    };
    owned(data, true)
        && owned(config, true)
        && owned(registry, false)
        && owned(&data.join(workspaces), true)
        && owned(root, true)
        && owned(&root.join(lucidos_home::HOME_DIR_NAME), true)
}

/// The owner's checkout, which threads branch from and Apply updates.
///
/// INVARIANT: Agents can write it, so nothing here runs or serves a file from
/// it. Use [`build_tree`] for that.
pub fn repo_root() -> Result<PathBuf, BoxError> {
    static CACHED: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    CACHED
        .get_or_init(|| {
            let tree = build_tree().map_err(|e| e.to_string())?;
            lucidos_home::source_builds::checkout_behind(tree).map_err(|e| e.to_string())
        })
        .clone()
        .map_err(|e| e.into())
}

/// The source this engine was built from: the *build tree* of a source store,
/// or the checkout itself for a build in place.
pub fn build_tree() -> Result<PathBuf, BoxError> {
    static CACHED: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    CACHED
        .get_or_init(compute_build_tree)
        .clone()
        .map_err(|e| e.into())
}

/// The source the frontend is built from. It follows every trusted commit, also
/// one that starts no engine build. A store before its first frontend build has
/// only the build tree.
pub fn frontend_tree() -> Result<PathBuf, BoxError> {
    let tree = build_tree()?;
    let frontend = lucidos_home::source_builds::store_holding(&tree)
        .map(|store| store.join(lucidos_home::source_builds::FRONTEND_TREE_DIR));
    Ok(frontend
        .filter(|frontend| frontend.join(REPO_MARKER).exists())
        .unwrap_or(tree))
}

fn compute_build_tree() -> Result<PathBuf, String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("Cannot resolve current executable path: {e}"))?;

    repo_root_above(&exe).ok_or_else(|| {
        format!(
            "No Lucidos repo root above current executable ({}); \
             expected an ancestor containing {REPO_MARKER}",
            exe.display()
        )
    })
}

pub(crate) fn repo_root_above(exe: &Path) -> Option<PathBuf> {
    exe.ancestors()
        .take_while(|a| a.extension().is_none_or(|ext| ext != "app"))
        .find(|a| a.join(REPO_MARKER).exists())
        .map(Path::to_path_buf)
}

/// INVARIANT: Was this engine launched from a Lucidos **source checkout**?
///
/// The one predicate for "can anything here edit the Lucidos platform's own
/// code". A dev engine is built from source and resolves [`repo_root`]; a
/// packaged `.app` / headless install ships only the binary, so `repo_root`
/// errs and there is no platform source to edit.
///
/// Three surfaces key off this exact signal and must never disagree:
///
///  - startup skips registering the reserved `Lucidos` repository
///    (`engine_impl::construction`) — without the gate it would register the
///    *workspace* dir, because [`crate::engine::git_ops::main_worktree`] falls
///    back to the cwd;
///  - `/api/v1/health`'s `packaged` flag (`api::history::is_packaged`
///    delegates here), which is how the compose destination picker decides to
///    hide the "Lucidos source" target;
///  - the chat system prompt and `run_coding_agent`, which must tell the model
///    the truth and refuse a Lucidos-source spawn when there is no source.
///
/// NOT the same as [`crate::runtime::is_packaged`] (`LUCIDOS_PACKAGED=1`),
/// which describes the *staging layout* of bundled resources, not the presence
/// of a checkout.
pub fn has_lucidos_source() -> bool {
    repo_root().is_ok()
}

/// INVARIANT: Root for startup and recovery: the runtime checkout when present, otherwise
/// this workspace. A build machine's compile-time source path is never authority.
pub fn repo_or_workspace_root() -> PathBuf {
    repo_root().unwrap_or_else(|_| {
        workspace_root_fallback(std::env::var_os("LUCIDOS_WORKSPACE").map(PathBuf::from))
    })
}

fn workspace_root_fallback(workspace: Option<PathBuf>) -> PathBuf {
    workspace.unwrap_or_else(|| PathBuf::from("."))
}

/// A script of the running version, which this engine may start.
pub fn script(name: &str) -> Result<PathBuf, BoxError> {
    let path = build_tree()?.join("scripts").join(name);
    if !path.exists() {
        return Err(format!("Script not found: {}", path.display()).into());
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_bundle_inside_a_checkout_does_not_expose_platform_source() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("scripts")).unwrap();
        std::fs::write(root.path().join(REPO_MARKER), "").unwrap();
        let engine = root
            .path()
            .join("target/release/bundle/macos/Demo.app/Contents/Resources/lucidos-engine");
        assert_eq!(repo_root_above(&engine), None);
    }

    #[test]
    fn packaged_recovery_falls_back_to_its_workspace_without_build_machine_paths() {
        let workspace = PathBuf::from("/owned/workspace");
        assert_eq!(workspace_root_fallback(Some(workspace.clone())), workspace);
        assert_eq!(workspace_root_fallback(None), PathBuf::from("."));
    }

    #[test]
    fn registered_workspaces_reads_every_registry_and_resolves_their_folders() {
        let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        for (data, entries) in [
            (
                &one,
                r#"[{"id": "notes", "name": "My notes", "dir": "workspaces/notes"},
                    {"id": "broken"}]"#,
            ),
            (&two, r#"[{"id": "work", "dir": "/elsewhere/work"}]"#),
        ] {
            let path = registry_path(data.path());
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, format!(r#"{{"workspaces": {entries}}}"#)).unwrap();
        }
        let missing = one.path().join("no-gateway-here");
        let dirs = [one.path().into(), missing, two.path().into()];
        let found: Vec<_> = registered_workspaces(&dirs)
            .into_iter()
            .filter(|workspace| !workspace.id.starts_with("guard-test-"))
            .collect();
        let expected = [
            ("notes", "My notes", one.path().join("workspaces/notes")),
            ("work", "work", "/elsewhere/work".into()),
        ]
        .map(|(id, name, dir)| RegisteredWorkspace {
            id: id.into(),
            name: name.into(),
            dir,
        });
        assert_eq!(found, expected);
    }

    #[test]
    fn repo_root_above_is_independent_of_binary_depth() {
        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path().to_path_buf();
        std::fs::create_dir_all(dir.join("scripts")).unwrap();
        std::fs::write(dir.join(REPO_MARKER), "#!/bin/bash\n").unwrap();

        for rel in [
            "target/debug/lucidos-engine",
            ".launch/debug/plain/lucidos-engine",
            ".launch/release/e2e-test-hooks/lucidos-engine",
            "target/debug/deps/lucidos_engine-abc123",
        ] {
            assert_eq!(
                repo_root_above(&dir.join(rel)).as_deref(),
                Some(dir.as_path()),
                "repo root must resolve from {rel}"
            );
        }
        assert_eq!(
            repo_root_above(Path::new("/tmp/elsewhere/lucidos-engine")),
            None
        );
    }

    #[test]
    fn script_returns_existing_path() {
        let path = script("web-dev.sh").expect("web-dev.sh must exist in dev tree");
        assert!(path.ends_with("scripts/web-dev.sh"));
        assert!(path.exists());
    }

    #[test]
    fn script_errors_when_missing() {
        let err = script("definitely-not-a-real-script.sh").expect_err("missing script must err");
        let msg = err.to_string();
        assert!(
            msg.contains("definitely-not-a-real-script.sh"),
            "error must name the missing path; got: {msg}"
        );
    }

    #[test]
    fn flags_coding_agent_worktree_paths() {
        for p in [
            "/w/dev/.lucidos/worktrees/thread-abc",
            "/w/dev/.lucidos/worktrees/thread-abc/crates/lucidos-app/dist",
            "/w/dev/.lucidos/worktrees/thread-abc/.launch/debug/plain/lucidos-engine",
        ] {
            assert!(path_is_in_cc_worktree(Path::new(p)), "{p}");
        }
    }

    #[test]
    fn leaves_other_paths_alone() {
        for p in [
            "/Users/me/projects/lucidos/crates/lucidos-app/dist",
            "/Users/me/worktrees/lucidos/crates/lucidos-app/dist",
            "/w/dev/.lucidos/served-frontend/0",
            "/w/dev/.lucidos/cache/worktrees/thread-abc",
        ] {
            assert!(!path_is_in_cc_worktree(Path::new(p)), "{p}");
        }
    }

    #[test]
    fn does_not_require_the_path_to_exist() {
        assert!(path_is_in_cc_worktree(Path::new(
            "/gone/.lucidos/worktrees/thread-x/crates"
        )));
    }

    mod guard_tests {
        use super::*;

        #[test]
        fn repo_root_finds_scripts_marker_from_test_binary() {
            let root = repo_root().expect("repo_root must resolve from a cargo-run test binary");
            assert!(
                root.join(REPO_MARKER).exists(),
                "resolved repo root {} does not contain {REPO_MARKER}",
                root.display()
            );
        }
    }
}

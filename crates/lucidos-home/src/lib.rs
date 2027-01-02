use std::ffi::OsString;
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub mod claude_transcript;
pub mod database_container;
pub mod disposable;
pub mod private;
pub mod programs;
pub mod saved_docker;
pub mod source_builds;
pub mod workspace_relocation;
pub mod write_refusal;

#[cfg(test)]
mod disposable_tests;

pub const HOME_DIR_NAME: &str = ".lucidos";
pub const SHARED_KNOWHOW_DIR: &str = "knowhow";
pub const WORKTREES_SUBPATH: &str = ".lucidos/worktrees";
pub const SHORT_THREAD_ID_LEN: usize = 8;

pub fn thread_worktree_name(short_thread_id: &str) -> String {
    format!("thread-{short_thread_id}")
}

pub const E2E_ROOT_DIR_NAME: &str = "e2e-root";

pub const STORAGE_ROOT_MODE: u32 = 0o700;

pub const GATEWAY_DATA_ENV: &str = "LUCIDOS_GATEWAY_DATA";

pub const GATEWAY_DIR_NAME: &str = "gateway";

pub const WORKSPACES_DIR_NAME: &str = "workspaces";

pub fn workspaces_dir() -> Option<PathBuf> {
    path().as_deref().map(workspaces_dir_in)
}

pub fn workspaces_dir_in(lucidos_home: &Path) -> PathBuf {
    lucidos_home.join(WORKSPACES_DIR_NAME)
}

pub fn path() -> Option<PathBuf> {
    path_from(std::env::var_os("HOME"))
}

pub fn path_in(home: &Path) -> PathBuf {
    home.join(HOME_DIR_NAME)
}

fn path_from(home: Option<OsString>) -> Option<PathBuf> {
    let home = home.filter(|h| !h.is_empty())?;
    Some(path_in(Path::new(&home)))
}

pub fn shared_knowhow_dir_in(lucidos_home: &Path) -> PathBuf {
    lucidos_home.join(SHARED_KNOWHOW_DIR)
}

/// Shared engine-managed executable tree; readable but never writable by agents.
pub fn managed_pi_dir_in(lucidos_home: &Path) -> PathBuf {
    lucidos_home.join("pi")
}

pub fn managed_claude_code_dir_in(lucidos_home: &Path) -> PathBuf {
    lucidos_home.join("claude-code")
}

pub fn managed_codex_dir_in(lucidos_home: &Path) -> PathBuf {
    lucidos_home.join("codex")
}

pub fn managed_copilot_dir_in(lucidos_home: &Path) -> PathBuf {
    lucidos_home.join("copilot")
}

pub fn managed_agent_dirs_in(lucidos_home: &Path) -> [PathBuf; 4] {
    [
        managed_pi_dir_in(lucidos_home),
        managed_claude_code_dir_in(lucidos_home),
        managed_codex_dir_in(lucidos_home),
        managed_copilot_dir_in(lucidos_home),
    ]
}

/// The wrapper, lock and record of the compile server that agents share.
pub fn compile_server_dir_in(lucidos_home: &Path) -> PathBuf {
    lucidos_home.join("compile-server")
}

pub const CODING_AGENT_UPDATES_LOCK: &str = ".coding-agent-updates.lock";

pub fn coding_agent_updates_cache_path_in(lucidos_home: &Path) -> PathBuf {
    lucidos_home.join("coding-agent-updates.json")
}

pub fn coding_agent_verdicts_dir_in(lucidos_home: &Path) -> PathBuf {
    lucidos_home.join("coding-agent-verdicts")
}

pub fn coding_agent_verdicts_path_in(lucidos_home: &Path) -> PathBuf {
    coding_agent_verdicts_dir_in(lucidos_home).join("envelope.json")
}

/// The folder in a managed pi tree that holds one profile per pi process.
pub const MANAGED_PI_PROFILES_DIR: &str = "profiles";

/// Every pi process's profile, each with a live session key. Hidden from agents:
/// a pi process is shown its own profile and no other.
pub fn managed_pi_profiles_dir_in(lucidos_home: &Path) -> PathBuf {
    managed_pi_dir_in(lucidos_home).join(MANAGED_PI_PROFILES_DIR)
}

/// The folder in a managed copilot tree that holds one profile per session.
pub const MANAGED_COPILOT_PROFILES_DIR: &str = "profiles";

/// Every copilot session's profile. Hidden from agents: each process sees only
/// its own profile.
pub fn managed_copilot_profiles_dir_in(lucidos_home: &Path) -> PathBuf {
    managed_copilot_dir_in(lucidos_home).join(MANAGED_COPILOT_PROFILES_DIR)
}

pub fn private_entry(name: &str) -> Option<PathBuf> {
    match private::relocated() {
        Some(dir) => Some(dir.join(name)),
        None => Some(private::entry_in(&path()?, name)),
    }
}

pub fn ensure_private_entry(name: &str) -> io::Result<PathBuf> {
    let entry = match private::relocated() {
        Some(dir) => dir.join(name),
        None => private::entry_in(&ensure()?, name),
    };
    if let Some(parent) = entry.parent() {
        ensure_storage_root(parent)?;
    }
    Ok(entry)
}

pub fn gateway_data_dir() -> Option<PathBuf> {
    match std::env::var_os(GATEWAY_DATA_ENV).filter(|dir| !dir.is_empty()) {
        Some(dir) => Some(PathBuf::from(dir)),
        None => private_entry(GATEWAY_DIR_NAME),
    }
}

pub fn gateway_data_dir_under(lucidos_home: &Path) -> PathBuf {
    gateway_data_dir_from(std::env::var_os(GATEWAY_DATA_ENV), Some(lucidos_home))
        .expect("a Lucidos home was given")
}

fn gateway_data_dir_from(
    relocated: Option<OsString>,
    lucidos_home: Option<&Path>,
) -> Option<PathBuf> {
    match relocated.filter(|dir| !dir.is_empty()) {
        Some(dir) => Some(PathBuf::from(dir)),
        None => Some(default_gateway_data_dir_in(lucidos_home?)),
    }
}

pub fn default_gateway_data_dir_in(lucidos_home: &Path) -> PathBuf {
    private::entry_in(lucidos_home, GATEWAY_DIR_NAME)
}

pub fn ensure() -> io::Result<PathBuf> {
    let home = path().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))?;
    ensure_storage_root(&home)?;
    Ok(home)
}

pub fn ensure_storage_root(dir: &Path) -> io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(STORAGE_ROOT_MODE)
        .create(dir)
        .map_err(|e| annotate(e, dir, "create"))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(STORAGE_ROOT_MODE))
        .map_err(|e| refusal(e, dir))
}

pub fn create_new_storage_root(dir: &Path) -> io::Result<()> {
    std::fs::DirBuilder::new()
        .mode(STORAGE_ROOT_MODE)
        .create(dir)?;
    ensure_storage_root(dir).inspect_err(|_| {
        let _ = std::fs::remove_dir(dir);
    })
}

fn annotate(err: io::Error, dir: &Path, verb: &str) -> io::Error {
    io::Error::new(
        err.kind(),
        format!("cannot {verb} storage root {}: {err}", dir.display()),
    )
}

fn refusal(err: io::Error, dir: &Path) -> io::Error {
    if err.kind() != io::ErrorKind::PermissionDenied {
        return annotate(err, dir, "set mode 0700 on");
    }
    let owner = std::fs::metadata(dir).map(|m| m.uid().to_string());
    let owner = owner.unwrap_or_else(|_| "unknown".to_string());
    io::Error::new(
        err.kind(),
        format!(
            "storage root {} (owned by uid {owner}) cannot be made owner-only. Either \
             another user owns it, or its filesystem refuses mode changes: {err}",
            dir.display()
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn umask(mask: libc::mode_t) -> libc::mode_t {
        // SAFETY: umask has no preconditions and cannot fail.
        unsafe { libc::umask(mask) }
    }

    fn mode_of(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn the_home_sits_under_home() {
        assert_eq!(
            path_from(Some("/home/u".into())),
            Some(PathBuf::from("/home/u/.lucidos"))
        );
    }

    #[test]
    fn an_unset_or_empty_home_has_no_lucidos_home() {
        assert_eq!(path_from(None), None);
        assert_eq!(path_from(Some(OsString::new())), None);
    }

    #[test]
    fn a_new_root_is_owner_only_at_every_level_whatever_the_umask() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("a/b/root");
        let previous = umask(0);
        let result = ensure_storage_root(&root);
        umask(previous);
        result.unwrap();
        for dir in [scratch.path().join("a"), scratch.path().join("a/b"), root] {
            assert_eq!(mode_of(&dir), STORAGE_ROOT_MODE, "{}", dir.display());
        }
    }

    #[test]
    fn the_gateway_data_dir_defaults_under_the_home_unless_relocated() {
        let home = Path::new("/home/u/.lucidos");
        assert_eq!(
            gateway_data_dir_from(None, Some(home)),
            Some(PathBuf::from("/home/u/.lucidos/private/gateway"))
        );
        assert_eq!(
            gateway_data_dir_from(Some("/srv/gw".into()), None),
            Some(PathBuf::from("/srv/gw"))
        );
        assert_eq!(
            gateway_data_dir_from(Some(OsString::new()), Some(home)),
            Some(PathBuf::from("/home/u/.lucidos/private/gateway"))
        );
        assert_eq!(gateway_data_dir_from(None, None), None);
    }

    #[test]
    fn an_existing_open_root_becomes_owner_only_and_its_contents_are_untouched() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("ws");
        std::fs::create_dir(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        let file = root.join("note.md");
        std::fs::write(&file, "x").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();

        ensure_storage_root(&root).unwrap();

        assert_eq!(mode_of(&root), STORAGE_ROOT_MODE);
        assert_eq!(mode_of(&file), 0o644);
    }

    #[test]
    fn asserting_twice_is_harmless() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("ws");
        ensure_storage_root(&root).unwrap();
        ensure_storage_root(&root).unwrap();
        assert_eq!(mode_of(&root), STORAGE_ROOT_MODE);
    }

    #[test]
    fn a_root_another_user_owns_is_refused_naming_the_path_and_its_owner() {
        let own_uid = std::fs::metadata(tempfile::tempdir().unwrap().path())
            .unwrap()
            .uid();
        if own_uid == 0 {
            return;
        }
        if std::fs::metadata("/tmp").unwrap().uid() != 0 {
            return;
        }
        let err = ensure_storage_root(Path::new("/tmp")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        let message = err.to_string();
        assert!(message.contains("storage root /tmp"), "{message}");
        assert!(message.contains("uid 0"), "{message}");
    }

    #[test]
    fn a_new_root_is_created_owner_only_and_an_existing_one_is_refused() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("ws");
        let previous = umask(0);
        let result = create_new_storage_root(&root);
        umask(previous);
        result.unwrap();
        assert_eq!(mode_of(&root), STORAGE_ROOT_MODE);

        let err = create_new_storage_root(&root).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
    }

    const STORAGE_ROOT_SH: &str = include_str!("../../../scripts/lib/storage_root.sh");
    const INSTALL_SH: &str = include_str!("../../../install.sh");
    const SERVICE_SH: &str = include_str!("../../../scripts/lib/service.sh");

    #[test]
    fn the_shell_twin_names_the_same_e2e_root() {
        let line = format!("E2E_ROOT_HOME_SUBPATH=\"{HOME_DIR_NAME}/{E2E_ROOT_DIR_NAME}\"");
        assert!(
            include_str!("../../../scripts/lib/e2e_root.sh")
                .lines()
                .any(|candidate| candidate == line),
            "e2e_root.sh: {line}"
        );
    }

    fn shell_function_body<'a>(script: &'a str, name: &str) -> &'a str {
        let head = format!("\n{name}() {{\n");
        let start = script
            .find(&head)
            .unwrap_or_else(|| panic!("{name} is defined"))
            + head.len();
        let len = script[start..].find("\n}\n").expect("the function closes");
        &script[start..start + len]
    }

    #[test]
    fn the_shell_twin_names_the_same_home() {
        let line = format!("LUCIDOS_HOME_DIR_NAME=\"{HOME_DIR_NAME}\"");
        assert!(STORAGE_ROOT_SH.contains(&line), "storage_root.sh: {line}");
        let prefix = format!("${{LUCIDOS_PREFIX:-$HOME/{HOME_DIR_NAME}}}");
        assert!(INSTALL_SH.contains(&prefix), "install.sh's default prefix");
        let private_line = format!("LUCIDOS_PRIVATE_DIR_NAME=\"{}\"", private::DIR_NAME);
        assert!(
            STORAGE_ROOT_SH.contains(&private_line),
            "storage_root.sh: {private_line}"
        );
        let network_toml = format!(
            "lucidos_private_entry_in \"${{1%/}}/{HOME_DIR_NAME}\" {}",
            private::NETWORK_TOML
        );
        assert!(
            SERVICE_SH.contains(&network_toml),
            "service.sh's network.toml"
        );
        let gateway = shell_function_body(STORAGE_ROOT_SH, "gateway_data_dir");
        let default =
            format!("${{{GATEWAY_DATA_ENV}:-$(lucidos_private_entry {GATEWAY_DIR_NAME})}}");
        assert!(
            gateway.contains(&default),
            "storage_root.sh's gateway_data_dir"
        );
    }

    #[test]
    fn the_shell_resolver_matches_the_rust_entry_rule() {
        let lib = shell_function_body(STORAGE_ROOT_SH, "lucidos_private_entry_in");
        let names_line = lib
            .lines()
            .find_map(|line| line.trim().strip_prefix("local names=\""))
            .expect("the resolver lists its names");
        let mut shell: Vec<&str> = names_line.trim_end_matches('"').split(' ').collect();
        let mut rust = private::legacy_entries();
        shell.sort_unstable();
        rust.sort_unstable();
        assert_eq!(shell, rust);
        assert!(lib.contains(&format!("/{}/", private::DIR_NAME)), "{lib}");
    }

    #[test]
    fn both_shell_helpers_assert_the_same_mode_the_same_way() {
        let lib = shell_function_body(STORAGE_ROOT_SH, "ensure_storage_root");
        let installer = shell_function_body(INSTALL_SH, "ensure_storage_root");
        assert_eq!(
            lib, installer,
            "install.sh's copy drifted from storage_root.sh"
        );
        assert!(
            lib.contains(&format!("chmod {STORAGE_ROOT_MODE:o} ")),
            "{lib}"
        );
        let umask = 0o777 & !STORAGE_ROOT_MODE;
        assert!(lib.contains(&format!("umask {umask:03o} ")), "{lib}");
    }

    #[test]
    fn a_root_under_a_file_fails_naming_the_path() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("file");
        std::fs::write(&file, "x").unwrap();
        let root = file.join("ws");
        let err = ensure_storage_root(&root).unwrap_err();
        assert!(
            err.to_string().contains(&root.display().to_string()),
            "{err}"
        );
    }

    #[test]
    fn managed_copilot_helpers_sit_under_lucidos_home() {
        let home = Path::new("/home/u/.lucidos");
        assert_eq!(
            managed_copilot_dir_in(home),
            PathBuf::from("/home/u/.lucidos/copilot")
        );
        assert_eq!(
            managed_copilot_profiles_dir_in(home),
            PathBuf::from("/home/u/.lucidos/copilot/profiles")
        );
        assert_eq!(
            managed_agent_dirs_in(home),
            [
                PathBuf::from("/home/u/.lucidos/pi"),
                PathBuf::from("/home/u/.lucidos/claude-code"),
                PathBuf::from("/home/u/.lucidos/codex"),
                PathBuf::from("/home/u/.lucidos/copilot"),
            ]
        );
    }
}

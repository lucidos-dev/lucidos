use super::*;

#[test]
fn write_lucidos_cli_skill_writes_file() {
    let tmp = tempfile::tempdir().unwrap();
    write_lucidos_cli_skill(tmp.path(), tmp.path(), LUCIDOS_CLI_SKILL).unwrap();
    let skill = tmp.path().join(".claude/skills/lucidos-cli/SKILL.md");
    let content = std::fs::read_to_string(&skill).unwrap();
    assert!(content.contains("lucidos data write"));
    assert!(content.starts_with("---"));
}

#[test]
fn find_lucidos_cli_dir_returns_none_when_no_binary() {
    let tmp = tempfile::tempdir().unwrap();
    assert!(find_lucidos_cli_dir(tmp.path()).is_none());
}

#[test]
fn find_lucidos_cli_dir_finds_binary_at_start() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join(LUCIDOS_BIN_NAME), b"").unwrap();
    let found = find_lucidos_cli_dir(tmp.path()).expect("should find at start");
    assert_eq!(found, tmp.path());
}

#[test]
fn find_lucidos_cli_dir_walks_up_from_deps_dir() {
    let target = tempfile::tempdir().unwrap();
    let deps = target.path().join("deps");
    std::fs::create_dir(&deps).unwrap();
    std::fs::write(target.path().join(LUCIDOS_BIN_NAME), b"").unwrap();
    let found = find_lucidos_cli_dir(&deps).expect("should walk up to find binary");
    assert_eq!(found, target.path());
}

#[test]
fn workspace_bin_dir_is_under_dotlucidos() {
    let ws = std::path::Path::new("/tmp/ws");
    assert_eq!(workspace_bin_dir(ws), ws.join(".lucidos").join("bin"));
}

#[cfg(unix)]
#[test]
fn ensure_bin_symlink_creates_symlink_to_cli() {
    let ws = tempfile::tempdir().unwrap();
    let cli = tempfile::tempdir().unwrap();
    std::fs::write(cli.path().join(LUCIDOS_BIN_NAME), b"").unwrap();

    let bin_dir = ensure_bin_symlink(ws.path(), ws.path(), Some(cli.path()))
        .expect("should install symlink when cli_dir is given");

    assert_eq!(bin_dir, ws.path().join(".lucidos").join("bin"));
    let link = bin_dir.join(LUCIDOS_BIN_NAME);
    let target = std::fs::read_link(&link).expect("should be a symlink");
    assert_eq!(target, cli.path().join(LUCIDOS_BIN_NAME));
}

#[test]
fn ensure_bin_symlink_returns_none_when_no_cli_dir() {
    let ws = tempfile::tempdir().unwrap();
    assert!(ensure_bin_symlink(ws.path(), ws.path(), None).is_none());
    assert!(
        !ws.path().join(".lucidos/bin").exists(),
        "bin dir must not be created when there's no binary to point to"
    );
}

#[test]
fn ensure_bin_symlink_returns_none_when_cli_binary_missing() {
    let ws = tempfile::tempdir().unwrap();
    let cli = tempfile::tempdir().unwrap();
    assert!(ensure_bin_symlink(ws.path(), ws.path(), Some(cli.path())).is_none());
}

#[cfg(unix)]
#[test]
fn ensure_bin_symlink_is_idempotent() {
    let ws = tempfile::tempdir().unwrap();
    let cli = tempfile::tempdir().unwrap();
    std::fs::write(cli.path().join(LUCIDOS_BIN_NAME), b"").unwrap();

    let first = ensure_bin_symlink(ws.path(), ws.path(), Some(cli.path())).unwrap();
    let second = ensure_bin_symlink(ws.path(), ws.path(), Some(cli.path())).unwrap();
    assert_eq!(first, second);

    let link = first.join(LUCIDOS_BIN_NAME);
    let target = std::fs::read_link(&link).unwrap();
    assert_eq!(target, cli.path().join(LUCIDOS_BIN_NAME));
}

#[cfg(unix)]
#[test]
fn ensure_bin_symlink_replaces_stale_target() {
    let ws = tempfile::tempdir().unwrap();
    let old_cli = tempfile::tempdir().unwrap();
    let new_cli = tempfile::tempdir().unwrap();
    std::fs::write(old_cli.path().join(LUCIDOS_BIN_NAME), b"").unwrap();
    std::fs::write(new_cli.path().join(LUCIDOS_BIN_NAME), b"").unwrap();

    ensure_bin_symlink(ws.path(), ws.path(), Some(old_cli.path())).unwrap();
    ensure_bin_symlink(ws.path(), ws.path(), Some(new_cli.path())).unwrap();

    let link = ws.path().join(".lucidos/bin").join(LUCIDOS_BIN_NAME);
    let target = std::fs::read_link(&link).unwrap();
    assert_eq!(
        target,
        new_cli.path().join(LUCIDOS_BIN_NAME),
        "stale symlink (pointing at old engine location) must be replaced"
    );
}

#[test]
fn workspace_script_env_vars_always_sets_lucidos_workspace() {
    let ws = tempfile::tempdir().unwrap();
    let vars = workspace_script_env_vars(ws.path(), None, None, None);
    let map: std::collections::HashMap<_, _> = vars.into_iter().collect();
    assert_eq!(
        map.get("LUCIDOS_WORKSPACE").map(String::as_str),
        Some(ws.path().display().to_string().as_str()),
        "LUCIDOS_WORKSPACE must be set even without the CLI — scripts may want \
         to know the workspace path for direct fs access"
    );
}

#[test]
fn workspace_script_env_vars_skips_path_when_cli_and_pg_unavailable() {
    let ws = tempfile::tempdir().unwrap();
    let vars = workspace_script_env_vars(ws.path(), None, None, None);
    let map: std::collections::HashMap<_, _> = vars.into_iter().collect();
    assert!(
        !map.contains_key("PATH"),
        "must not inject PATH when there's no CLI or PG dir to point at — \
         otherwise we'd shadow the inherited PATH for no benefit"
    );
}

#[cfg(unix)]
#[test]
fn workspace_script_env_vars_prepends_bin_dir_to_path() {
    let ws = tempfile::tempdir().unwrap();
    let cli = tempfile::tempdir().unwrap();
    std::fs::write(cli.path().join(LUCIDOS_BIN_NAME), b"").unwrap();

    let vars = workspace_script_env_vars(ws.path(), Some(cli.path()), None, None);
    let map: std::collections::HashMap<_, _> = vars.into_iter().collect();

    let path = map
        .get("PATH")
        .expect("PATH must be set when CLI available");
    let bin_dir = ws.path().join(".lucidos/bin");
    let bin_str = bin_dir.display().to_string();
    let first = path.split(':').next().unwrap_or("");
    assert_eq!(
        first, bin_str,
        "workspace .lucidos/bin must come FIRST in PATH so `lucidos` resolves to our symlink"
    );
}

#[cfg(unix)]
#[test]
fn workspace_script_env_vars_puts_the_ps_shim_after_the_cli_bin_dir() {
    let ws = tempfile::tempdir().unwrap();
    let cli = tempfile::tempdir().unwrap();
    let shim = tempfile::tempdir().unwrap();
    std::fs::write(cli.path().join(LUCIDOS_BIN_NAME), b"").unwrap();

    let vars = workspace_script_env_vars(ws.path(), Some(cli.path()), Some(shim.path()), None);
    let map: std::collections::HashMap<_, _> = vars.into_iter().collect();

    let dirs: Vec<_> = std::env::split_paths(&map["PATH"]).take(2).collect();
    assert_eq!(
        dirs,
        vec![ws.path().join(".lucidos/bin"), shim.path().to_path_buf()]
    );
}

#[test]
fn workspace_script_env_vars_prepends_pg_bin_dir_for_bare_psql() {
    let ws = tempfile::tempdir().unwrap();
    let pg = tempfile::tempdir().unwrap();
    let vars = workspace_script_env_vars(ws.path(), None, None, Some(pg.path()));
    let map: std::collections::HashMap<_, _> = vars.into_iter().collect();
    let path = map.get("PATH").expect("PATH must be set when PG dir given");
    assert!(
        std::env::split_paths(path).any(|p| p == pg.path()),
        "LUCIDOS_PG_BIN_DIR must be on the script PATH so `psql` resolves: {path}"
    );
}

#[test]
fn workspace_script_env_vars_ignores_nonexistent_pg_bin_dir() {
    let ws = tempfile::tempdir().unwrap();
    let missing = ws.path().join("does-not-exist");
    let vars = workspace_script_env_vars(ws.path(), None, None, Some(&missing));
    let map: std::collections::HashMap<_, _> = vars.into_iter().collect();
    assert!(
        !map.contains_key("PATH"),
        "a non-existent PG dir must not be prepended (no point shadowing PATH)"
    );
}

#[test]
fn resolve_cli_dir_prefers_env_bin_when_file_exists() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join(LUCIDOS_BIN_NAME);
    std::fs::write(&bin, b"").unwrap();
    let other = tempfile::tempdir().unwrap();
    let resolved = resolve_cli_dir(Some(bin.into_os_string()), Some(other.path()));
    assert_eq!(resolved.as_deref(), Some(dir.path()));
}

#[test]
fn resolve_cli_dir_falls_back_to_sibling_walk_when_env_unset() {
    let target = tempfile::tempdir().unwrap();
    std::fs::write(target.path().join(LUCIDOS_BIN_NAME), b"").unwrap();
    let resolved = resolve_cli_dir(None, Some(target.path()));
    assert_eq!(resolved.as_deref(), Some(target.path()));
}

#[test]
fn resolve_cli_dir_falls_back_when_env_bin_missing() {
    let target = tempfile::tempdir().unwrap();
    std::fs::write(target.path().join(LUCIDOS_BIN_NAME), b"").unwrap();
    let phantom = target.path().join("nope").join(LUCIDOS_BIN_NAME);
    let resolved = resolve_cli_dir(Some(phantom.into_os_string()), Some(target.path()));
    assert_eq!(
        resolved.as_deref(),
        Some(target.path()),
        "a missing LUCIDOS_CLI_BIN must fall back to the sibling-walk, not its bogus parent"
    );
}

#[test]
fn resolve_cli_dir_none_when_nothing_resolves() {
    let empty = tempfile::tempdir().unwrap();
    assert!(resolve_cli_dir(None, Some(empty.path())).is_none());
    assert!(resolve_cli_dir(None, None).is_none());
}

fn launch_dir_with_cli(bytes: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(LUCIDOS_BIN_NAME), bytes).unwrap();
    dir
}

fn publish_cli(dir: &Path, bytes: &str) {
    let temp = dir.join("lucidos.publish");
    std::fs::write(&temp, bytes).unwrap();
    std::fs::rename(temp, dir.join(LUCIDOS_BIN_NAME)).unwrap();
}

fn pinned_bytes(pin_dir: &Path) -> String {
    std::fs::read_to_string(pin_dir.join(LUCIDOS_BIN_NAME)).unwrap()
}

const LAUNCHED_AS: FileId = (1, 1);

fn unchanged_launch_id() -> Option<FileId> {
    Some(LAUNCHED_AS)
}

#[cfg(unix)]
#[test]
fn pin_cli_survives_a_later_publish_into_the_launch_dir() {
    let launch = launch_dir_with_cli("engine-build-cli");
    let workspace = tempfile::tempdir().unwrap();
    let pin_dir = pinned_cli_dir(workspace.path());

    let pinned = pin_cli(launch.path(), &pin_dir, LAUNCHED_AS, unchanged_launch_id).unwrap();
    publish_cli(launch.path(), "newer-build-cli");

    assert_eq!(pinned, pin_dir);
    assert_eq!(pinned_bytes(&pin_dir), "engine-build-cli");
}

#[cfg(unix)]
#[test]
fn pin_cli_leaves_a_running_cli_on_its_old_inode_when_it_re_pins() {
    use std::io::Read;
    let launch = launch_dir_with_cli("first");
    let workspace = tempfile::tempdir().unwrap();
    let pin_dir = pinned_cli_dir(workspace.path());
    pin_cli(launch.path(), &pin_dir, LAUNCHED_AS, unchanged_launch_id).unwrap();
    let mut running = std::fs::File::open(pin_dir.join(LUCIDOS_BIN_NAME)).unwrap();

    publish_cli(launch.path(), "second");
    pin_cli(launch.path(), &pin_dir, LAUNCHED_AS, unchanged_launch_id).unwrap();

    let mut seen = String::new();
    running.read_to_string(&mut seen).unwrap();
    assert_eq!(
        seen, "first",
        "a re-pin must not write onto the running inode"
    );
    assert_eq!(pinned_bytes(&pin_dir), "second");
}

#[cfg(unix)]
#[test]
fn pin_cli_leaves_no_temp_file_behind() {
    let launch = launch_dir_with_cli("same");
    let workspace = tempfile::tempdir().unwrap();
    let pin_dir = pinned_cli_dir(workspace.path());
    pin_cli(launch.path(), &pin_dir, LAUNCHED_AS, unchanged_launch_id).unwrap();
    pin_cli(launch.path(), &pin_dir, LAUNCHED_AS, unchanged_launch_id).unwrap();

    let names: Vec<_> = std::fs::read_dir(&pin_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, [std::ffi::OsString::from(LUCIDOS_BIN_NAME)]);
}

#[test]
fn pin_cli_refuses_when_a_publish_replaced_the_engine_before_it() {
    let launch = launch_dir_with_cli("maybe-newer");
    let workspace = tempfile::tempdir().unwrap();
    let pin_dir = pinned_cli_dir(workspace.path());
    let replaced_engine = || Some((1, 2));

    let result = pin_cli(launch.path(), &pin_dir, LAUNCHED_AS, replaced_engine);

    assert!(result.is_err());
    assert!(
        !pin_dir.join(LUCIDOS_BIN_NAME).exists(),
        "a raced pin must not land"
    );
    assert_eq!(std::fs::read_dir(&pin_dir).unwrap().count(), 0);
}

#[test]
fn pin_cli_refuses_when_the_launch_path_cannot_be_probed() {
    let launch = launch_dir_with_cli("cli");
    let workspace = tempfile::tempdir().unwrap();
    let pin_dir = pinned_cli_dir(workspace.path());

    assert!(pin_cli(launch.path(), &pin_dir, LAUNCHED_AS, || None).is_err());
    assert!(!pin_dir.join(LUCIDOS_BIN_NAME).exists());
}

#[test]
fn pin_cli_replaces_a_temp_file_a_crash_left_behind() {
    let launch = launch_dir_with_cli("cli");
    let workspace = tempfile::tempdir().unwrap();
    let pin_dir = pinned_cli_dir(workspace.path());
    std::fs::create_dir_all(&pin_dir).unwrap();
    std::fs::write(
        pin_dir.join(format!("{LUCIDOS_BIN_NAME}.pin-tmp")),
        "partial",
    )
    .unwrap();

    pin_cli(launch.path(), &pin_dir, LAUNCHED_AS, unchanged_launch_id).unwrap();

    assert_eq!(pinned_bytes(&pin_dir), "cli");
    assert_eq!(std::fs::read_dir(&pin_dir).unwrap().count(), 1);
}

#[cfg(unix)]
#[test]
fn pin_cli_errors_instead_of_panicking_when_the_workspace_is_unwritable() {
    let launch = launch_dir_with_cli("cli");
    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join(".lucidos"), "not a dir").unwrap();

    let result = pin_cli(
        launch.path(),
        &pinned_cli_dir(workspace.path()),
        LAUNCHED_AS,
        unchanged_launch_id,
    );

    assert!(result.is_err());
}

#[test]
fn lucidos_cli_dir_is_the_resolved_dir_when_nothing_was_pinned() {
    assert!(PINNED_CLI_DIR.get().is_none());
    assert_eq!(lucidos_cli_dir(), CLI_DIR.as_deref());
}

#[test]
fn a_launch_folder_in_a_store_is_no_cli_for_agents() {
    let (pin, launch) = (Path::new("/ws/cli"), Path::new("/launch"));
    for (pinned, in_a_store, found) in [
        (Some(pin), true, Some(pin)),
        (Some(pin), false, Some(pin)),
        (None, false, Some(launch)),
        (None, true, None),
    ] {
        assert_eq!(cli_for_agents(pinned, Some(launch), |_| in_a_store), found);
    }
}

#[cfg(unix)]
#[test]
fn file_id_changes_when_a_rename_replaces_the_path() {
    let dir = launch_dir_with_cli("a");
    let path = dir.path().join(LUCIDOS_BIN_NAME);
    let before = file_id(&path).unwrap();
    publish_cli(dir.path(), "b");
    assert_ne!(file_id(&path).unwrap(), before);
    assert!(file_id(&dir.path().join("missing")).is_none());
}

mod guard_tests {
    use super::*;

    fn cli_docs() -> [(&'static str, String); 2] {
        let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        [
            (
                ".claude/skills/lucidos-cli/SKILL.md",
                LUCIDOS_CLI_SKILL.to_string(),
            ),
            (
                "system-knowhow/lucidos-cli.md",
                crate::core::knowhow::doc_family_text(&repo, "system-knowhow/lucidos-cli.md"),
            ),
        ]
    }

    #[test]
    fn no_cli_doc_recipe_awaits_its_own_child() {
        for (name, doc) in cli_docs() {
            for (i, block) in doc.split("```").skip(1).step_by(2).enumerate() {
                assert!(
                    !(block.contains("--relation child") && block.contains("await-event")),
                    "{name} code block {i} spawns a child and then awaits its completion. \
                 The child's own callback already re-opens this thread, so the wait \
                 buys nothing and adds a clock that expires for nothing.\n{block}"
                );
            }
        }
    }

    #[test]
    fn cli_docs_name_the_two_legitimate_completion_waits() {
        for (name, doc) in cli_docs() {
            for needle in ["\"child_thread_id\"", "CodingAgentIdled", "{\"thread_id\""] {
                assert!(
                    doc.contains(needle),
                    "{name} must keep naming how to await a completion that is not your \
                 own child's (missing: {needle:?})"
                );
            }
        }
    }
}

/// A worktree in its workspace, and a folder outside both that links lead to.
struct Planted {
    _tmp: tempfile::TempDir,
    workspace: PathBuf,
    worktree: PathBuf,
    outside: PathBuf,
}

fn planted() -> Planted {
    let tmp = tempfile::tempdir().unwrap();
    let top = tmp.path().canonicalize().unwrap();
    let workspace = top.join("ws");
    let worktree = workspace
        .join(crate::paths::WORKTREES_SUBPATH)
        .join("thread-1");
    let outside = top.join("outside");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    for name in ["SKILL.md", LUCIDOS_BIN_NAME] {
        std::fs::write(outside.join(name), "outside").unwrap();
    }
    Planted {
        _tmp: tmp,
        workspace,
        worktree,
        outside,
    }
}

impl Planted {
    fn link(&self, rel: &str, target: &Path) {
        let link = self.worktree.join(rel);
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    fn write_skill(&self) -> std::io::Result<()> {
        write_lucidos_cli_skill(&self.workspace, &self.worktree, LUCIDOS_CLI_SKILL)
    }

    fn link_cli(&self, cli_dir: &Path) -> Option<PathBuf> {
        ensure_bin_symlink(&self.workspace, &self.worktree, Some(cli_dir))
    }

    fn assert_outside_untouched(&self) {
        for name in ["SKILL.md", LUCIDOS_BIN_NAME] {
            let path = self.outside.join(name);
            assert!(std::fs::symlink_metadata(&path).unwrap().is_file());
            assert_eq!(std::fs::read_to_string(path).unwrap(), "outside");
        }
        assert_eq!(std::fs::read_dir(&self.outside).unwrap().count(), 2);
    }
}

#[test]
fn a_link_planted_at_the_skill_is_replaced_and_never_followed() {
    for target in ["SKILL.md", "missing"] {
        let p = planted();
        p.link(LUCIDOS_CLI_SKILL_REL_PATH, &p.outside.join(target));
        p.write_skill().unwrap();
        p.assert_outside_untouched();
        let skill = p.worktree.join(LUCIDOS_CLI_SKILL_REL_PATH);
        assert!(std::fs::symlink_metadata(&skill).unwrap().is_file());
        assert_eq!(std::fs::read_to_string(skill).unwrap(), LUCIDOS_CLI_SKILL);
    }
}

#[test]
fn a_linked_folder_above_the_skill_is_refused() {
    for folder in [".claude/skills/lucidos-cli", ".claude/skills", ".claude"] {
        let p = planted();
        p.link(folder, &p.outside);
        p.write_skill().unwrap_err();
        p.assert_outside_untouched();
    }
}

#[test]
fn a_skills_folder_that_links_within_the_worktree_still_gets_the_skill() {
    let p = planted();
    std::fs::create_dir_all(p.worktree.join(".agents/skills")).unwrap();
    p.link(".claude/skills", Path::new("../.agents/skills"));
    p.write_skill().unwrap();
    let real = p.worktree.join(".agents/skills/lucidos-cli/SKILL.md");
    assert_eq!(std::fs::read_to_string(real).unwrap(), LUCIDOS_CLI_SKILL);
}

#[test]
fn a_link_planted_at_the_cli_is_replaced_and_never_followed() {
    let p = planted();
    let cli = tempfile::tempdir().unwrap();
    std::fs::write(cli.path().join(LUCIDOS_BIN_NAME), b"").unwrap();
    p.link(".lucidos/bin/lucidos", &p.outside.join(LUCIDOS_BIN_NAME));
    let bin = p.link_cli(cli.path()).unwrap();
    p.assert_outside_untouched();
    let target = std::fs::read_link(bin.join(LUCIDOS_BIN_NAME)).unwrap();
    assert_eq!(target, cli.path().join(LUCIDOS_BIN_NAME));
}

#[test]
fn a_linked_folder_above_the_cli_link_is_refused() {
    let cli = tempfile::tempdir().unwrap();
    std::fs::write(cli.path().join(LUCIDOS_BIN_NAME), b"").unwrap();
    for folder in [".lucidos/bin", ".lucidos"] {
        let p = planted();
        std::fs::remove_file(p.outside.join(LUCIDOS_BIN_NAME)).unwrap();
        p.link(folder, &p.outside);
        assert!(p.link_cli(cli.path()).is_none(), "{folder}");
        let names = std::fs::read_dir(&p.outside).unwrap().count();
        assert_eq!(names, 1, "{folder}: something was made through the link");
    }
}

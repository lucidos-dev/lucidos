//! What the upgrade does when an agent plants a link in `data/config/`.

use super::*;
use crate::api::proxy::load_proxy_config;
use crate::core::pinned_path::swap_hook;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::PathBuf;

const LEGACY: &str =
    r#"{"x": {"base_url": "https://x", "auth": {"type": "bearer", "credential": "k"}}}"#;

struct Fixture {
    _tmp: tempfile::TempDir,
    workspace: PathBuf,
    config: PathBuf,
    outside: PathBuf,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let top = tmp.path().canonicalize().unwrap();
    let workspace = top.join("ws");
    let config = workspace.join("data/config");
    let outside = top.join("outside");
    fs::create_dir_all(&config).unwrap();
    fs::create_dir_all(workspace.join(".lucidos")).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(config.join("apis.json"), LEGACY).unwrap();
    fs::write(outside.join("protected"), "protected").unwrap();
    Fixture {
        _tmp: tmp,
        workspace,
        config,
        outside,
    }
}

impl Fixture {
    fn migrate(&self) -> Result<MigrationOutcome, String> {
        migrate_apis_json_if_needed(
            &crate::core::repository_lock::held_for_test(),
            &self.workspace,
        )
    }

    /// Swap `config/` for a link just before use number `nth` of `name` in it.
    fn swap_config_before(&self, name: &str, nth: usize, target: PathBuf) {
        let (config, aside) = (self.config.clone(), self.aside());
        swap_hook::before_use(&self.config.join(name), nth, move || {
            fs::rename(&config, aside).unwrap();
            symlink(target, config).unwrap();
        });
    }

    fn aside(&self) -> PathBuf {
        self.workspace.join("data/aside")
    }

    fn hide_outside(&self) {
        lucidos_home::private::replace_paths(
            &lucidos_home::private::workspace_paths_file(&self.workspace),
            &[],
            std::slice::from_ref(&self.outside),
        )
        .unwrap();
    }

    fn assert_protected_untouched(&self) {
        let text = fs::read_to_string(self.outside.join("protected")).unwrap();
        assert_eq!(text, "protected", "written through the link");
    }

    fn assert_migrated(&self) {
        let text = fs::read_to_string(self.config.join("apis.json")).unwrap();
        assert!(text.contains("pipeline"), "{text}");
    }
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn is_link(path: &Path) -> bool {
    fs::symlink_metadata(path).unwrap().file_type().is_symlink()
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn a_link_at_the_old_temporary_name_is_never_written_through() {
    let f = fixture();
    symlink(f.outside.join("protected"), f.config.join("apis.json.tmp")).unwrap();
    f.migrate().unwrap();
    f.assert_protected_untouched();
    f.assert_migrated();
    assert!(!is_link(&f.config.join("apis.json")));
}

#[test]
fn a_link_at_the_backup_name_is_replaced() {
    let f = fixture();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    for ts in now..now + 60 {
        let backup = f.config.join(format!("apis.json.bak.{ts}"));
        symlink(f.outside.join("protected"), backup).unwrap();
    }
    let MigrationOutcome::Migrated { backup_path } = f.migrate().unwrap() else {
        panic!("expected an upgrade");
    };
    f.assert_protected_untouched();
    assert!(!is_link(&backup_path));
    assert_eq!(fs::read_to_string(backup_path).unwrap(), LEGACY);
}

#[test]
fn a_config_folder_linked_out_of_data_is_left_alone() {
    let f = fixture();
    fs::write(f.outside.join("apis.json"), LEGACY).unwrap();
    fs::remove_dir_all(&f.config).unwrap();
    symlink(&f.outside, &f.config).unwrap();
    f.migrate().unwrap_err();
    assert_eq!(names(&f.outside), ["apis.json", "protected"]);
    let text = fs::read_to_string(f.outside.join("apis.json")).unwrap();
    assert_eq!(text, LEGACY);
}

#[test]
fn a_link_to_a_hidden_file_is_neither_copied_nor_loaded() {
    let f = fixture();
    let hidden = f.outside.join("hidden.json");
    fs::write(&hidden, LEGACY).unwrap();
    f.hide_outside();
    fs::remove_file(f.config.join("apis.json")).unwrap();
    symlink(&hidden, f.config.join("apis.json")).unwrap();
    f.migrate().unwrap_err();
    assert_eq!(names(&f.config), ["apis.json"]);

    fs::write(&hidden, r#"{"secret": {"base_url": "https://x"}}"#).unwrap();
    let load = load_proxy_config(&f.workspace);
    assert!(load.providers.is_empty(), "a hidden file was loaded");
    assert_eq!(load.rejected.len(), 1);
    assert!(load.rejected[0].provider.is_none());
}

#[test]
fn both_files_keep_the_mode_of_the_original() {
    for wanted in [0o600, 0o666] {
        let f = fixture();
        let live = f.config.join("apis.json");
        fs::set_permissions(&live, fs::Permissions::from_mode(wanted)).unwrap();
        let MigrationOutcome::Migrated { backup_path } = f.migrate().unwrap() else {
            panic!("expected an upgrade");
        };
        assert_eq!(mode(&backup_path), wanted, "the backup");
        assert_eq!(mode(&live), wanted, "the live file");
    }
}

#[test]
fn a_link_to_an_ordinary_file_is_upgraded_in_place_of_the_link() {
    let f = fixture();
    let live = f.config.join("apis.json");
    for target in [f.config.join("shared.json"), f.outside.join("shared.json")] {
        fs::remove_file(&live).unwrap();
        fs::write(&target, LEGACY).unwrap();
        symlink(&target, &live).unwrap();
        f.migrate().unwrap();
        f.assert_migrated();
        assert!(!is_link(&live));
        assert_eq!(fs::read_to_string(&target).unwrap(), LEGACY);

        fs::remove_file(&live).unwrap();
        fs::write(&target, r#"{"x": {"base_url": "https://x"}}"#).unwrap();
        symlink(&target, &live).unwrap();
        assert!(load_proxy_config(&f.workspace).providers.contains_key("x"));
    }
}

#[test]
fn a_data_folder_on_another_disk_is_upgraded_and_loaded() {
    let f = fixture();
    let moved = f.outside.join("volume");
    fs::rename(f.workspace.join("data"), &moved).unwrap();
    symlink(&moved, f.workspace.join("data")).unwrap();
    f.migrate().unwrap();
    f.assert_migrated();
    assert!(load_proxy_config(&f.workspace).providers.contains_key("x"));
}

#[test]
fn an_unreadable_private_paths_file_does_not_stop_an_ordinary_load() {
    let f = fixture();
    f.migrate().unwrap();
    let paths = lucidos_home::private::workspace_paths_file(&f.workspace);
    fs::create_dir_all(&paths).unwrap();
    assert!(load_proxy_config(&f.workspace).providers.contains_key("x"));
    fs::remove_file(f.config.join("apis.json")).unwrap();
    let load = load_proxy_config(&f.workspace);
    assert!(load.providers.is_empty() && load.rejected.is_empty());
}

#[test]
fn a_config_folder_swapped_during_the_upgrade_redirects_no_step() {
    const BACKUP: &str = "apis.json.bak.1";
    for (name, nth) in [
        ("apis.json", 0),
        ("apis.json", 1),
        (BACKUP, 0),
        ("apis.json", 2),
    ] {
        for sibling in [false, true] {
            let f = fixture();
            let target = match sibling {
                true => f.workspace.join("data/sibling"),
                false => f.outside.join("folder"),
            };
            fs::create_dir_all(&target).unwrap();
            fs::write(target.join("apis.json"), LEGACY).unwrap();
            f.swap_config_before(name, nth, target.clone());
            migrate(
                &crate::core::repository_lock::held_for_test(),
                &f.workspace,
                BACKUP,
                |live, text, mode| live.write_atomic_with_mode(text.as_bytes(), mode),
            )
            .unwrap_err();
            assert!(is_link(&f.config), "{name} {nth}: the swap never ran");
            assert_eq!(names(&target), ["apis.json"], "{name} {nth}");
            for dir in [target, f.aside()] {
                assert_eq!(fs::read_to_string(dir.join("apis.json")).unwrap(), LEGACY);
            }
        }
    }
}

#[test]
fn a_config_folder_that_became_a_link_is_not_read_through() {
    let f = fixture();
    let live = pin_data_contained(&f.workspace.join(DATA_DIR), CONFIG_DIR)
        .and_then(|folder| folder.child(APIS_JSON.as_ref()))
        .unwrap();
    let sibling = f.workspace.join("data/sibling");
    fs::rename(&f.config, f.aside()).unwrap();
    fs::create_dir(&sibling).unwrap();
    fs::write(sibling.join(APIS_JSON), LEGACY).unwrap();
    symlink(&sibling, &f.config).unwrap();
    read_live(&f.workspace, &live).unwrap_err();
}

#[test]
fn a_failed_rewrite_leaves_the_live_file_and_no_backup() {
    let f = fixture();
    let backup = f.config.join("apis.json.bak.1");
    let refused = migrate(
        &crate::core::repository_lock::held_for_test(),
        &f.workspace,
        "apis.json.bak.1",
        |_, _, _| {
            assert_eq!(fs::read_to_string(&backup).unwrap(), LEGACY);
            Err(io::Error::other("no space"))
        },
    )
    .unwrap_err();
    assert!(refused.contains("no space"), "{refused}");
    assert_eq!(names(&f.config), ["apis.json"]);
    let live = fs::read_to_string(f.config.join("apis.json")).unwrap();
    assert_eq!(live, LEGACY);
}

use super::*;
use crate::engine_control::FakeEngineControl;
use lucidos_gateway_base::registry::{Registry, WORKSPACE_MARKER};

fn managed(app_data: &Path, root: &Path, id: &str) -> Workspace {
    fs::create_dir_all(app_data).unwrap();
    let gateway = lucidos_gateway_base::gateway_identity::load_or_create(app_data).unwrap();
    let root = prepare_root(root, app_data, None).unwrap();
    mark_install(app_data).unwrap();
    let mut ws = Workspace::new(id.to_string(), id.to_string(), 5012);
    AllocatedDirectory::allocate(&root, id, &BTreeSet::new())
        .unwrap()
        .record(&mut ws, &gateway)
        .unwrap();
    ws
}

fn save(app_data: &Path, workspaces: Vec<Workspace>) {
    Registry {
        workspaces,
        ..Registry::default()
    }
    .save(&app_data.join("config/workspaces.json"))
    .unwrap();
}

#[test]
fn purge_removes_only_the_install_that_provisioned_the_workspace() {
    let home = tempfile::tempdir().unwrap();
    let first = home.path().join("first");
    let other = home.path().join("other");
    let root = lucidos_home::workspaces_dir_in(home.path());
    let own = managed(&first, &root, "demo");
    let peer = managed(&other, &root, "demo");
    let adopted_path = root.join("adopted");
    fs::create_dir(&adopted_path).unwrap();
    let mut adopted = Workspace::new("adopted".into(), "Adopted".into(), 5013);
    adopted.dir = adopted_path.to_str().unwrap().into();
    save(&first, vec![own.clone(), adopted]);
    save(&other, vec![peer.clone()]);

    purge(
        &first,
        &root,
        &[other.join("config/workspaces.json")],
        &FakeEngineControl::default(),
    )
    .unwrap();
    assert!(!first.exists());
    assert!(!Path::new(&own.dir).exists());
    assert!(Path::new(&peer.dir).is_dir());
    assert!(adopted_path.is_dir());
}

#[test]
fn a_peer_service_with_an_unreadable_folder_stops_the_purge() {
    let home = tempfile::tempdir().unwrap();
    let roots = lucidos_installs::ScanRoots::under(home.path());
    let agents = home.path().join("Library/LaunchAgents");
    fs::create_dir_all(&agents).unwrap();
    let unit = agents.join("com.lucidos.gateway.peer.plist");
    fs::write(
        &unit,
        "<key>LUCIDOS_GATEWAY_DATA</key> <!-- edited -->\n<string>/mnt/data</string>\n",
    )
    .unwrap();
    let scan = || lucidos_installs::scan(&roots, &lucidos_installs::RunningProcess::default());

    let err = peer_registries(home.path(), scan()).unwrap_err();
    assert!(err.to_string().contains(unit.to_str().unwrap()), "{err}");

    let peer = home.path().join("peer data");
    fs::create_dir_all(peer.join("config")).unwrap();
    fs::write(peer.join("config/workspaces.json"), "{}").unwrap();
    fs::write(
        &unit,
        format!(
            "<key>LUCIDOS_GATEWAY_DATA</key>\n<string>{}</string>\n",
            peer.display()
        ),
    )
    .unwrap();
    assert_eq!(
        peer_registries(home.path(), scan())
            .unwrap()
            .require_all()
            .unwrap(),
        vec![peer.canonicalize().unwrap().join("config/workspaces.json")]
    );

    let linked = home.path().join("linked");
    std::os::unix::fs::symlink(&peer, &linked).unwrap();
    fs::write(
        &unit,
        format!(
            "<key>LUCIDOS_GATEWAY_DATA</key>\n<string>{}</string>\n",
            linked.display()
        ),
    )
    .unwrap();
    assert_eq!(
        peer_registries(home.path(), scan())
            .unwrap()
            .require_all()
            .unwrap(),
        vec![peer.canonicalize().unwrap().join("config/workspaces.json")]
    );
}

#[test]
fn a_peer_without_a_service_still_counts_when_its_disk_is_gone() {
    let home = tempfile::tempdir().unwrap();
    let app_data = home.path().join("app data");
    let prefix = home.path().join(".lucidos");
    let peer = prefix.join("default");
    fs::create_dir_all(&app_data).unwrap();
    fs::create_dir_all(&prefix).unwrap();
    let roots = lucidos_installs::ScanRoots::under(home.path());
    let registries = || {
        peer_registries(
            &app_data,
            lucidos_installs::scan(&roots, &lucidos_installs::RunningProcess::default()),
        )
    };

    std::os::unix::fs::symlink(home.path().join("unmounted"), &peer).unwrap();
    let found = registries().unwrap();
    assert!(found.present.is_empty());
    assert!(found.require_all().is_err());

    fs::remove_file(&peer).unwrap();
    fs::create_dir(&peer).unwrap();
    fs::write(peer.join("port"), "5300").unwrap();
    std::os::unix::fs::symlink(peer.join("config"), peer.join("config")).unwrap();
    let err = registries().unwrap_err();
    assert!(err.to_string().contains(peer.to_str().unwrap()), "{err}");
}

#[test]
fn purge_leaves_the_registry_and_files_when_ownership_cannot_be_verified() {
    let home = tempfile::tempdir().unwrap();
    let data = home.path().join("gateway");
    let root = lucidos_home::workspaces_dir_in(home.path());
    let own = managed(&data, &root, "demo");
    save(&data, vec![own.clone()]);
    let dir = Path::new(&own.dir);
    fs::write(dir.join(WORKSPACE_MARKER), "invalid proof").unwrap();
    assert!(purge(&data, &root, &[], &FakeEngineControl::default()).is_err());
    assert!(dir.exists());
    let registry = data.join("config/workspaces.json");
    assert!(registry.is_file());
    fs::remove_file(registry).unwrap();
    assert!(purge(&data, &root, &[], &FakeEngineControl::default()).is_err());
    assert!(dir.exists());
}

#[test]
fn purge_refuses_a_live_owner_even_before_it_publishes_its_pid() {
    let home = tempfile::tempdir().unwrap();
    let data = home.path().join("gateway");
    let root = lucidos_home::workspaces_dir_in(home.path());
    let own = managed(&data, &root, "demo");
    save(&data, vec![own.clone()]);
    let dir = Path::new(&own.dir);
    let _owner =
        lucidos_owner_lock::OwnerLock::acquire(&lucidos_owner_lock::engine::lock_path(dir))
            .unwrap();
    assert!(purge(&data, &root, &[], &FakeEngineControl::default())
        .unwrap_err()
        .to_string()
        .contains("running"));
    assert!(dir.exists());
    assert!(data.join("config/workspaces.json").exists());
}

#[test]
fn purge_refuses_an_unpublished_archive_and_accepts_it_after_replay() {
    let home = tempfile::tempdir().unwrap();
    let data = home.path().join("gateway");
    fs::create_dir_all(&data).unwrap();
    let gateway = lucidos_gateway_base::gateway_identity::load_or_create(&data).unwrap();
    let root = prepare_root(&lucidos_home::workspaces_dir_in(home.path()), &data, None).unwrap();
    mark_install(&data).unwrap();
    let mut ws = Workspace::new("demo".into(), "Demo".into(), 5012);
    let directory = AllocatedDirectory::allocate(&root, &ws.id, &BTreeSet::new()).unwrap();
    record_archive_restore(&data, &ws.id, &directory).unwrap();
    let restored = directory.path().join("restored.txt");
    fs::write(&restored, "recovered data").unwrap();
    save(&data, vec![]);
    assert!(purge(&data, &root, &[], &FakeEngineControl::default())
        .unwrap_err()
        .to_string()
        .contains("archive restore"));
    assert!(recover_archive_restore(&data, &root, &Registry::default(), &gateway).is_err());
    assert!(require_unreserved_archive_address(&data, &ws.id, None).is_err());
    assert!(require_unreserved_archive_address(&data, "another", Some(directory.path())).is_err());
    assert_eq!(fs::read_to_string(&restored).unwrap(), "recovered data");
    assert!(data.join("config/workspaces.json").is_file());

    directory.record(&mut ws, &gateway).unwrap();
    save(&data, vec![ws]);
    let registry = Registry::load(&data.join("config/workspaces.json")).unwrap();
    recover_archive_restore(&data, &root, &registry, &gateway).unwrap();
    assert!(restored.is_file());
    purge(&data, &root, &[], &FakeEngineControl::default()).unwrap();
    assert!(!restored.exists());
}

#[test]
fn any_sign_of_an_engine_counts_as_one_that_may_run() {
    use lucidos_owner_lock::{engine, OwnerLock};
    let home = tempfile::tempdir().unwrap();
    let data = home.path().join("gateway");
    let root = lucidos_home::workspaces_dir_in(home.path());
    let own = managed(&data, &root, "demo");
    save(&data, vec![own.clone()]);
    let registered = PathBuf::from(&own.dir);
    let unregistered = data.join("workspaces/left-behind");
    for dir in [&registered, &unregistered] {
        fs::create_dir_all(dir.join(".lucidos")).unwrap();
    }
    assert!(!any_engine_may_run(&data).unwrap());

    fs::write(
        engine::pid_path(&registered),
        std::process::id().to_string(),
    )
    .unwrap();
    assert!(any_engine_may_run(&data).unwrap(), "a lockless live pid");
    fs::remove_file(engine::pid_path(&registered)).unwrap();

    for dir in [&registered, &unregistered] {
        for lock in [engine::lock_path(dir), engine::successor_lock_path(dir)] {
            let held = OwnerLock::acquire(&lock).unwrap();
            assert!(any_engine_may_run(&data).unwrap(), "{}", lock.display());
            drop(held);
            assert!(!any_engine_may_run(&data).unwrap());
        }
    }

    fs::write(data.join("config/workspaces.json"), "not json").unwrap();
    assert!(any_engine_may_run(&data).is_err());
    fs::remove_file(data.join("config/workspaces.json")).unwrap();
    assert!(any_engine_may_run(&data).is_err(), "a lost registry");
}

struct Install {
    _home: tempfile::TempDir,
    data: PathBuf,
    root: PathBuf,
    dir: PathBuf,
}

/// One managed workspace, one emptied-out Trash entry and a `port` file.
fn install() -> Install {
    let home = tempfile::tempdir().unwrap();
    let data = home.path().join("gateway");
    let root = lucidos_home::workspaces_dir_in(home.path());
    let own = managed(&data, &root, "demo");
    let dir = PathBuf::from(&own.dir);
    fs::write(dir.join("notes.txt"), "notes").unwrap();
    fs::write(dir.join(".lucidos/engine.log"), "log").unwrap();
    save(&data, vec![own]);
    fs::write(data.join("port"), "5252").unwrap();
    fs::write(data.join("gateway.log"), "log").unwrap();
    let old = data.join("workspaces/old");
    fs::create_dir_all(&old).unwrap();
    let (mut entry, trashed) = crate::trash::Entry::prepare(
        &data.join("deleted"),
        &Workspace::gateway_provisioned("old".into(), "Old".into(), 5013),
        old,
        |dump| Ok(fs::write(dump, "database")?),
    )
    .unwrap();
    entry.move_folder(&trashed).unwrap();
    entry.phase = crate::trash::Phase::Completed;
    entry.save(&trashed).unwrap();
    Install {
        _home: home,
        data,
        root,
        dir,
    }
}

impl Install {
    fn purge(&self) -> Result<(), BoxError> {
        purge(&self.data, &self.root, &[], &FakeEngineControl::default())
    }

    fn assert_gone(&self) {
        assert!(!self.dir.exists() && !self.data.exists());
    }
}

#[test]
fn purge_accepts_the_empty_remains_of_a_workspace_it_already_deleted() {
    for keep_runtime in [true, false] {
        let install = install();
        fs::remove_dir_all(&install.dir).unwrap();
        fs::create_dir(&install.dir).unwrap();
        if keep_runtime {
            fs::create_dir(install.dir.join(".lucidos")).unwrap();
        }
        install.purge().unwrap();
        install.assert_gone();
    }
}

#[test]
fn purge_deletes_a_workspace_that_holds_a_read_only_folder() {
    use std::os::unix::fs::PermissionsExt;
    let install = install();
    for parent in [&install.dir, &install.data] {
        let locked = parent.join("locked");
        fs::create_dir(&locked).unwrap();
        fs::write(locked.join("file"), "x").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o500)).unwrap();
    }
    install.purge().unwrap();
    install.assert_gone();
}

#[test]
fn purge_names_a_folder_that_has_files_but_no_marker() {
    let install = install();
    fs::remove_file(install.dir.join(WORKSPACE_MARKER)).unwrap();
    let error = install.purge().unwrap_err().to_string();
    assert!(error.contains(install.dir.to_str().unwrap()), "{error}");
    assert!(error.contains("Move or delete"), "{error}");
    assert!(install.dir.join("notes.txt").is_file());
    assert!(install.data.join("config/workspaces.json").is_file());
    fs::remove_dir_all(&install.dir).unwrap();
    install.purge().unwrap();
    install.assert_gone();
}

#[test]
fn a_missing_workspace_list_names_the_folder_and_the_next_step() {
    let install = install();
    fs::remove_file(install.data.join("config/workspaces.json")).unwrap();
    let engines = FakeEngineControl::default();
    for result in [
        install.purge(),
        stop_engines(&install.data, &install.root, &engines),
    ] {
        let error = result.unwrap_err().to_string();
        assert!(error.contains(install.data.to_str().unwrap()), "{error}");
        assert!(error.contains("then run the uninstall again"), "{error}");
    }
    assert!(install.dir.join("notes.txt").is_file());
}

#[test]
fn keeping_data_skips_a_folder_without_a_marker_and_never_signals_it() {
    let install = install();
    let engines = FakeEngineControl::default();
    let stop = || stop_engines(&install.data, &install.root, &engines);
    stop().unwrap();
    assert_eq!(engines.reclaimed.lock().unwrap().len(), 1);
    engines.reclaimed.lock().unwrap().clear();

    fs::write(install.dir.join(WORKSPACE_MARKER), "another owner").unwrap();
    assert!(stop().is_err());
    fs::remove_file(install.dir.join(WORKSPACE_MARKER)).unwrap();
    stop().unwrap();

    let lock = lucidos_owner_lock::engine::lock_path(&install.dir);
    let owner = lucidos_owner_lock::OwnerLock::acquire(&lock).unwrap();
    let error = stop().unwrap_err().to_string();
    assert!(error.contains(install.dir.to_str().unwrap()), "{error}");
    drop(owner);
    assert!(engines.reclaimed.lock().unwrap().is_empty());
    assert!(install.dir.join("notes.txt").is_file());
}

/// Stops before every removal in turn, then once more early in the retry.
#[test]
fn a_purge_stopped_at_any_step_can_be_run_again() {
    for retry_steps in [0, 1, 2] {
        let mut stopped_at = Vec::new();
        for steps in 0.. {
            let install = install();
            STEPS_BEFORE_STOP.set(Some(steps));
            let Err(error) = install.purge() else {
                install.assert_gone();
                break;
            };
            stopped_at.push(error.to_string());
            for _ in 0..2 {
                let others = fs::read_dir(&install.data)
                    .unwrap()
                    .any(|item| item.unwrap().file_name() != "port");
                assert!(install.data.join("port").is_file() || !others, "{error}");
                if install.dir.join("notes.txt").exists() {
                    assert!(install.dir.join(WORKSPACE_MARKER).is_file(), "{error}");
                }
                STEPS_BEFORE_STOP.set(Some(retry_steps));
                if install.data.exists() {
                    let _ = install.purge();
                }
                if !install.data.exists() {
                    break;
                }
            }
            STEPS_BEFORE_STOP.set(None);
            if install.data.exists() {
                install
                    .purge()
                    .unwrap_or_else(|e| panic!("after {error}: {e}"));
            }
            install.assert_gone();
        }
        STEPS_BEFORE_STOP.set(None);
        for name in [
            "managed-workspace",
            INSTALL_MARKER,
            "workspaces.json",
            "deleted",
            "deleted.purging",
            "gateway-identity",
            "port",
        ] {
            assert!(
                stopped_at.iter().any(|at| at.ends_with(name)),
                "{name}: {stopped_at:?}"
            );
        }
    }
}

#[test]
fn a_purge_stopped_inside_a_trash_entry_can_be_run_again() {
    let (install, purging) = (0..)
        .find_map(|steps| {
            let install = install();
            STEPS_BEFORE_STOP.set(Some(steps));
            install.purge().unwrap_err();
            let purging = install.data.join("deleted.purging");
            purging.exists().then_some((install, purging))
        })
        .unwrap();
    STEPS_BEFORE_STOP.set(None);
    let entry = fs::read_dir(&purging)
        .unwrap()
        .map(|item| item.unwrap().path())
        .find(|path| path.join("entry.json").is_file())
        .unwrap();
    fs::remove_file(entry.join("entry.json")).unwrap();
    install.purge().unwrap();
    install.assert_gone();
}

#[test]
fn an_unreadable_trash_entry_is_named_with_the_next_step() {
    let install = install();
    let entry = install.data.join("deleted/workspace-broken");
    fs::create_dir(&entry).unwrap();
    fs::write(entry.join("entry.json"), "{").unwrap();
    let error = install.purge().unwrap_err().to_string();
    assert!(error.contains(entry.to_str().unwrap()), "{error}");
    assert!(error.contains("then run the uninstall again"), "{error}");
    assert!(install.dir.join("notes.txt").is_file());
}

#[test]
fn purge_removes_a_linked_config_folder_but_never_what_it_points_at() {
    let install = install();
    let outside = tempfile::tempdir().unwrap();
    let config = install.data.join("config");
    fs::rename(&config, outside.path().join("config")).unwrap();
    std::os::unix::fs::symlink(outside.path().join("config"), &config).unwrap();
    install.purge().unwrap();
    install.assert_gone();
    assert!(outside.path().join("config/workspaces.json").is_file());
}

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

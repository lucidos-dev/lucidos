use super::disposable::Scope;

#[test]
#[ignore = "subprocess fixture for disposable environment tests"]
fn disposable_environment_fixture() {
    let root = std::env::var_os("TEST_SCOPE_ROOT").unwrap();
    let scope = Scope::create(std::path::Path::new(&root)).unwrap();
    let output = scope
        .command(std::path::Path::new("/usr/bin/env"))
        .output()
        .unwrap();
    assert!(output.status.success());
    let env = String::from_utf8(output.stdout).unwrap();
    assert!(!env.contains("SYNTHETIC_CREDENTIAL="));
    assert_eq!(
        env.lines().any(|line| line == "LUCIDOS_AGENT_SANDBOXED=1"),
        std::env::var("LUCIDOS_AGENT_SANDBOXED").as_deref() == Ok("1")
    );
    assert!(!env.lines().any(|line| line == "LUCIDOS_AGENT_SANDBOXED=0"));
}

#[test]
fn disposable_commands_preserve_only_a_supplied_canonical_sandbox_marker() {
    for marker in [None, Some("1"), Some("0")] {
        let parent = tempfile::tempdir().unwrap();
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .env_clear()
            .args([
                "--ignored",
                "--exact",
                "disposable_tests::disposable_environment_fixture",
            ])
            .env("TEST_SCOPE_ROOT", parent.path().join("run"))
            .env("SYNTHETIC_CREDENTIAL", "fixture-secret");
        if let Some(marker) = marker {
            command.env("LUCIDOS_AGENT_SANDBOXED", marker);
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{marker:?}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
}

#[test]
fn disposable_children_use_the_scope_private_file_key_store() {
    let parent = tempfile::tempdir().unwrap();
    let scope = Scope::create(&parent.path().join("run")).unwrap();
    let command = scope.command(std::path::Path::new("/usr/bin/env"));
    let env: std::collections::HashMap<_, _> = command.get_envs().collect();
    assert_eq!(
        env.get(std::ffi::OsStr::new("LUCIDOS_SECRET_KEY_STORE")),
        Some(&Some(std::ffi::OsStr::new("file")))
    );
    assert_eq!(
        env.get(std::ffi::OsStr::new("LUCIDOS_PRIVATE_DIR")),
        Some(&Some(scope.private_dir().as_os_str()))
    );
}

#[test]
fn disposable_scope_requires_a_new_root() {
    let parent = tempfile::tempdir().unwrap();
    assert!(Scope::create(parent.path()).is_err());
    let root = parent.path().join("run");
    let scope = Scope::create(&root).unwrap();
    assert_eq!(scope.root(), root.canonicalize().unwrap());
    assert!(Scope::create(&root).is_err());
    scope.claim_supervisor().unwrap();
    assert!(scope.claim_supervisor().is_err());
    scope.claim_gateway().unwrap();
    assert!(scope.claim_gateway().is_err(), "a scope cannot be adopted");
}

#[test]
fn disposable_scope_rejects_symlinked_storage_and_external_workspaces() {
    let parent = tempfile::tempdir().unwrap();
    let scope = Scope::create(&parent.path().join("run")).unwrap();
    let workspaces = scope.workspaces();
    assert_eq!(workspaces.parent(), Some(scope.root()));
    assert!(workspaces.is_dir());
    let workspace = workspaces.join("smoke");
    assert!(scope.validate_workspace(&workspace).is_ok());
    std::fs::create_dir_all(&workspace).unwrap();
    assert!(scope.validate_workspace(&workspace).is_ok());
    assert!(scope.validate_workspace(parent.path()).is_err());
    assert!(scope
        .validate_workspace(
            &scope
                .app_data()
                .join(crate::WORKSPACES_DIR_NAME)
                .join("smoke")
        )
        .is_err());
    std::os::unix::fs::symlink(parent.path(), workspaces.join("escape")).unwrap();
    assert!(scope
        .validate_workspace(&workspaces.join("escape"))
        .is_err());
    std::fs::remove_dir(scope.private_dir()).unwrap();
    std::os::unix::fs::symlink(parent.path(), scope.private_dir()).unwrap();
    assert!(scope.claim_gateway().is_err());
}

#[test]
fn disposable_scope_never_reuses_existing_storage() {
    let parent = tempfile::tempdir().unwrap();
    let scope = Scope::create(&parent.path().join("run")).unwrap();
    scope.claim_supervisor().unwrap();
    let workspace = scope.workspaces().join("smoke");
    std::fs::create_dir(&workspace).unwrap();
    assert!(scope.claim_gateway().is_err());
    std::fs::remove_dir(workspace).unwrap();
    std::fs::write(scope.app_data().join("workspaces.json"), "{}").unwrap();
    assert!(scope.claim_gateway().is_err());
}

fn released_scope(parent: &std::path::Path, name: &str) -> Scope {
    let scope = Scope::create(&parent.join(name)).unwrap();
    scope.claim_supervisor().unwrap();
    scope.claim_gateway().unwrap();
    std::fs::write(scope.app_data().join("workspaces.json"), "{}").unwrap();
    scope.release().unwrap();
    scope
}

#[test]
fn a_released_scope_resumes_once_and_cycles_again_after_the_next_release() {
    let parent = tempfile::tempdir().unwrap();
    let scope = released_scope(parent.path(), "run");
    assert!(
        scope.claim_resumed_gateway().is_err(),
        "release not consumed"
    );
    scope.resume_supervisor().unwrap();
    assert!(scope.resume_supervisor().is_err(), "release consumed twice");
    assert!(
        scope.claim_gateway().is_err(),
        "populated scope claimed fresh"
    );
    scope.claim_resumed_gateway().unwrap();
    assert!(scope.claim_resumed_gateway().is_err(), "second gateway");
    scope.release().unwrap();
    assert!(scope.release().is_err(), "released twice");
    assert!(
        scope.claim_resumed_gateway().is_err(),
        "resume after release"
    );
    scope.resume_supervisor().unwrap();
    scope.claim_resumed_gateway().unwrap();
}

#[test]
fn only_one_concurrent_resumer_wins() {
    let parent = tempfile::tempdir().unwrap();
    let scope = released_scope(parent.path(), "run");
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
    let winners = (0..8)
        .map(|_| {
            let (scope, barrier) = (scope.clone(), barrier.clone());
            std::thread::spawn(move || {
                barrier.wait();
                scope.resume_supervisor().is_ok()
            })
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .filter(|won| *won)
        .count();
    assert_eq!(winners, 1);
}

#[test]
fn a_scope_without_a_valid_release_is_never_resumed() {
    let parent = tempfile::tempdir().unwrap();
    let live = Scope::create(&parent.path().join("live")).unwrap();
    live.claim_supervisor().unwrap();
    live.claim_gateway().unwrap();
    assert!(live.resume_supervisor().is_err(), "live or crashed scope");

    let foreign = released_scope(parent.path(), "foreign");
    std::fs::write(foreign.root().join("released"), "1").unwrap();
    assert!(foreign.resume_supervisor().is_err(), "another supervisor");

    let unmarked = released_scope(parent.path(), "unmarked");
    std::fs::remove_file(unmarked.root().join("scope")).unwrap();
    assert!(
        Scope::open(unmarked.root()).is_err(),
        "missing scope marker"
    );

    let linked = released_scope(parent.path(), "linked");
    std::fs::remove_dir(linked.private_dir()).unwrap();
    std::os::unix::fs::symlink(parent.path(), linked.private_dir()).unwrap();
    assert!(linked.resume_supervisor().is_err(), "symlinked storage");

    let marker = released_scope(parent.path(), "marker");
    let release = marker.root().join("released");
    std::fs::rename(&release, marker.root().join("elsewhere")).unwrap();
    std::os::unix::fs::symlink(marker.root().join("elsewhere"), &release).unwrap();
    assert!(marker.resume_supervisor().is_err(), "symlinked release");
}

#[test]
fn only_the_owning_supervisor_releases() {
    let parent = tempfile::tempdir().unwrap();
    let scope = Scope::create(&parent.path().join("run")).unwrap();
    assert!(scope.release().is_err(), "no supervisor");
    std::fs::write(scope.root().join("supervisor.pid"), "1").unwrap();
    assert!(scope.release().is_err(), "another supervisor");
}

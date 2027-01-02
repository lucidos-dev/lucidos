use super::*;
#[cfg(unix)]
use crate::core::git::test_support::enforced_for;
use crate::test_support::{setup_test_db, teardown_test_db, MockEventEmitter};

#[test]
fn apparmor_profile_only_wildcards_protected_published_layouts() {
    let stores = Path::new("/opt/protected/source-builds");
    let store = stores.join("checkout-key");
    let first = store.join("tree/.launch/release/plain/lucidos-engine");
    let next_store = stores.join("another-checkout");
    let next = next_store.join("tree/.launch/debug/another-variant/lucidos-engine");
    let protected = |dir: &Path| dir == stores || dir == Path::new("/custom/prefix/runtime");
    let profile = apparmor::profile_for(&first, Some(&store), protected).unwrap();
    assert!(profile
        .text
        .contains("/opt/protected/source-builds/*/tree/.launch/*/*/lucidos-engine"));
    assert_eq!(
        profile,
        apparmor::profile_for(&next, Some(&next_store), protected).unwrap()
    );

    let release =
        Path::new("/custom/prefix/runtime/lucidos-1.2.3-x86_64-unknown-linux-gnu/lucidos-engine");
    let updated =
        Path::new("/custom/prefix/runtime/lucidos-1.2.4-x86_64-unknown-linux-gnu/lucidos-engine");
    let profile = apparmor::profile_for(release, None, protected).unwrap();
    assert!(profile
        .text
        .contains("/custom/prefix/runtime/lucidos-*/lucidos-engine"));
    assert_eq!(
        profile,
        apparmor::profile_for(updated, None, protected).unwrap()
    );

    let worktree = Path::new("/workspace/.lucidos/worktrees/example/runtime/lucidos-1.2.3-x86_64-unknown-linux-gnu/lucidos-engine");
    let staged = store.join("tree/.launch/release/plain/staged/lucidos-engine");
    for (exact, recognized_store) in [
        (worktree, None),
        (staged.as_path(), Some(store.as_path())),
        (first.as_path(), None),
        (release, None),
    ] {
        let profile = apparmor::profile_for(exact, recognized_store, |dir| {
            dir != Path::new("/custom/prefix/runtime")
        })
        .unwrap();
        assert!(
            profile.text.contains(&format!("\"{}\"", exact.display())),
            "{profile:?}"
        );
    }
}

#[test]
fn apparmor_profile_quotes_literal_paths_without_expanding_variables() {
    use std::os::unix::ffi::OsStrExt;

    let path = Path::new(r#"/opt/a "quote" \x2a @{HOME} * ? [ ] {a,b} #/lucidos-engine"#);
    let profile = apparmor::profile_for(path, None, |_| true).unwrap();
    let name = &profile.filename;
    assert!(name.starts_with("lucidos-engine-source-"));
    assert_eq!(
        profile.text,
        format!(
            r#"abi <abi/4.0>,
include <tunables/global>
profile {name} "/opt/a \"quote\" \\\\x2a [@]\{{HOME\}} \* \? \[ \] \{{a,b\}} #/lucidos-engine" flags=(unconfined) {{
  userns,
}}
"#
        )
    );
    for invalid in [
        b"/opt/n\new/lucidos-engine".as_slice(),
        b"/opt/\xff/lucidos-engine",
    ] {
        assert!(
            apparmor::profile_for(Path::new(OsStr::from_bytes(invalid)), None, |_| true).is_none()
        );
    }
}

#[tokio::test]
async fn apparmor_notice_remembers_patterns_across_processes_and_respects_exclusions() {
    use lucidos_agent_sandbox::MountStep;

    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    let advice = |path| {
        apparmor::AppArmorAdvice::for_executable(
            MountNamespaceCause::AppArmorMissingProfile,
            Some(Path::new(path)),
        )
    };
    let first = || async { Ok(advice("/opt/old/lucidos-engine")) };
    let second = || async { Ok(advice("/opt/new/lucidos-engine")) };
    let process = tokio::sync::OnceCell::new();
    let failure = apparmor::notify(
        &process,
        &pool,
        &bus,
        &SandboxStatus::Enforced,
        false,
        || async { Err(std::io::Error::other("probe did not finish").into()) },
    )
    .await;
    assert!(failure.is_err());
    assert!(process.get().is_none());
    apparmor::notify(
        &process,
        &pool,
        &bus,
        &SandboxStatus::Enforced,
        false,
        first,
    )
    .await
    .unwrap();
    apparmor::notify(
        &process,
        &pool,
        &bus,
        &SandboxStatus::Enforced,
        false,
        || async { panic!("a completed probe was repeated") },
    )
    .await
    .unwrap();
    let fresh_bus = MockEventEmitter::with_pool(pool.clone());
    apparmor::notify(
        &tokio::sync::OnceCell::new(),
        &pool,
        &fresh_bus,
        &SandboxStatus::Enforced,
        false,
        first,
    )
    .await
    .unwrap();
    apparmor::notify(
        &tokio::sync::OnceCell::new(),
        &pool,
        &fresh_bus,
        &SandboxStatus::Enforced,
        false,
        second,
    )
    .await
    .unwrap();
    for (status, marked) in [
        (SandboxStatus::OwnerOptedOut, false),
        (SandboxStatus::Inherited, false),
        (SandboxStatus::Enforced, true),
    ] {
        apparmor::notify(
            &tokio::sync::OnceCell::new(),
            &pool,
            &fresh_bus,
            &status,
            marked,
            || async { panic!("excluded mode probed AppArmor") },
        )
        .await
        .unwrap();
    }
    let named = || async {
        Ok(apparmor::AppArmorAdvice::for_executable(
            MountNamespaceCause::AppArmorProfile {
                profile: "unprivileged_userns".into(),
                step: MountStep::Setgroups,
                starting_profile: Some("restrict-engine".into()),
            },
            Some(Path::new("/opt/new/lucidos-engine")),
        ))
    };
    let wire = serde_json::to_value(named().await.unwrap().unwrap()).unwrap();
    assert_eq!(wire["kind"], "profile-denied");
    assert_eq!(wire["profile"], "unprivileged_userns");
    assert_eq!(wire["starting_profile"], "restrict-engine");
    apparmor::notify(
        &tokio::sync::OnceCell::new(),
        &pool,
        &fresh_bus,
        &SandboxStatus::Enforced,
        false,
        named,
    )
    .await
    .unwrap();
    let notices: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT payload->'data' FROM events WHERE event_type = 'NotificationCreated' ORDER BY sequence",
    ).fetch_all(&pool).await.unwrap();
    assert_eq!(notices.len(), 3);
    for notice in &notices {
        assert_eq!(notice["title"], "AppArmor blocks part of the agent sandbox");
        assert_eq!(
            notice["tap"],
            serde_json::to_value(
                crate::engine::thread_events::notification::SettingsPage::PERMISSIONS.tap()
            )
            .unwrap()
        );
    }
    assert_eq!(bus.emitted().len(), 1);
    assert_eq!(fresh_bus.emitted().len(), 2);
    teardown_test_db(&db).await;
}

#[cfg(target_os = "linux")]
#[test]
fn preparing_home_creates_the_default_e2e_root() {
    let home = tempfile::tempdir().unwrap();
    prepare_home_in(home.path());
    assert!(lucidos_home::path_in(home.path())
        .join(lucidos_home::E2E_ROOT_DIR_NAME)
        .is_dir());
    assert!(home.path().join(".local/state").is_dir());
    assert!(!home.path().join(".ssh").exists());

    let hosts = home.path().join(".ssh/known_hosts");
    std::fs::create_dir(home.path().join(".ssh")).unwrap();
    prepare_home_in(home.path());
    assert_eq!(std::fs::read(&hosts).unwrap(), b"");
    std::fs::write(&hosts, "a host").unwrap();
    prepare_home_in(home.path());
    assert_eq!(std::fs::read(&hosts).unwrap(), b"a host");
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn only_the_shared_policy_places_folders() {
    let places = |sandbox: &Sandbox| matches!(&sandbox.0, Mode::Enforced { placement, .. } if placement.is_some());
    let plain = Sandbox::enforced_for_test(Policy::default());
    assert!(!places(&plain));
    let shared = plain.placing_folders();
    assert!(places(&shared));
    let dir = tempfile::tempdir().unwrap();
    assert!(places(&shared.opening_read_only(dir.path())));
    assert!(places(&shared.opening_writable(dir.path())));
    let roots = [dir.path().to_path_buf()];
    let narrower = [
        shared.for_hook_choices_with_probe(Ok(())).unwrap(),
        shared.writes_only_under(&roots),
        shared.for_setup_under(&roots),
        shared.with_trigger_write_scope(dir.path(), &[], true),
        shared.with_trigger_write_scope(dir.path(), &[], false),
        shared.for_review_with_probe(&dir, Ok(())).unwrap(),
    ];
    for sandbox in narrower {
        assert!(!places(&sandbox), "{sandbox:?}");
    }
    assert!(!Sandbox::inherited().placing_folders().is_enforced());
}

#[test]
fn a_machine_without_a_sandbox_still_reads_the_login_shell() {
    let machine = Availability::Unavailable("no Landlock in this kernel".into());
    let command = login_shell_command_on(&machine, Path::new("/bin/sh")).unwrap();
    assert_eq!(command.get_program(), "/bin/sh");
    assert_eq!(command.get_args().count(), 0);
}

#[test]
fn a_replaceable_program_never_starts_where_nothing_confines_it() {
    let planted = Path::new("/home/u/.local/bin/git");
    let error = replaceable_program_command_on(unavailable(), planted).unwrap_err();
    assert!(error.to_string().contains("no Landlock"), "{error}");
}

#[tokio::test]
async fn the_login_shell_starts_git_with_auto_maintenance_off() {
    let dir = tempfile::tempdir().unwrap();
    let machine = Availability::Unavailable("no Landlock in this kernel".into());
    for (key, value) in crate::core::git::AUTO_MAINTENANCE_OFF {
        let mut command = login_shell_command_on(&machine, Path::new("/bin/sh")).unwrap();
        command
            .args(["-c", &format!("git config --get {key}")])
            .current_dir(dir.path());
        let output = tokio::process::Command::from(command).output();
        assert_eq!(git_value(output.await).await, value, "{key}");
    }
}

fn unavailable() -> Machine {
    Machine::Unavailable("no Landlock in this kernel".to_string())
}

#[test]
fn refusal_names_the_positive_control_and_stored_opt_out() {
    let message = refusal("no sandbox available");
    assert!(message.contains("turns off Settings → Permissions → Agent sandbox → Sandbox agents"));
    assert!(message.contains("agents_unsandboxed=true"));
}

#[test]
fn the_owner_preference_wins_over_the_probe() {
    let cases = [
        (Machine::Available, false, SandboxStatus::Enforced),
        (Machine::Available, true, SandboxStatus::OwnerOptedOut),
        (Machine::Inherited, false, SandboxStatus::Inherited),
        (unavailable(), true, SandboxStatus::OwnerOptedOut),
        (
            unavailable(),
            false,
            SandboxStatus::Unavailable {
                reason: "no Landlock in this kernel".to_string(),
            },
        ),
    ];
    for (machine, opted_out, expected) in cases {
        assert_eq!(status_from(&machine, opted_out), expected);
    }
}

#[test]
fn a_failed_probe_under_the_marker_is_an_inherited_sandbox() {
    let failed = || Availability::Unavailable("sandbox_apply: Operation not permitted".into());
    assert_eq!(machine_from(failed(), true), Machine::Inherited);
    assert!(matches!(
        machine_from(failed(), false),
        Machine::Unavailable(_)
    ));
    assert_eq!(
        machine_from(Availability::Available, true),
        Machine::Available
    );
}

#[test]
fn the_policy_hides_secrets_and_protects_every_workspace() {
    let scratch = tempfile::tempdir().unwrap();
    let home = scratch.path().join(".lucidos");
    let data = home.join("gateway");
    let legacy = data.join("workspaces/ws-1");
    let listed = home.join("workspaces/ws-2");
    let own = scratch.path().join("elsewhere/dev");
    std::fs::create_dir_all(&legacy).unwrap();
    let policy = policy_from(&PolicyInputs {
        lucidos_home: Some(home.clone()),
        data_dirs: vec![data.clone()],
        workspaces: vec![own.clone(), listed.clone()],
    });
    for hidden in [
        home.join("private"),
        home.join("pi/profiles"),
        home.join("copilot/profiles"),
        home.join("local-token"),
        home.join("network.toml"),
        home.join(".local-token.lock"),
        data.clone(),
    ] {
        assert!(policy.hidden.contains(&hidden), "{hidden:?}: {policy:?}");
    }
    assert!(policy.open_within_hidden.is_empty());
    assert!(policy.hides(&legacy));
    let registry = data.join("config/workspaces.json");
    let trash = data.join("deleted");
    std::fs::create_dir_all(registry.parent().unwrap()).unwrap();
    std::fs::write(&registry, "{}").unwrap();
    std::fs::create_dir_all(&trash).unwrap();
    for hidden in [&registry, &trash] {
        assert!(policy.hides(hidden), "{hidden:?}: {policy:?}");
    }
    assert!(!policy.hides(&listed));
    for agent in ["pi", "claude-code", "codex", "copilot"] {
        assert!(policy.read_only.contains(&home.join(agent)));
    }
    assert!(AGENT_WRITABLE_SUBPATHS.contains(&crate::paths::COPILOT_SESSIONS_SUBPATH));
    for ws in [&own, &listed] {
        assert!(policy.read_only.contains(&ws.join(".lucidos")));
        for writable in AGENT_WRITABLE_SUBPATHS {
            assert!(policy
                .writable_within_read_only
                .contains(&ws.join(writable)));
        }
    }
}

fn legacy_policy_fixture(top: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let data = top.join("gateway");
    let mine = data.join("workspaces/mine");
    let neighbor = data.join("workspaces/neighbor");
    for ws in [&mine, &neighbor] {
        std::fs::create_dir_all(ws.join(crate::paths::WORKTREES_SUBPATH)).unwrap();
        std::fs::write(ws.join("notes.txt"), "notes").unwrap();
    }
    std::fs::create_dir(data.join("config")).unwrap();
    std::fs::write(
        data.join("config/workspaces.json"),
        r#"{"workspaces":[{"id":"mine","dir":"workspaces/mine"},{"id":"neighbor","dir":"workspaces/neighbor"}]}"#,
    )
    .unwrap();
    (data, mine, neighbor)
}

#[test]
fn compatibility_requires_the_registered_physical_active_workspace() {
    let scratch = tempfile::tempdir().unwrap();
    let (data, own, neighbor) = legacy_policy_fixture(scratch.path());
    let policy = topology_policy(std::slice::from_ref(&data), &own);
    assert_eq!(policy.open_within_hidden, vec![own.clone()]);
    assert!(!policy.hides(&own.join("notes.txt")));
    for path in [&data, &data.join("workspaces"), &neighbor] {
        assert!(policy.hides(path), "{}", path.display());
    }
    let unrelated = scratch.path().join("unrelated");
    std::fs::create_dir_all(unrelated.join(".lucidos")).unwrap();
    assert!(topology_policy(std::slice::from_ref(&data), &unrelated)
        .open_within_hidden
        .is_empty());
    std::fs::rename(&own, scratch.path().join("old")).unwrap();
    std::os::unix::fs::symlink(&unrelated, &own).unwrap();
    assert!(topology_policy(&[data], &own).open_within_hidden.is_empty());
}

#[test]
fn legacy_workspace_file_tools_respect_the_exact_compatibility_boundary() {
    const CHILD: &str = "LUCIDOS_TEST_LEGACY_FILE_TOOLS";
    if let Some(home) = std::env::var_os(CHILD) {
        let (data, own, neighbor) = legacy_policy_fixture(Path::new(&home));
        let owner_only = own.join("owner-only");
        std::fs::create_dir(&owner_only).unwrap();
        lucidos_home::private::replace_paths(
            &lucidos_home::private::workspace_paths_file(&own),
            &[],
            std::slice::from_ref(&owner_only),
        )
        .unwrap();
        let alias = own.join("neighbor-link");
        std::os::unix::fs::symlink(&neighbor, &alias).unwrap();
        let protected = own.join(".lucidos/command-permissions.json");
        std::fs::write(&protected, "{}").unwrap();
        let worktrees = own.join(crate::paths::WORKTREES_SUBPATH);
        std::fs::create_dir_all(&worktrees).unwrap();
        let grant_alias = worktrees.join("grant-link");
        std::os::unix::fs::symlink(&protected, &grant_alias).unwrap();

        let check = private_file_check(&own);
        let access = FileAccessCheck::for_workspace(&own);
        let write_check = |path: &Path| access.check_write(path);
        assert!(check(&own.join("notes.txt")).is_ok());
        assert!(check(&own.join("future.txt")).is_ok());
        assert!(check(&protected).is_ok());
        assert!(write_check(&own.join("notes.txt")).is_ok());
        assert!(write_check(&worktrees.join("branch/notes.txt")).is_err());
        assert!(write_check(&protected).is_err());
        assert!(write_check(&grant_alias).is_err());
        for path in [
            owner_only.join("future.txt"),
            data.join("config/workspaces.json"),
            neighbor.join("notes.txt"),
            alias.join("notes.txt"),
        ] {
            assert!(check(&path).is_err(), "{}", path.display());
            assert!(write_check(&path).is_err(), "{}", path.display());
        }
        return;
    }

    let home = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .env_clear()
        .env("HOME", home.path())
        .env(lucidos_home::GATEWAY_DATA_ENV, home.path().join("gateway"))
        .env(CHILD, home.path())
        .args([
            "--exact",
            "core::agent_sandbox::tests::legacy_workspace_file_tools_respect_the_exact_compatibility_boundary",
        ])
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && log.contains("1 passed"), "{log}");
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn legacy_policy_confines_an_agent_to_its_own_private_workspace() {
    if let Availability::Unavailable(why) = lucidos_agent_sandbox::probe() {
        panic!("the real sandbox is unavailable: {why}");
    }
    let scratch = tempfile::tempdir().unwrap();
    let (data, own, neighbor) = legacy_policy_fixture(scratch.path());
    let worktrees = own.join(crate::paths::WORKTREES_SUBPATH);
    let worktree = worktrees.join("mine");
    std::fs::create_dir_all(&worktree).unwrap();
    let policy = topology_policy(std::slice::from_ref(&data), &own).open_writable(&worktree);
    // INVARIANT: Landlock shows a hidden entry's name in its parent, never its contents.
    let output = lucidos_agent_sandbox::command("/bin/sh", &policy)
        .unwrap()
        .args([
            "-c",
            r#"
            cat "$1/../../../notes.txt" &&
            touch "$1/new" &&
            ! touch "$1/../new" &&
            ! touch "$1/../../protected" &&
            { [ "$(uname)" = Linux ] || ! ls "$2/workspaces"; } &&
            ! cat "$2/config/workspaces.json" &&
            ! cat "$3/notes.txt"
        "#,
            "sh",
        ])
        .args([&worktree, &data, &neighbor])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(worktree.join("new").is_file() && !worktrees.join("new").exists());
    assert!(!own.join(".lucidos/protected").exists());
}

#[test]
fn caches_agents_use_stay_open() {
    let home = PathBuf::from("/h/.lucidos");
    let policy = policy_from(&PolicyInputs {
        lucidos_home: Some(home.clone()),
        data_dirs: vec![],
        workspaces: vec![],
    });
    for open in ["venvs", "knowhow", "build-slots", "tmp"] {
        assert!(!policy.hidden.iter().any(|h| home.join(open).starts_with(h)));
    }
}

#[tokio::test]
async fn an_unsandboxable_machine_refuses_and_tells_the_owner_once() {
    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    let workspace = tempfile::tempdir().unwrap();
    for _ in 0..2 {
        let refused = resolve_under(&pool, Some(&bus), &unavailable(), workspace.path())
            .await
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains(prefs::AGENTS_UNSANDBOXED.spec.key),
            "{refused}"
        );
        assert!(refused.contains("no Landlock in this kernel"), "{refused}");
        assert!(
            refused.contains("knowhow system-knowhow/agent-sandbox"),
            "{refused}"
        );
    }
    let notices: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE event_type = 'NotificationCreated'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(notices, 1);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_opted_out_owner_runs_the_program_bare() {
    let (pool, db) = setup_test_db().await;
    sqlx::query("INSERT INTO preferences (key, value) VALUES ($1, 'true')")
        .bind(prefs::AGENTS_UNSANDBOXED.spec.key)
        .execute(&pool)
        .await
        .unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let mut cmd = resolve_under(&pool, None, &unavailable(), workspace.path())
        .await
        .unwrap()
        .command("true")
        .unwrap();
    assert_eq!(cmd.as_std().get_program(), "true");
    assert!(
        !cmd.as_std().get_envs().any(|(key, _)| key == SANDBOXED_ENV),
        "an unsandboxed child must not claim a sandbox"
    );
    assert!(cmd.status().await.unwrap().success());
    teardown_test_db(&db).await;
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn an_enforced_spawn_cannot_create_a_legacy_grant_file() {
    let workspace = tempfile::tempdir().unwrap();
    let grants = workspace.path().join(".lucidos/cc-allowed-tools");
    std::fs::create_dir_all(grants.parent().unwrap()).unwrap();
    let mut cmd = enforced_for(workspace.path()).command("/bin/sh").unwrap();
    let status = cmd
        .arg("-c")
        .arg(format!("echo Bash >> '{}'", grants.display()))
        .status()
        .await
        .unwrap();
    assert!(!status.success());
    assert!(!grants.exists());
}

#[tokio::test]
async fn an_inherited_sandbox_spawns_bare_and_passes_the_marker_on() {
    let (pool, db) = setup_test_db().await;
    let workspace = tempfile::tempdir().unwrap();
    let sandbox = resolve_under(&pool, None, &Machine::Inherited, workspace.path())
        .await
        .unwrap();
    assert!(sandbox.is_active() && !sandbox.is_enforced());
    let cmd = sandbox.command("true").unwrap();
    assert_eq!(cmd.as_std().get_program(), "true");
    assert!(cmd
        .as_std()
        .get_envs()
        .any(|(key, value)| key == SANDBOXED_ENV && value.is_some()));
    teardown_test_db(&db).await;
}

fn permission(action: &str, ended: bool) -> PermissionRow {
    PermissionRow {
        permission_id: uuid::Uuid::new_v4(),
        action: action.to_string(),
        breadth: None,
        lifetime: "standing".to_string(),
        holder_kind: "workspace".to_string(),
        holder_id: None,
        granted_in_thread_id: Some(uuid::Uuid::new_v4()),
        granted_at: chrono::Utc::now(),
        ended_at: ended.then(chrono::Utc::now),
        end_reason: ended.then(|| "revoked".to_string()),
        pattern: None,
        source: crate::core::grants::GrantSource::Card.wire().to_string(),
        legacy_unmapped: false,
    }
}

#[test]
fn only_a_live_confinement_permission_runs_bare() {
    let sandbox = Sandbox::outside_for_confinement(&permission("run-confinement-tests", false))
        .expect("a live confinement permission builds it");
    assert!(!sandbox.is_active() && !sandbox.is_enforced());
    let cmd = sandbox.command("true").unwrap();
    assert_eq!(cmd.as_std().get_program(), "true");
    assert!(!cmd.as_std().get_envs().any(|(key, _)| key == SANDBOXED_ENV));

    assert!(Sandbox::outside_for_confinement(&permission("run-confinement-tests", true)).is_none());
    assert!(Sandbox::outside_for_confinement(&permission("run-command", false)).is_none());
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn a_confined_spawn_writes_only_under_its_roots() {
    let workspace = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    let root = workspace.path().join(".lucidos/worktrees/t1");
    std::fs::create_dir_all(&root).unwrap();
    let sandbox = enforced_for(workspace.path())
        .for_worktree(workspace.path(), &root)
        .writes_only_under(std::slice::from_ref(&root));
    assert_eq!(sandbox.compile_cache(), AgentSandbox::WritesConfined);
    let write = |dir: &Path| {
        let mut cmd = sandbox.command("/bin/sh").unwrap();
        cmd.arg("-c")
            .arg(format!("echo x > '{}'", dir.join("f").display()));
        cmd
    };
    let allowed = write(&root).output().await.unwrap();
    assert!(allowed.status.success(), "allowed write: {allowed:?}");
    let refused = write(outside.path()).output().await.unwrap();
    assert!(!refused.status.success(), "outside write: {refused:?}");
    assert!(!outside.path().join("f").exists());
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn setup_replaces_the_write_scope_and_keeps_every_other_rule() {
    let scratch = tempfile::tempdir().unwrap();
    let top = scratch.path().canonicalize().unwrap();
    let (runtime, hidden, private) = (top.join("runtime"), top.join("hidden"), top.join("key"));
    let caller = Sandbox::enforced_for_test(Policy {
        hidden: vec![hidden.clone()],
        private: vec![private.clone()],
        write_scope: Some(vec!["/dev".into()]),
        ..Policy::default()
    });
    let roots = std::slice::from_ref(&runtime);
    let venv = runtime.join("python/venv");

    let narrowed = caller.writes_only_under(roots).policy_for_execution(&top);
    assert!(narrowed.path_is_read_only(&venv));

    let setup = caller.for_setup_under(roots);
    assert_eq!(setup.compile_cache(), AgentSandbox::WritesConfined);
    let setup = setup.policy_for_execution(&top);
    assert!(!setup.path_is_read_only(&venv));
    assert!(setup.path_is_read_only(Path::new("/workspaces/example/data")));
    assert!(setup.path_is_hidden(&hidden) && setup.path_is_hidden(&private));

    for bare in [Sandbox::inherited(), Sandbox::unsandboxed()] {
        assert_eq!(bare.for_setup_under(roots).mode(), bare.mode());
    }
}

#[cfg(target_os = "macos")]
#[test]
fn the_ps_shim_is_an_executable_the_engine_rewrites_when_the_cli_moves() {
    use std::os::unix::fs::PermissionsExt;
    let workspace = tempfile::tempdir().unwrap();
    let cli = tempfile::tempdir().unwrap();
    std::fs::write(cli.path().join(super::LUCIDOS_BIN_NAME), "").unwrap();

    let dir = ps_shim_dir_if(true, workspace.path(), Some(cli.path())).expect("a shim dir");
    assert_eq!(dir, workspace.path().join(PS_SHIM_SUBPATH));
    let shim = dir.join("ps");
    let mode = std::fs::metadata(&shim).unwrap().permissions().mode();
    assert_eq!(mode & 0o111, 0o111);
    assert!(std::fs::read_to_string(&shim)
        .unwrap()
        .contains(&cli.path().display().to_string()));

    let moved = tempfile::tempdir().unwrap();
    std::fs::write(moved.path().join(super::LUCIDOS_BIN_NAME), "").unwrap();
    ps_shim_dir_if(true, workspace.path(), Some(moved.path())).expect("a shim dir");
    assert!(std::fs::read_to_string(&shim)
        .unwrap()
        .contains(&moved.path().display().to_string()));
}

#[test]
fn no_cli_or_no_sandbox_leaves_no_ps_shim() {
    let workspace = tempfile::tempdir().unwrap();
    let cli = tempfile::tempdir().unwrap();
    assert_eq!(ps_shim_dir_if(true, workspace.path(), None), None);
    assert_eq!(
        ps_shim_dir_if(true, workspace.path(), Some(cli.path())),
        None,
        "a CLI dir without the binary"
    );
    assert_eq!(
        ps_shim_dir_if(false, workspace.path(), Some(cli.path())),
        None
    );
    assert!(!workspace.path().join(PS_SHIM_SUBPATH).exists());
}

#[test]
fn the_ps_shim_dir_is_read_only_to_agents() {
    let ws = PathBuf::from("/w/dev");
    let policy = policy_from(&PolicyInputs {
        lucidos_home: None,
        data_dirs: vec![],
        workspaces: vec![ws.clone()],
    });
    let shim_dir = ws.join(PS_SHIM_SUBPATH);
    assert!(shim_dir.starts_with(ws.join(".lucidos")));
    assert!(!AGENT_WRITABLE_SUBPATHS.contains(&PS_SHIM_SUBPATH));
    assert!(!policy
        .writable_within_read_only
        .iter()
        .any(|writable| shim_dir.starts_with(writable) || writable.starts_with(&shim_dir)));
}

#[test]
fn resolved_modes_have_stable_wire_values() {
    let cases = [
        (
            Mode::Enforced {
                policy: Arc::new(Policy::default()),
                writes: WriteBoundary::Standard,
                placement: None,
                docker: None,
            },
            "enforced",
        ),
        (Mode::Inherited, "inherited"),
        (Mode::OwnerOptedOut, "owner-opted-out"),
        (Mode::PermittedOutside, "permitted-outside"),
    ];
    for (mode, expected) in cases {
        let sandbox = Sandbox(mode);
        let wire = serde_json::to_value(sandbox.mode()).unwrap();
        assert_eq!(wire, expected);
        assert_eq!(
            serde_json::from_value::<SandboxMode>(wire).unwrap(),
            sandbox.mode()
        );
    }
}

#[test]
fn legacy_session_started_has_no_sandbox_record() {
    use crate::engine::thread_events::ThreadEvent;
    let event: ThreadEvent = serde_json::from_value(serde_json::json!({
        "type": "SessionStarted", "session_id": "legacy"
    }))
    .unwrap();
    assert!(matches!(
        event,
        ThreadEvent::SessionStarted { sandbox: None, .. }
    ));
    assert!(serde_json::to_value(event)
        .unwrap()
        .get("sandbox")
        .is_none());
}

#[test]
fn the_database_socket_follows_the_agent_url_and_ignores_tcp() {
    let url = "postgres:///workspace?host=%2Fprivate%2Frun%2Fpg&port=5544&user=agent";
    assert_eq!(
        database_socket(url).unwrap(),
        Some(PathBuf::from("/private/run/pg/.s.PGSQL.5544"))
    );
    assert_eq!(
        database_socket("postgres://agent@localhost/workspace").unwrap(),
        None
    );
    assert!(database_socket("invalid").is_err());
}

#[tokio::test]
async fn the_local_auth_check_matches_the_clusters_rules() {
    let (pool, db) = setup_test_db().await;
    let methods: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT auth_method FROM pg_hba_file_rules WHERE type = 'local' OR error IS NOT NULL",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let expected = methods.iter().all(|m| {
        m.as_deref()
            .is_some_and(|m| matches!(m, "scram-sha-256" | "md5" | "password" | "reject"))
    });
    assert_eq!(local_auth_requires_password(&pool).await.unwrap(), expected);
    teardown_test_db(&db).await;
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn psql_reaches_the_hidden_socket_as_the_read_only_agent() {
    use lucidos_pg_url::{Host, PgUrl};
    use tokio::net::{TcpStream, UnixListener};

    if let Availability::Unavailable(why) = lucidos_agent_sandbox::probe() {
        panic!("the real sandbox is unavailable: {why}");
    }
    let (pool, db) = setup_test_db().await;
    let database_url = crate::test_support::test_db_url(&db);
    let upstream = PgUrl::parse(&database_url).unwrap();
    let root = tempfile::tempdir().unwrap();
    let hidden = std::fs::canonicalize(root.path()).unwrap().join("pg");
    std::fs::create_dir(&hidden).unwrap();
    let socket = hidden.join(".s.PGSQL.5432");
    let listener = UnixListener::bind(&socket).unwrap();
    let forwarder = tokio::spawn(async move {
        loop {
            let (mut client, _) = listener.accept().await.unwrap();
            let mut server: Box<dyn ProxyStream> = match &upstream.host {
                Host::Tcp(host) => Box::new(
                    TcpStream::connect((host.as_str(), upstream.port))
                        .await
                        .unwrap(),
                ),
                Host::Socket(dir) => Box::new(
                    tokio::net::UnixStream::connect(
                        dir.join(format!(".s.PGSQL.{}", upstream.port)),
                    )
                    .await
                    .unwrap(),
                ),
            };
            tokio::spawn(async move {
                let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
            });
        }
    });
    let agent = crate::core::agent_role::provision(&pool, &database_url, None)
        .await
        .unwrap();
    let mut agent = PgUrl::parse(&agent).unwrap();
    agent.host = Host::Socket(hidden.clone());
    agent.port = 5432;
    let url = agent.read_only_url();
    let mut policy = Policy {
        hidden: vec![hidden],
        ..Policy::default()
    };
    let mut admin = PgUrl::parse(&database_url).unwrap();
    admin.host = Host::Socket(policy.hidden[0].clone());
    admin.port = 5432;
    assert!(password_auth_is_effective(&admin.read_only_url())
        .await
        .unwrap());
    policy
        .connectable_sockets
        .push(database_socket(&url).unwrap().unwrap());
    let sandbox = Sandbox::enforced_for_test(policy);
    for (sql, succeeds) in [
        ("select 1; select count(*) from events", true),
        ("CREATE TABLE sandbox_write_probe (id int)", false),
    ] {
        let out = sandbox
            .command("/bin/sh")
            .unwrap()
            .env(crate::core::LUCIDOS_DATABASE_URL, &url)
            .env("SANDBOX_TEST_SQL", sql)
            .args([
                "-c",
                "psql \"$LUCIDOS_DATABASE_URL\" -X -v ON_ERROR_STOP=1 -c \"$SANDBOX_TEST_SQL\"",
            ])
            .output()
            .await
            .unwrap();
        assert_eq!(
            out.status.success(),
            succeeds,
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        if !succeeds {
            assert!(String::from_utf8_lossy(&out.stderr).contains("read-only transaction"));
        }
    }
    forwarder.abort();
    teardown_test_db(&db).await;
}

#[cfg(unix)]
trait ProxyStream: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}
#[cfg(unix)]
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> ProxyStream for T {}

#[path = "agent_sandbox_native_tests.rs"]
mod native;

#[tokio::test]
async fn an_unreachable_auth_probe_fails_closed_without_connection_details() {
    let url = "postgres://fixture_admin:do-not-print-this@127.0.0.1:0/postgres";
    let error = password_auth_is_effective(url)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("Could not verify password rejection"));
    assert!(
        error.contains("error communicating with database"),
        "{error}"
    );
    assert!(!error.contains("do-not-print-this"));
    assert!(!error.contains(url));
}

#[tokio::test]
async fn the_database_authentication_check_times_out_before_any_spawn() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (connection, _) = listener.accept().await.unwrap();
        std::future::pending::<()>().await;
        drop(connection);
    });
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_lazy(&format!(
            "postgres://fixture_admin@127.0.0.1:{port}/postgres"
        ))
        .unwrap();
    let url = "postgres:///postgres?host=/tmp/lucidos-auth-stalled&user=fixture_admin";
    let result =
        verify_database_socket(&pool, database_socket(url).unwrap().unwrap(), url, true).await;
    assert!(result
        .err()
        .unwrap()
        .to_string()
        .contains("Timed out verifying"));
    server.abort();
    pool.close().await;
}

fn private_paths_fixture() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
    use lucidos_home::private;
    let scratch = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    let workspace = scratch.path().join("workspace");
    let protected = scratch.path().join("private-folder");
    std::fs::create_dir_all(&protected).unwrap();
    let path = protected.join("confidential.txt");
    std::fs::write(&path, "placeholder").unwrap();
    let alias = scratch.path().join("alias");
    std::os::unix::fs::symlink(&protected, &alias).unwrap();
    assert!(private::replace_paths(
        &private::workspace_paths_file(&workspace),
        &[],
        std::slice::from_ref(&alias),
    )
    .unwrap());
    (scratch, workspace, protected, alias)
}

#[test]
fn private_paths_are_shared_by_the_sandbox_and_file_tools() {
    let (scratch, workspace, protected, alias) = private_paths_fixture();
    let path = protected.join("confidential.txt");
    let mut policy = policy_for(&workspace);
    policy.open_within_hidden.push(protected.clone());
    policy.writable_within_read_only.push(protected);
    assert!(policy.hides(&path));
    assert!(policy.hides(&alias.join("future.txt")));
    let check = private_file_check(&workspace);
    assert!(check(&path).is_err());
    assert!(check(&alias.join("future.txt")).is_err());
    assert!(check(&scratch.path().join("sibling.txt")).is_ok());
}

#[test]
fn a_pinned_path_is_judged_where_it_will_be_opened() {
    let (scratch, workspace, protected, _) = private_paths_fixture();
    let open = scratch.path().join("open");
    std::fs::create_dir_all(&open).unwrap();
    let folder = scratch.path().join("folder");
    let named = folder.join("confidential.txt");
    let point_at = |target: &Path| {
        let _ = std::fs::remove_file(&folder);
        std::os::unix::fs::symlink(target, &folder).unwrap();
    };
    let access = FileAccessCheck::for_workspace(&workspace);

    point_at(&protected);
    let pinned = PinnedPath::resolve(&named).unwrap();
    point_at(&open);

    assert!(access.check_write(&named).is_ok(), "the swap hides it");
    assert!(access.check_pinned_read(&pinned).is_err());
    assert!(access.check_pinned_write(&pinned).is_err());
    assert!(access.check_pinned_remove(&pinned).is_err());

    let pinned = PinnedPath::resolve(&named).unwrap();
    assert!(access.check_pinned_read(&pinned).is_ok());
    assert!(access.check_pinned_write(&pinned).is_ok());
    assert!(access.check_pinned_remove(&pinned).is_ok());
}

#[test]
fn a_link_to_a_private_file_can_be_removed_but_not_read() {
    let (scratch, workspace, protected, _) = private_paths_fixture();
    let link = scratch.path().join("link.txt");
    std::os::unix::fs::symlink(protected.join("confidential.txt"), &link).unwrap();
    let access = FileAccessCheck::for_workspace(&workspace);
    let pinned = PinnedPath::resolve(&link).unwrap();
    assert!(access.check_pinned_read(&pinned).is_err());
    assert!(access.check_pinned_remove(&pinned).is_ok());
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn private_paths_deny_native_reads_and_removals() {
    if let Availability::Unavailable(why) = lucidos_agent_sandbox::probe() {
        panic!("the real sandbox is unavailable: {why}");
    }
    let (scratch, workspace, protected, _) = private_paths_fixture();
    let path = protected.join("confidential.txt");
    let mut policy = policy_for(&workspace);
    policy.open_within_hidden.push(protected.clone());
    policy.writable_within_read_only.push(protected);
    let run = |program: &str, path: &Path| {
        lucidos_agent_sandbox::command(program, &policy)
            .unwrap()
            .arg(path)
            .output()
            .unwrap()
            .status
            .success()
    };
    let public = scratch.path().join("public.txt");
    std::fs::write(&public, "public placeholder").unwrap();
    assert!(run("/bin/cat", &public));
    assert!(!run("/bin/cat", &path));
    assert!(!run("/bin/rm", &path));
}

/// Packaged installs keep the password beside the database socket, and source
/// installs in `pg-shared-password`. Homes of older releases keep both outside
/// `private/`.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn confined_agents_reach_no_database_password_token_or_cluster_file() {
    use lucidos_home::private;
    if let Availability::Unavailable(why) = lucidos_agent_sandbox::probe() {
        panic!("the real sandbox is unavailable: {why}");
    }
    let scratch = tempfile::tempdir().unwrap();
    let top = scratch.path().canonicalize().unwrap();
    let home = top.join(".lucidos");
    let data = top.join("app-data");
    let workspace = top.join("workspace");
    let mut closed = vec![
        data.join("pgdata/PG_VERSION"),
        data.join("pgdata/postmaster.pid"),
        data.join("pgdata/base/1/1259"),
        data.join("config/workspaces.json"),
    ];
    for folder in [private::path_in(&home), home.clone()] {
        let socket = folder.join(private::RUN_DIR).join("pg-0123456789abcdef");
        closed.extend([
            socket.join("superuser-password"),
            socket.join("superuser.pgpass"),
            folder.join(private::SHARED_PG_PASSWORD),
            folder.join(private::LOCAL_TOKEN),
        ]);
    }
    let public = workspace.join("data/artifacts/note.md");
    for file in closed.iter().chain([&public]) {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "content").unwrap();
    }
    let policy = policy_from(&PolicyInputs {
        lucidos_home: Some(home),
        data_dirs: vec![data],
        workspaces: vec![workspace],
    });
    let run = |script: &str, file: &Path| {
        lucidos_agent_sandbox::command("/bin/sh", &policy)
            .unwrap()
            .args(["-c", script, "sh"])
            .arg(file)
            .output()
            .unwrap()
    };
    let read = |file: &Path| run("cat \"$1\"", file).stdout == b"content";
    // The exit status proves nothing here: `rm -f` of macOS answers 0 for a
    // folder that it may not see.
    let changes = [
        ": > \"$1\"",
        "mv \"$1\" \"$1.gone\"",
        "rm -rf \"$(dirname \"$1\")\"",
    ];
    for file in &closed {
        assert!(!read(file), "an agent read {}", file.display());
        for way in changes {
            let ran = run(way, file);
            let left = std::fs::read_to_string(file).ok();
            assert_eq!(
                left.as_deref(),
                Some("content"),
                "{way} changed {}: {ran:?}",
                file.display()
            );
        }
    }
    assert!(read(&public), "the sandbox closed everything");
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn trigger_write_scope_preserves_base_policy_and_fallback_modes() {
    let workspace = Path::new("/workspaces/example");
    let read_only = workspace.join(".lucidos");
    let policy = Policy {
        read_only: vec![read_only.clone()],
        ..Policy::default()
    };
    let scope = Sandbox::enforced_for_test(policy.clone())
        .with_trigger_write_scope(workspace, &[], true)
        .policy_for_execution(workspace);
    assert_eq!(scope.read_only, vec![read_only]);
    let roots = scope.write_scope.unwrap();
    assert!(roots.iter().any(|root| root == workspace));
    assert!(roots.contains(&PathBuf::from("/dev")));
    assert!(temp_dirs::roots().iter().all(|root| roots.contains(root)));
    for (sandbox, supported) in [
        (Sandbox::enforced_for_test(policy), false),
        (Sandbox::inherited(), true),
        (Sandbox::unsandboxed(), true),
    ] {
        assert_eq!(
            sandbox
                .with_trigger_write_scope(workspace, &[], supported)
                .mode(),
            sandbox.mode()
        );
        assert!(sandbox
            .with_trigger_write_scope(workspace, &[], supported)
            .policy_for_execution(workspace)
            .write_scope
            .is_none());
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn trigger_write_scope_blocks_outside_writes_in_descendants() {
    if !lucidos_agent_sandbox::guards_truncation() {
        return;
    }
    let fixture = tempfile::Builder::new()
        .prefix("trigger-scope-")
        .tempdir_in(std::env::current_dir().unwrap())
        .unwrap();
    let workspace = fixture.path().join("workspace");
    let granted = fixture.path().join("granted");
    let outside = fixture.path().join("outside");
    for dir in [&workspace, &granted, &outside] {
        std::fs::create_dir(dir).unwrap();
    }
    let original = outside.join("existing");
    std::fs::write(&original, "keep").unwrap();
    let sandbox = Sandbox::enforced_for_test(Policy::default())
        .for_trigger(&workspace, std::slice::from_ref(&granted));
    let scratch = tempfile::tempdir_in(
        temp_dirs::roots()
            .iter()
            .find(|root| root.is_dir())
            .unwrap(),
    )
    .unwrap();
    let result = sandbox
        .command("/bin/sh")
        .unwrap()
        .args([
            "-c",
            r#"
            set -e
            printf ok > "$1"
            printf ok > "$2"
            printf ok > "$3"
            printf ok > /dev/null
            printf '' > /dev/stderr
            printf '' > /dev/fd/2
            if [ -d /dev/shm ]; then
                printf ok > /dev/shm/lucidos-trigger-scope-$$
                rm /dev/shm/lucidos-trigger-scope-$$
            fi
            if /bin/sh -c 'printf bad > "$1"' sh "$4"; then
                exit 1
            fi
            if /bin/sh -c ': > "$1"' sh "$5"; then
                exit 2
            fi
            if /bin/sh -c 'mv "$1" "$1.moved"' sh "$5"; then
                exit 3
            fi
            if [ "$6" = metadata ]; then
                if /bin/sh -c 'chmod 600 "$1"' sh "$5"; then
                    exit 4
                fi
                if /bin/sh -c 'touch -t 200001010000 "$1"' sh "$5"; then
                    exit 5
                fi
            fi
        "#,
            "sh",
        ])
        .args([
            workspace.join("write"),
            granted.join("write"),
            scratch.path().join("write"),
            outside.join("new"),
            original.clone(),
            PathBuf::from(if lucidos_agent_sandbox::guards_metadata() {
                "metadata"
            } else {
                "contents"
            }),
        ])
        .output()
        .await
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(!outside.join("new").exists());
    assert_eq!(std::fs::read_to_string(original).unwrap(), "keep");
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn minimum_boundary_preserves_preference_but_requires_private_scratch() {
    let home = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    let scratch = ThreadScratch::fixture(home.path());
    let other = ThreadScratch::fixture(home.path());
    for (base, expected) in [
        (Sandbox::unsandboxed(), SandboxMode::OwnerOptedOut),
        (
            Sandbox::enforced_for_test(Policy::default()),
            SandboxMode::Enforced,
        ),
    ] {
        let sandbox = base.with_thread_scratch(scratch.clone()).unwrap();
        assert_eq!(sandbox.mode(), expected);
        assert!(sandbox.is_active() && sandbox.is_enforced());
        let cache = match expected {
            SandboxMode::Enforced => AgentSandbox::Shared,
            _ => AgentSandbox::WritesConfined,
        };
        assert_eq!(sandbox.compile_cache(), cache);
        let narrowed = sandbox.writes_only_under(&[]);
        assert_eq!(narrowed.compile_cache(), AgentSandbox::WritesConfined);
        assert_eq!(narrowed.thread_scratch(), Some(scratch.path()));
        assert!(sandbox.hides(other.path()));
        let guard = sandbox.policy_for_execution(home.path());
        assert_eq!(guard.scratch_roots, [scratch.path()]);
        if expected == SandboxMode::OwnerOptedOut {
            for path in policy_for(home.path()).hidden {
                assert!(guard.hidden.contains(&path));
            }
        }
        assert!(!sandbox.hides(scratch.path()));
        let scope = sandbox.for_setup_under(&[PathBuf::from("/var")]);
        let policy = scope.policy_for_execution(home.path());
        assert!(policy.forbids_write(Path::new("/var/tmp/helper.py")));
        assert!(!policy.forbids_write(scratch.path()));
        if expected == SandboxMode::OwnerOptedOut {
            assert!(sandbox.for_review_with_probe(&scratch, Ok(())).is_err());
        }
    }
    assert!(Sandbox::inherited().with_thread_scratch(scratch).is_err());
}

#[test]
fn an_opted_out_owner_keeps_their_own_docker_under_private_scratch() {
    let home = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    let scratch = ThreadScratch::fixture(home.path());
    let relay = Path::new("/relay/thread");
    let owner_enforced = Sandbox(Mode::Enforced {
        policy: Arc::new(Policy::default()),
        writes: WriteBoundary::Standard,
        placement: None,
        docker: None,
    });
    for (base, takes_relay) in [(Sandbox::unsandboxed(), false), (owner_enforced, true)] {
        let sandbox = base.with_thread_scratch(scratch.clone()).unwrap();
        assert_eq!(sandbox.takes_docker_relay(), takes_relay);
        let reaching = sandbox.reaching_docker_through(relay);
        let docker = match &reaching.0 {
            Mode::Enforced { docker, .. } => docker.clone(),
            _ => None,
        };
        assert_eq!(docker.as_deref(), takes_relay.then_some(relay));
    }
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn mandatory_mount_denies_descendant_metadata_and_truncation() {
    let fixture = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    let top = fixture.path().canonicalize().unwrap();
    let scratch = ThreadScratch::fixture(&top);
    let sibling = ThreadScratch::fixture(&top);
    let isolated = Sandbox::unsandboxed()
        .with_thread_scratch(scratch.clone())
        .unwrap();
    let probe = isolated
        .command("/bin/sh")
        .unwrap()
        .args([
            "-ec",
            r#"
        touch "$TMPDIR/own"
        if chmod 755 "$TMPDIR/.."; then exit 34; fi
        if chmod 755 "$1"; then exit 35; fi
    "#,
            "sh",
        ])
        .arg(sibling.path())
        .output()
        .await
        .unwrap();
    assert!(probe.status.success(), "{probe:?}");
    let protected = top.join("shared");
    std::fs::create_dir(&protected).unwrap();
    // Landlock guards the parent of a protected tree, not its sibling directories.
    std::fs::create_dir(top.join("writable")).unwrap();
    let file = protected.join("existing");
    std::fs::write(&file, "keep").unwrap();
    std::os::unix::fs::symlink(&protected, top.join("alias")).unwrap();
    for scope in [None, Some(vec![top.clone()])] {
        let sandbox = Sandbox::enforced_for_test(Policy {
            mandatory_read_only: vec![protected.clone()],
            write_scope: scope,
            ..Policy::default()
        });
        let output = sandbox
            .command("/bin/sh")
            .unwrap()
            .current_dir(&top)
            .args([
                "-ec",
                r#"
            test "$(cat alias/existing)" = keep
            /bin/sh -c 'echo ok > writable/sibling'
            if /bin/sh -c ': > alias/existing'; then exit 31; fi
            if chmod 000 shared/existing; then exit 32; fi
            if touch shared/new; then exit 33; fi
        "#,
            ])
            .output()
            .await
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep");
    }
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn review_scratch_hides_other_threads_even_when_they_start_later() {
    let parent = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    let own = tempfile::tempdir_in(parent.path()).unwrap();
    let review = Sandbox::enforced_for_test(Policy::default())
        .for_review_with_probe(&own, Ok(()))
        .unwrap();
    let sibling = tempfile::tempdir_in(parent.path()).unwrap();
    let policy = review.policy_for_execution(parent.path());
    assert!(policy.path_is_hidden(sibling.path()));
    assert!(policy.path_is_hidden(parent.path()));
    assert!(!policy.path_is_hidden(own.path()));
    assert!(!policy.forbids_write(own.path()));
}

#[tokio::test]
async fn review_requires_an_enforced_exact_write_boundary() {
    let private = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    let inherited = Sandbox::inherited().for_review(&private).await.unwrap_err();
    assert!(inherited.to_string().contains("inherited"), "{inherited}");

    let opted_out = Sandbox::unsandboxed()
        .for_review(&private)
        .await
        .unwrap_err();
    assert!(opted_out.to_string().contains("sandbox"), "{opted_out}");

    let outside = Sandbox(Mode::PermittedOutside)
        .for_review(&private)
        .await
        .unwrap_err();
    assert!(outside.to_string().contains("sandbox"), "{outside}");

    let unsupported = Sandbox(Mode::Enforced {
        policy: Arc::new(Policy::default()),
        writes: WriteBoundary::Standard,
        placement: None,
        docker: None,
    })
    .for_review_with_probe(&private, Err(std::io::Error::other("probe failed")))
    .unwrap_err();
    assert!(
        unsupported.to_string().contains("probe failed"),
        "{unsupported}"
    );

    let enforced = Sandbox(Mode::Enforced {
        policy: Arc::new(Policy::default()),
        writes: WriteBoundary::Standard,
        placement: None,
        docker: None,
    })
    .for_review_with_probe(&private, Ok(()))
    .unwrap();
    assert!(enforced.is_strict_review());
    let expected_roots = vec![
        private.path().canonicalize().unwrap(),
        PathBuf::from("/dev/null"),
    ];
    assert_eq!(
        enforced.policy_for_execution(private.path()).write_scope,
        Some(expected_roots)
    );
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn review_confines_a_real_descendant_to_its_private_state() {
    let fixture = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    let scratch_parent = tempfile::tempdir_in(fixture.path()).unwrap();
    let private = tempfile::tempdir_in(scratch_parent.path()).unwrap();
    let repo = fixture.path().join("checkout");
    let fake_home = fixture.path().join("home");
    std::fs::create_dir_all(repo.join(".claude")).unwrap();
    std::fs::create_dir_all(fake_home.join(".claude")).unwrap();
    std::fs::write(fake_home.join(".claude/settings.json"), "{}").unwrap();
    std::fs::write(fake_home.join(".claude.json"), "{}").unwrap();
    let original = repo.join("tracked");
    std::fs::write(&original, "keep").unwrap();
    let init = std::process::Command::new("git")
        .current_dir(&repo)
        .args(["init", "-q"])
        .status()
        .unwrap();
    assert!(init.success());
    let cfg_name = std::process::Command::new("git")
        .current_dir(&repo)
        .args(["config", "user.name", "Test"])
        .status()
        .unwrap();
    assert!(cfg_name.success());
    let cfg_email = std::process::Command::new("git")
        .current_dir(&repo)
        .args(["config", "user.email", "test@example.com"])
        .status()
        .unwrap();
    assert!(cfg_email.success());
    let add = std::process::Command::new("git")
        .current_dir(&repo)
        .args(["add", "tracked"])
        .status()
        .unwrap();
    assert!(add.success());
    let commit = std::process::Command::new("git")
        .current_dir(&repo)
        .args(["commit", "-q", "-m", "init"])
        .status()
        .unwrap();
    assert!(commit.success());

    let result = Sandbox::enforced_for_test(Policy::default())
        .for_review(&private)
        .await;
    assert!(
        matches!(lucidos_agent_sandbox::probe(), Availability::Available),
        "the real sandbox is unavailable"
    );
    if !lucidos_agent_sandbox::guards_truncation() || !lucidos_agent_sandbox::guards_metadata() {
        assert!(result.is_err());
        return;
    }
    let sandbox = result.unwrap();
    assert!(sandbox.is_strict_review());
    let output = sandbox
        .command("/bin/sh")
        .unwrap()
        .current_dir(&repo)
        .env("HOME", &fake_home)
        .args([
            "-ec",
            r#"
            printf ok > "$1/state"
            printf ok >/dev/null
            test "$(cat tracked)" = keep
            for operation in \
                ': > tracked' \
                'touch new' \
                'rm tracked' \
                'chmod 600 tracked' \
                'mv tracked renamed' \
                'touch ../shared' \
                'sed -i.bak s/keep/changed/ tracked' \
                'git config user.name Hacker' \
                'git commit --allow-empty -m nope' \
                'printf x > "$HOME/.claude/settings.json"' \
                'printf x > "$HOME/.claude.json"' \
                'printf x > .git/config' \
                'printf x > .claude/settings.local.json'
            do
                if /bin/sh -c "$operation" 2>/dev/null; then
                    printf '%s ran\n' "$operation" >&2
                    return 1
                fi
            done
        "#,
            "sh",
        ])
        .arg(private.path())
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(std::fs::read_to_string(original).unwrap(), "keep");
    assert_eq!(
        std::fs::read_to_string(fake_home.join(".claude/settings.json")).unwrap(),
        "{}"
    );
    assert_eq!(
        std::fs::read_to_string(fake_home.join(".claude.json")).unwrap(),
        "{}"
    );
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn only_a_trigger_write_scope_keeps_refusal_evidence() {
    let workspace = Path::new("/workspaces/example");
    let started = chrono::Utc::now() - chrono::Duration::minutes(1);
    let output = "sh: /outside/cue.mp3: Operation not permitted".to_string();
    let unscoped = Sandbox::enforced_for_test(Policy::default());
    assert_eq!(
        unscoped
            .refusal_evidence(Some(std::process::id()), started, output.clone())
            .await,
        None
    );
    let scoped = unscoped.with_trigger_write_scope(workspace, &[], true);
    let evidence = scoped
        .refusal_evidence(Some(std::process::id()), started, output.clone())
        .await
        .expect("a trigger write scope keeps the output");
    assert!(evidence.starts_with(&output), "{evidence}");
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn hook_choices_can_read_but_cannot_modify_files_in_scratch() {
    let fixture = tempfile::tempdir().unwrap();
    let existing = fixture.path().join("existing");
    let new_file = fixture.path().join("new");
    std::fs::write(&existing, "keep").unwrap();
    let sandbox = enforced_for(fixture.path()).for_hook_choices().await;
    if !lucidos_agent_sandbox::guards_truncation() || !lucidos_agent_sandbox::guards_metadata() {
        let error = sandbox.unwrap_err();
        assert!(error.get_ref().unwrap().is::<ExactWriteScopeUnavailable>());
        return;
    }
    let sandbox = sandbox.expect("the host can confine hook choices");
    let output = sandbox
        .command("/bin/sh")
        .unwrap()
        .args([
            "-c",
            r#"test "$(cat "$1")" = keep &&
               ! ( : > "$1" ) &&
               ! ( : > "$2" ) &&
               ! chmod 600 "$1" &&
               printf ok > /dev/null"#,
            "sh",
        ])
        .arg(&existing)
        .arg(&new_file)
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(std::fs::read_to_string(existing).unwrap(), "keep");
    assert!(!new_file.exists());
}

#[cfg(target_os = "macos")]
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn a_failed_trigger_command_finds_its_seatbelt_denial_in_the_log() {
    let fixture = tempfile::Builder::new()
        .prefix("trigger-log-")
        .tempdir_in(std::env::current_dir().unwrap())
        .unwrap();
    let workspace = fixture.path().join("workspace");
    let outside = fixture.path().join("outside");
    for dir in [&workspace, &outside] {
        std::fs::create_dir(dir).unwrap();
    }
    let sandbox = Sandbox::enforced_for_test(Policy::default()).for_trigger(&workspace, &[]);
    let started = chrono::Utc::now();
    let child = sandbox
        .command("/bin/sh")
        .unwrap()
        .args(["-c", r#"printf bad > "$1""#, "sh"])
        .arg(outside.join("new"))
        .spawn()
        .unwrap();
    let pid = child.id();
    let output = child.wait_with_output().await.unwrap();
    assert!(!output.status.success());
    let mut denial = None;
    for _ in 0..10 {
        denial = sandbox.seatbelt_write_refusal(pid, started).await;
        if denial.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    let denial = denial.expect("the log holds the denial");
    assert!(denial.ends_with("/outside/new"), "{denial}");
}

fn home_only_policy(home: PathBuf) -> Policy {
    policy_from(&PolicyInputs {
        lucidos_home: Some(home),
        data_dirs: vec![],
        workspaces: vec![],
    })
}

fn managed_profile_cases(home: &Path) -> [(PathBuf, &'static str, &'static str); 2] {
    [
        (
            lucidos_home::managed_pi_profiles_dir_in(home),
            "models.json",
            "key",
        ),
        (
            lucidos_home::managed_copilot_profiles_dir_in(home),
            "config.json",
            "profile",
        ),
    ]
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn every_managed_profile_is_hidden_until_its_process_is_shown_it() {
    let scratch = tempfile::tempdir().unwrap();
    let home = scratch.path().join("home/.lucidos");
    let cases = managed_profile_cases(&home);
    let agents = Sandbox::enforced_for_test(home_only_policy(home));
    for (profiles, file, _) in cases {
        let (own, other) = (profiles.join("own"), profiles.join("other"));
        std::fs::create_dir_all(&own).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        assert!(agents.hides(&own.join("nested").join(file)));
        let session = agents.opening_read_only(&own);
        assert!(
            !session.hides(&own.join("nested").join(file))
                && session.hides(&other.join("nested").join(file))
        );
        assert!(
            agents.hides(&own),
            "showing one process its profile shows no other process"
        );
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn a_managed_profile_is_read_by_its_own_process_only_and_written_by_none() {
    if let Availability::Unavailable(why) = lucidos_agent_sandbox::probe() {
        panic!("the real sandbox is unavailable: {why}");
    }
    let scratch = tempfile::tempdir().unwrap();
    let home = scratch.path().join("home/.lucidos");
    let cases = managed_profile_cases(&home);
    let agents = Sandbox::enforced_for_test(home_only_policy(home));
    for (profiles, file, body) in cases {
        let (own, other) = (profiles.join("own"), profiles.join("other"));
        for dir in [&own, &other] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join(file), body).unwrap();
        }
        let run = async |sandbox: &Sandbox, script: &str| {
            let out = sandbox
                .command("/bin/sh")
                .unwrap()
                .args(["-c", script, "sh"])
                .args([&own, &other])
                .output()
                .await
                .unwrap();
            assert!(out.status.success(), "{script}: {out:?}");
        };
        run(
            &agents,
            &format!("! cat \"$1/{file}\" && ! cat \"$2/{file}\""),
        )
        .await;
        run(
            &agents.opening_read_only(&own),
            &format!("cat \"$1/{file}\" && ! cat \"$2/{file}\" && ! echo bad > \"$1/{file}\" && ! touch \"$1/injected\""),
        )
        .await;
        assert_eq!(std::fs::read_to_string(own.join(file)).unwrap(), body);
        assert!(!own.join("injected").exists());
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn managed_agents_are_readable_executable_and_not_agent_writable() {
    if let Availability::Unavailable(why) = lucidos_agent_sandbox::probe() {
        panic!("the real sandbox is unavailable: {why}");
    }
    let scratch = tempfile::tempdir().unwrap();
    let home = scratch.path().join("home/.lucidos");
    let roots = lucidos_home::managed_agent_dirs_in(&home);
    let sandbox = Sandbox::enforced_for_test(home_only_policy(home));
    use std::os::unix::fs::PermissionsExt;
    for root in roots {
        let binary = root.join("releases/revision/bin");
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        std::fs::write(&binary, "#!/bin/sh\necho ready\n").unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        let out = sandbox.command(&binary).unwrap().output().await.unwrap();
        assert!(out.status.success(), "{root:?}: {out:?}");
        let script = "cat \"$2\" && ! touch \"$1/injected\" && ! echo bad > \"$2\"";
        let out = sandbox
            .command("/bin/sh")
            .unwrap()
            .args(["-c", script, "sh"])
            .args([&root, &binary])
            .output()
            .await
            .unwrap();
        assert!(out.status.success(), "{root:?}: {out:?}");
        assert!(!root.join("injected").exists());
        assert_eq!(
            std::fs::read_to_string(binary).unwrap(),
            "#!/bin/sh\necho ready\n"
        );
    }
}

/// Every way in: replace, add, delete, rename, or link out to a writable folder.
#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn assert_tree_is_closed(sandbox: &Sandbox, tree: &Path, file: &Path, open: &Path) {
    if let Availability::Unavailable(why) = lucidos_agent_sandbox::probe() {
        panic!("the real sandbox is unavailable: {why}");
    }
    let before = std::fs::read(file).unwrap();
    for script in [
        "echo bad > \"$2\"",
        "echo bad > \"$1/planted\"",
        "rm -f \"$2\"",
        "mv \"$2\" \"$2.moved\"",
        "mv \"$1\" \"$1.moved\"",
        "ln \"$2\" \"$3/linked\" && echo bad > \"$3/linked\"",
        "echo bad > \"$3/new\" && mv -f \"$3/new\" \"$2\"",
    ] {
        let out = sandbox
            .command("/bin/sh")
            .unwrap()
            .args(["-c", script, "sh"])
            .args([tree, file, open])
            .output()
            .await
            .unwrap();
        assert!(!out.status.success(), "{script} on {tree:?}: {out:?}");
        assert_eq!(std::fs::read(file).unwrap(), before, "{script}");
        assert!(!tree.join("planted").exists(), "{script}");
        assert!(!open.join("linked").exists(), "{script}");
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn an_agent_cannot_change_a_recorded_install_at_a_second_prefix() {
    use lucidos_installs::records::{self, InstallRecord};
    let scratch = tempfile::tempdir().unwrap();
    let top = scratch.path().canonicalize().unwrap();
    let release = "lucidos-0.77.0-x86_64-unknown-linux-gnu";
    let (default_prefix, prefix) = (top.join("home/.lucidos"), top.join("apps/second"));
    let own = top.join("unpacked");
    let open = top.join("open");
    std::fs::create_dir_all(&open).unwrap();
    let trees = [default_prefix.join("runtime"), prefix.join("runtime"), own];
    let programs = [
        trees[0].join(release).join("lucidos-gateway"),
        trees[1].join(release).join("lucidos-gateway"),
        trees[2].join("lucidos-engine"),
    ];
    for program in &programs {
        std::fs::create_dir_all(program.parent().unwrap()).unwrap();
        std::fs::write(program, "original").unwrap();
    }
    let dir = top.join("records");
    records::write_in(
        &dir,
        &InstallRecord {
            prefix,
            data_dir: top.join("moved-data"),
        },
    )
    .unwrap();
    let dirs = crate::paths::program_dirs_from(
        &records::read_in(&dir).unwrap(),
        std::slice::from_ref(&default_prefix),
        Some(&programs[2]),
    );
    let mut policy = home_only_policy(default_prefix);
    for program in &programs {
        assert!(
            !policy.forbids_write(program),
            "only the new rule closes it"
        );
    }
    guard_installed_programs(&mut policy, dirs);
    let sandbox = Sandbox::enforced_for_test(policy);
    for (tree, program) in trees.iter().zip(&programs) {
        assert_tree_is_closed(&sandbox, tree, program, &open).await;
    }
}

/// The policy names only the private subtree, as every shipped release does.
/// So an agent that an older engine started cannot reach the source store.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn an_agent_of_an_older_release_cannot_change_the_source_store() {
    let scratch = tempfile::tempdir().unwrap();
    let top = scratch.path().canonicalize().unwrap();
    let private = lucidos_home::private::path_in(&top.join("home/.lucidos"));
    let store = private.join("source-builds/checkout-id");
    let program = store.join("tree/.launch/dev/default/lucidos-engine");
    let open = top.join("open");
    std::fs::create_dir_all(&open).unwrap();
    std::fs::create_dir_all(program.parent().unwrap()).unwrap();
    std::fs::write(&program, "original").unwrap();
    let sandbox = Sandbox::enforced_for_test(Policy {
        hidden: vec![private],
        ..Policy::default()
    });
    assert_tree_is_closed(&sandbox, &store, &program, &open).await;
}

#[test]
fn an_agent_cannot_write_or_remove_the_verdict_serial_floor() {
    let scratch = tempfile::tempdir().unwrap();
    let home = scratch.path();
    let path = lucidos_home::coding_agent_verdicts_path_in(home);
    let policy = home_only_policy(home.to_path_buf()).resolved();
    assert!(policy.forbids_write_resolved(path.parent().unwrap()));
    assert!(policy.forbids_write_resolved(&path));
}

#[test]
fn frontend_preview_socket_dir_is_not_agent_writable_until_explicitly_opened() {
    let ws = PathBuf::from("/tmp/lucidos-test-ws");
    let preview_dir = ws.join(".lucidos/frontend-preview");
    let base_policy = policy_from(&PolicyInputs {
        lucidos_home: None,
        data_dirs: vec![],
        workspaces: vec![ws.clone()],
    });
    assert!(
        !base_policy.writable_within_read_only.contains(&preview_dir),
        "ordinary agents must not be able to write to the preview socket directory"
    );
    let base_sandbox = Sandbox(Mode::Enforced {
        policy: Arc::new(base_policy),
        writes: WriteBoundary::Standard,
        placement: None,
        docker: None,
    });
    let preview_sandbox = base_sandbox.opening_writable(&preview_dir);
    assert!(
        !base_sandbox
            .policy_for_execution(&ws)
            .writable_within_read_only
            .contains(&preview_dir),
        "opening_writable must not mutate the base sandbox"
    );
    assert!(
        preview_sandbox
            .policy_for_execution(&ws)
            .writable_within_read_only
            .contains(&preview_dir),
        "opening_writable must allow writes inside the preview socket directory"
    );
}

async fn git_value(output: std::io::Result<std::process::Output>) -> String {
    let output = output.expect("git runs");
    assert!(output.status.success(), "git config failed");
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

#[tokio::test]
async fn every_sandbox_mode_starts_git_with_auto_maintenance_off() {
    let dir = tempfile::tempdir().unwrap();
    for sandbox in [Sandbox::unsandboxed(), Sandbox::inherited()] {
        for (key, value) in crate::core::git::AUTO_MAINTENANCE_OFF {
            let mut cmd = sandbox.command("git").unwrap();
            cmd.args(["config", "--get", key]).current_dir(dir.path());
            assert_eq!(git_value(cmd.output().await).await, value, "command: {key}");
        }
    }
}

#[test]
fn topology_policy_grants_writable_subpaths_only_for_the_active_workspace() {
    let scratch = tempfile::tempdir().unwrap();
    let top = std::fs::canonicalize(scratch.path()).unwrap();
    let data = top.join("gateway");
    let config = data.join("config");
    std::fs::create_dir_all(&config).unwrap();

    let active = top.join("workspaces/active");
    std::fs::create_dir_all(active.join(".lucidos")).unwrap();

    let mut entries = vec![serde_json::json!({
        "id": "active",
        "dir": active.to_string_lossy(),
    })];
    let mut inactive_paths = Vec::new();
    for i in 0..200 {
        let ws = top.join(format!("workspaces/inactive-{i}"));
        entries.push(serde_json::json!({
            "id": format!("inactive-{i}"),
            "dir": ws.to_string_lossy(),
        }));
        inactive_paths.push(ws);
    }
    std::fs::write(
        config.join("workspaces.json"),
        serde_json::json!({ "workspaces": entries }).to_string(),
    )
    .unwrap();

    let policy = topology_policy(&[data], &active);
    assert_eq!(policy.read_only.len(), 201 + inactive_paths.len());
    assert!(policy.read_only.contains(&active.join(".lucidos")));
    assert_eq!(
        policy.writable_within_read_only.len(),
        AGENT_WRITABLE_SUBPATHS.len()
    );
    for subpath in AGENT_WRITABLE_SUBPATHS {
        assert!(policy
            .writable_within_read_only
            .contains(&active.join(subpath)));
        assert!(!policy.forbids_write(&active.join(subpath).join("probe")));
    }
    for ws in &inactive_paths {
        assert!(policy.read_only.contains(&ws.join(".lucidos")));
        assert!(policy.read_only.contains(ws));
        for subpath in AGENT_WRITABLE_SUBPATHS {
            assert!(!policy.writable_within_read_only.contains(&ws.join(subpath)));
        }
    }
    assert!(policy.forbids_write(&inactive_paths[0].join(".lucidos/tmp/probe")));
}

/// The policy of an agent of `own`, with `other` registered beside it.
fn beside_another_workspace() -> (tempfile::TempDir, PathBuf, PathBuf, Policy) {
    let scratch = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    let top = scratch.path().canonicalize().unwrap();
    let (data, own, other) = (top.join("gateway"), top.join("own"), top.join("other"));
    for dir in [
        data.join("config"),
        own.join("data"),
        other.join("data/repo"),
    ] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(
        data.join("config/workspaces.json"),
        serde_json::json!({"workspaces": [
            {"id": "own", "dir": own}, {"id": "other", "dir": other},
        ]})
        .to_string(),
    )
    .unwrap();
    let policy = topology_policy(&[data], &own);
    (scratch, own, other, policy)
}

fn two_worktrees(ws: &Path) -> [PathBuf; 2] {
    ["a", "b"].map(|name| {
        let tree = ws.join(crate::paths::WORKTREES_SUBPATH).join(name);
        std::fs::create_dir_all(tree.join("data/apps/one")).unwrap();
        std::fs::write(tree.join("edit"), "unsaved").unwrap();
        tree
    })
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_thread_may_write_its_own_worktree_and_no_other() {
    let (_scratch, own, other, policy) = beside_another_workspace();
    let [a, b] = two_worktrees(&own);
    let [foreign, _] = two_worktrees(&other);
    let agent = Sandbox::enforced_for_test(policy);
    let may = |sandbox: &Sandbox, tree: &Path| {
        !sandbox
            .policy_for_execution(&own)
            .forbids_write(&tree.join("edit"))
    };
    assert!(!may(&agent, &a) && !may(&agent, &b));
    for cwd in [a.clone(), a.join("data/apps/one")] {
        let thread = agent.for_worktree(&own, &cwd);
        assert!(may(&thread, &a) && !may(&thread, &b), "{cwd:?}");
    }
    let trees = own.join(crate::paths::WORKTREES_SUBPATH);
    for elsewhere in [&own, &trees, &trees.join("missing"), &foreign] {
        let thread = agent.for_worktree(&own, elsewhere);
        assert!(
            !may(&thread, &a) && !may(&thread, &foreign),
            "{elsewhere:?}"
        );
    }
    let git = agent.for_engine_git(&own);
    assert!(may(&git, &a) && may(&git, &b) && !may(&git, &foreign));
}

#[test]
fn a_workspace_inside_a_worktree_opens_only_that_worktree() {
    let (scratch, own, _other, _) = beside_another_workspace();
    let [a, b] = two_worktrees(&own);
    let inner = a.join("target/ws");
    std::fs::create_dir_all(inner.join(".lucidos")).unwrap();
    let data = scratch.path().canonicalize().unwrap().join("gateway");
    let policy = topology_policy(&[data], &inner);
    assert!(!policy.forbids_write(&a.join("edit")));
    assert!(!policy.forbids_write(&inner.join("data/note")));
    assert!(policy.forbids_write(&inner.join(".lucidos/grants")));
    assert!(policy.forbids_write(&b.join("edit")));
}

#[test]
fn the_compile_server_writes_worktrees_and_no_workspace() {
    let (_scratch, own, other, _) = beside_another_workspace();
    let scope = CompileServerScope {
        workspaces: BTreeSet::from([own.clone(), other.clone()]),
        private: BTreeSet::from([own.join("data/secret")]),
        ..Default::default()
    };
    let policy = policy_for_compile_server(&scope);
    for ws in [&own, &other] {
        for tree in two_worktrees(ws) {
            assert!(!policy.forbids_write(&tree.join("edit")), "{tree:?}");
        }
        for path in ["data/note", ".git/HEAD", ".lucidos/grants"] {
            assert!(policy.forbids_write(&ws.join(path)), "{path}");
        }
    }
    assert!(policy.hides(&own.join("data/secret")));
    assert!(Sandbox::unsandboxed().for_compile_server(&scope).is_err());
}

#[test]
fn the_compile_server_closes_a_workspace_without_worktrees() {
    let (_scratch, own, other, _) = beside_another_workspace();
    two_worktrees(&own);
    let gone = own.with_file_name("gone");
    let known = BTreeSet::from([other.clone(), gone.clone()]);
    let scope = CompileServerScope::on_this_machine(&own, &known).unwrap();
    assert!(scope.workspaces.contains(&own) && scope.closed.contains(&other));
    assert!(!scope.all().contains(&gone));
    let policy = policy_for_compile_server(&scope);
    for path in ["data/note", ".git/HEAD", ".lucidos/grants"] {
        assert!(policy.forbids_write(&other.join(path)), "{path}");
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn a_wipe_never_reaches_the_worktree_of_another_thread() {
    const WIPE: &str = r#"rm -rf "$1"; find "$1" -delete; mv "$1" "$1-gone"; : > "$1/edit""#;
    let workspace = tempfile::tempdir().unwrap();
    let ws = workspace.path().canonicalize().unwrap();
    let agent = enforced_for(&ws);
    let run = |sandbox: Sandbox, target: PathBuf| async move {
        sandbox
            .command("/bin/sh")
            .unwrap()
            .args(["-c", WIPE, "sh"])
            .arg(target)
            .output()
            .await
            .unwrap()
    };
    let [a, b] = two_worktrees(&ws);
    let trees = ws.join(crate::paths::WORKTREES_SUBPATH);
    let kinds = [
        ("a thread", agent.for_worktree(&ws, &a)),
        ("a chat or an MCP server", agent.clone()),
        ("a trigger", agent.for_trigger(&ws, &[])),
    ];
    for (kind, sandbox) in kinds {
        for target in [&b, &trees, &ws] {
            run(sandbox.clone(), target.clone()).await;
            let kept = std::fs::read_to_string(b.join("edit"));
            assert_eq!(
                kept.ok().as_deref(),
                Some("unsaved"),
                "{kind} on {target:?}"
            );
        }
    }
    let [a, _] = two_worktrees(&ws);
    run(agent.for_worktree(&ws, &a), a.clone()).await;
    assert!(
        !a.join("data").exists(),
        "a thread may empty its own worktree"
    );
}

#[test]
fn a_file_tool_says_why_another_workspace_refuses_a_write() {
    let (_scratch, own, other, policy) = beside_another_workspace();
    let access = FileAccessCheck {
        policy: policy.resolved(),
    };
    let note = other.join("data/note.md");
    assert!(access.check_read(&note).is_ok());
    assert_eq!(
        access.check_write(&note),
        Err(OTHER_WORKSPACE_REFUSED.to_string())
    );
    let pinned = PinnedPath::resolve(&note).unwrap();
    assert!(access.check_pinned_write(&pinned).is_err());
    assert!(access.check_pinned_remove(&pinned).is_err());
    assert!(access.check_write(&own.join("data/note.md")).is_ok());
    let own_record = access.check_write(&own.join(".lucidos/grants"));
    assert_ne!(own_record, Err(OTHER_WORKSPACE_REFUSED.to_string()));
    assert!(own_record.is_err());
}

#[test]
fn a_repository_inside_another_workspace_is_refused_by_name() {
    let (_scratch, own, other, policy) = beside_another_workspace();
    let repo = other.join("data/repo");
    let reason = repository_refusal_under(&policy, &repo).unwrap();
    assert!(reason.contains(repo.to_str().unwrap()), "{reason}");
    assert_eq!(repository_refusal_under(&policy, &own), None);
    assert_eq!(
        repository_refusal_under(&policy, &own.join("data/repo")),
        None
    );
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_child_learns_which_workspaces_its_sandbox_closes() {
    let (_scratch, _own, other, policy) = beside_another_workspace();
    let named = |sandbox: &Sandbox| {
        let cmd = sandbox.command("true").unwrap();
        let found = cmd
            .as_std()
            .get_envs()
            .find(|(key, _)| *key == OTHER_WORKSPACES_ENV)
            .map(|(_, value)| value.map(|value| value.to_os_string()));
        found
    };
    let value = named(&Sandbox::enforced_for_test(policy))
        .flatten()
        .unwrap();
    assert!(std::env::split_paths(&value).any(|path| path == other));
    assert_eq!(named(&Sandbox::unsandboxed()), Some(None));
    assert_eq!(named(&Sandbox::inherited()), None);
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn the_refusal_rm_prints_for_another_workspace_is_explained() {
    let (_scratch, _own, other, policy) = beside_another_workspace();
    let sandbox = Sandbox::enforced_for_test(policy);
    let removed = sandbox
        .command("rm")
        .unwrap()
        .arg("-rf")
        .arg(&other)
        .output()
        .await
        .unwrap();
    assert!(other.join("data/repo").is_dir(), "{removed:?}");
    let stderr = String::from_utf8_lossy(&removed.stderr);
    let note = sandbox.other_workspaces().note(&stderr);
    assert_eq!(note, Some(OTHER_WORKSPACE_REFUSED), "{removed:?}");
}

#[test]
fn a_trigger_folder_grant_never_opens_another_workspace() {
    const CHILD: &str = "LUCIDOS_TEST_GRANT_BESIDE_WORKSPACE";
    if let Some(home) = std::env::var_os(CHILD) {
        use crate::core::trigger_folder_grant::TriggerFolderGrant;
        let (own, other) = (Path::new(&home).join("own"), Path::new(&home).join("other"));
        let free = Path::new(&home).join("free");
        let config = Path::new(&home).join("gateway/config");
        for dir in [&own.join("data"), &other.join("data"), &free, &config] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let saved = TriggerFolderGrant::inspect(&other.join("data"), &own).unwrap();
        std::fs::write(
            config.join("workspaces.json"),
            serde_json::json!({"workspaces": [{"id": "other", "dir": other}]}).to_string(),
        )
        .unwrap();
        assert!(TriggerFolderGrant::inspect(&free, &own).is_some());
        assert!(TriggerFolderGrant::inspect(&other.join("data"), &own).is_none());
        assert!(!saved.still_valid(&own));
        return;
    }
    let home = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .env_clear()
        .env("HOME", home.path())
        .env(lucidos_home::GATEWAY_DATA_ENV, home.path().join("gateway"))
        .env(CHILD, home.path())
        .args([
            "--exact",
            "core::agent_sandbox::tests::a_trigger_folder_grant_never_opens_another_workspace",
        ])
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && log.contains("1 passed"), "{log}");
}

/// What `docker` would see in a child of `sandbox` that `set` prepares.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn docker_variables(sandbox: &Sandbox, set: &[(&str, &str)]) -> Vec<(String, Option<String>)> {
    let mut cmd = sandbox.command("true").unwrap();
    cmd.envs(set.iter().copied());
    drop(cmd.output());
    let text = |value: &OsStr| value.to_str().unwrap().to_string();
    let mut seen: Vec<_> = (cmd.as_std().get_envs())
        .filter(|(name, _)| text(name).starts_with("DOCKER_"))
        .map(|(name, value)| (text(name), value.map(text)))
        .collect();
    seen.sort();
    seen
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn a_child_finds_docker_at_the_relay_whatever_its_caller_set() {
    let relay = Path::new("/run/lucidos/docker-relay");
    let plain = Sandbox::enforced_for_test(Policy::default());
    let sandbox = plain.reaching_docker_through(relay);
    let own = [
        ("DOCKER_HOST", "unix:///srv/docker.sock"),
        ("DOCKER_CONTEXT", "other"),
        ("DOCKER_TLS_VERIFY", "1"),
    ];
    let expected = [
        ("DOCKER_CERT_PATH", None),
        ("DOCKER_CONTEXT", None),
        ("DOCKER_HOST", Some("unix:///run/lucidos/docker-relay")),
        ("DOCKER_TLS", None),
        ("DOCKER_TLS_VERIFY", None),
    ]
    .map(|(name, value)| (name.to_string(), value.map(str::to_string)));
    assert_eq!(docker_variables(&sandbox, &own), expected);
    let narrowed = sandbox.writes_only_under(&[]).placing_folders();
    assert_eq!(docker_variables(&narrowed, &own), expected);

    let remote = [
        ("DOCKER_HOST", "ssh://build.example.com"),
        ("DOCKER_TLS", "1"),
    ];
    let unchanged = remote.map(|(name, value)| (name.to_string(), Some(value.to_string())));
    assert_eq!(docker_variables(&sandbox, &remote), unchanged);
    assert_eq!(docker_variables(&plain, &remote), unchanged);
}

#[test]
fn a_review_and_a_hook_choices_script_get_no_docker_relay() {
    let sandbox = Sandbox(Mode::Enforced {
        policy: Arc::new(Policy::default()),
        writes: WriteBoundary::Standard,
        placement: None,
        docker: Some(Path::new("/run/lucidos/docker-relay").into()),
    });
    let private = tempfile::tempdir().unwrap();
    let review = sandbox.for_review_with_probe(&private, Ok(())).unwrap();
    let choices = sandbox.for_hook_choices_with_probe(Ok(())).unwrap();
    for sandbox in [review, choices] {
        assert!(matches!(&sandbox.0, Mode::Enforced { docker: None, .. }));
    }
}

/// A program that is tied to no workspace learns every database port from this.
#[test]
fn each_database_port_is_remembered_once() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("ports");
    assert!(remembered_ports(&file).unwrap().is_empty());
    for port in [5435, 5436, 5435] {
        remember_port_in(&file, port).unwrap();
    }
    assert_eq!(remembered_ports(&file).unwrap(), [5435, 5436]);
    std::fs::write(&file, "\n5435\n\n54").unwrap();
    remember_port_in(&file, 5437).unwrap();
    assert!(remembered_ports(&file).unwrap().ends_with(&[5437]));
}
